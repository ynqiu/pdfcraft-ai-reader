//! Immutable completed exchanges, shared by windows and portable between reading agents.
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, OnceLock};

use pdfcraft_engine::{Document, sign::keys::DigestAlg};
use serde::{Deserialize, Serialize};

use super::{Conversation, Reply, Service, Source, Turn, background, poll};

const MAX_RECORD: u64 = 4 * 1024 * 1024;

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn digest(bytes: &[u8]) -> String {
    hex(&DigestAlg::Sha256.digest(&[bytes]))
}

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|x| x.is_ascii_digit() || (b'a'..=b'f').contains(&x))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ArchivedTurn {
    pub(crate) id: String,
    pub(crate) created_ms: i64,
    pub(crate) question: String,
    pub(crate) answer: String,
    pub(crate) page: usize,
    pub(crate) label: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) document: bool,
    pub(crate) selected: bool,
    pub(crate) page_text: bool,
    pub(crate) image: bool,
    pub(crate) revision: String,
    pub(crate) local: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) passage_start: Option<[f32; 2]>,
}

impl ArchivedTurn {
    pub(crate) fn validate(&self) -> io::Result<()> {
        if !is_hex(&self.id, 32)
            || !is_hex(&self.revision, 64)
            || self.question.trim().is_empty()
            || self.answer.trim().is_empty()
            || self.answer.len() > 2 * 1024 * 1024
            || self.label.len() > 8192
            || self.passage_start.is_some_and(|p| !p.iter().all(|n| n.is_finite()))
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid reading conversation record"));
        }
        // The storage budget applies to the complete serialized exchange. Check its
        // minimum size before allocating another copy of a potentially large prompt.
        if self.question.len().saturating_add(self.answer.len()) as u64 > MAX_RECORD {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Conversation record is too large"));
        }
        Ok(())
    }

    fn restore(&self, current: &str, generation: u64, page_count: usize, service: Service) -> Turn {
        let same_page = self.revision == current && self.page < page_count;
        Turn {
            measured_row: Default::default(),
            saved_id: Some(self.id.clone()),
            created_ms: self.created_ms,
            context_allowed: self.local && service == Service::Local,
            question: self.question.clone(),
            previews: Vec::new(),
            result: Some(Ok(self.answer.clone())),
            source: Source {
                page: self.page,
                label: self.label.clone(),
                document: self.document,
                generation: if same_page { generation } else { u64::MAX },
                selection: None,
                archived_selection: self.selected,
                passage_start: self.passage_start,
                page_text: self.page_text,
                image: self.image,
            },
        }
    }
}

/// Each document has its own directory; concurrent windows never rewrite a shared array.
#[derive(Clone)]
pub(crate) struct Archive(PathBuf);

impl Archive {
    pub(crate) fn for_path(path: &Path) -> Option<Self> {
        let key = fs::canonicalize(path).ok()?;
        let profile = crate::settings::resolution();
        let root = if cfg!(target_os = "macos") && matches!(profile.rule, craft::settings::Rule::Platform) {
            PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support/PdfCraft AI")
        } else {
            profile.dir.clone()?
        };
        Some(Self(root.join("Conversations").join(digest(key.as_os_str().as_encoded_bytes()))))
    }

    pub(super) fn directory(&self) -> &Path {
        &self.0
    }

    #[cfg(test)]
    pub(crate) fn in_directory(dir: PathBuf) -> Self {
        Self(dir)
    }

    pub(super) fn ensure_directory(&self) -> io::Result<()> {
        let mut dirs = fs::DirBuilder::new();
        dirs.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dirs.mode(0o700);
        }
        dirs.create(self.directory())
    }

    pub(crate) fn put(&self, row: &ArchivedTurn) -> io::Result<()> {
        row.validate()?;
        let bytes = serde_json::to_vec(row)?;
        if bytes.len() as u64 > MAX_RECORD {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Conversation record is too large"));
        }
        self.ensure_directory()?;
        // Independent windows can finish or import the same turn together. Protect the
        // existence check, then publish a complete file atomically; OS locks release on exit.
        let mut lock_options = fs::OpenOptions::new();
        lock_options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            lock_options.mode(0o600);
        }
        let lock = lock_options.open(self.0.join(".write-lock"))?;
        lock.lock()?;
        let path = self.0.join(format!("{}.json", row.id));
        match read_row(&path) {
            Ok(existing) if existing == *row => Ok(()),
            Ok(_) => Err(io::Error::new(io::ErrorKind::AlreadyExists, "Conflicting conversation record")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let options = craft::atomic::WriteOptions::default().with_new_file_permissions(craft::atomic::NewFilePermissions::Private);
                options.atomic_write(&path, &bytes)
            }
            Err(e) => Err(e),
        }
    }

    pub(crate) fn load(&self) -> io::Result<Vec<ArchivedTurn>> {
        let dir = match fs::read_dir(&self.0) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            other => other?,
        };
        let mut rows = Vec::new();
        for entry in dir {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "json") || !entry.file_type()?.is_file() {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|name| name.to_str()).filter(|name| is_hex(name, 32)) else { continue };
            let row = read_row(&path)?;
            if row.id != id {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "Mismatched conversation record"));
            }
            rows.push(row);
        }
        rows.sort_unstable_by(|a, b| (a.created_ms, &a.id).cmp(&(b.created_ms, &b.id)));
        Ok(rows)
    }
}

fn read_row(path: &Path) -> io::Result<ArchivedTurn> {
    let mut buf = Vec::new();
    fs::File::open(path)?.take(MAX_RECORD + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_RECORD {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Conversation record is too large"));
    }
    let row: ArchivedTurn = serde_json::from_slice(&buf)?;
    row.validate()?;
    Ok(row)
}

fn new_id() -> io::Result<String> {
    let mut id = [0; 16];
    getrandom::fill(&mut id).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(hex(&id))
}

#[derive(Clone)]
struct Revision {
    bytes: Arc<Vec<u8>>,
    hash: Arc<OnceLock<String>>,
}

impl Revision {
    fn hash(&self) -> &str {
        self.hash.get_or_init(|| digest(&self.bytes))
    }
}

pub(super) struct PendingRecord {
    archive: Archive,
    revision: Revision,
    row: ArchivedTurn,
}

impl PendingRecord {
    pub(super) fn id(&self) -> &str {
        &self.row.id
    }

    pub(super) fn save(mut self, answer: &str) -> io::Result<()> {
        self.row.revision = self.revision.hash().to_owned();
        self.row.answer = answer.to_owned();
        self.archive.put(&self.row)
    }
}

struct Snapshot {
    rows: Vec<ArchivedTurn>,
    revision: String,
}

/// Rehydrate once per file/revision. PDF hashing and disk I/O stay off the interface thread.
pub(super) struct OpenArchive {
    pub(super) path: String,
    archive: Archive,
    revision: Revision,
    generation: u64,
    loaded: Option<Receiver<Reply<Snapshot>>>,
    data: Option<Snapshot>,
    pub(super) epoch: u64,
    pub(super) error: Option<String>,
    pub(super) save_warning: Option<String>,
}

impl OpenArchive {
    pub(super) fn folder_link(&mut self, ui: &mut egui::Ui) {
        if !ui.link(tl!("Local conversation folder")).clicked() {
            return;
        }
        let opened = self.archive.ensure_directory().is_ok() && {
            #[cfg(target_os = "macos")]
            {
                objc2_foundation::NSURL::from_file_path(self.archive.directory())
                    .is_some_and(|url| objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url))
            }
            #[cfg(not(target_os = "macos"))]
            {
                url::Url::from_directory_path(self.archive.directory()).is_ok_and(|url| {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(url.as_str()));
                    true
                })
            }
        };
        if !opened {
            self.save_warning = Some(tl!("Could not open the conversation folder.").to_owned());
        }
    }

    pub(super) fn new(doc: &Document) -> Option<Self> {
        let path = doc.path.clone()?;
        Some(Self {
            archive: Archive::for_path(Path::new(&path))?,
            path,
            revision: Revision { bytes: doc.bytes.clone(), hash: Arc::default() },
            generation: doc.edit_generation(),
            loaded: None,
            data: None,
            epoch: 1,
            error: None,
            save_warning: None,
        })
    }

    pub(super) fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.loaded = None;
        self.data = None;
        self.error = None;
    }

    pub(super) fn update(&mut self, doc: &Document, ctx: &egui::Context) {
        if !Arc::ptr_eq(&self.revision.bytes, &doc.bytes) || self.generation != doc.edit_generation() {
            self.revision = Revision { bytes: doc.bytes.clone(), hash: Arc::default() };
            self.generation = doc.edit_generation();
            self.invalidate();
        }
        if self.loaded.is_none() && self.data.is_none() && self.error.is_none() {
            let archive = self.archive.clone();
            let revision = self.revision.clone();
            match background(ctx, move || {
                let rows = archive.load().map_err(|e| e.to_string())?;
                let hash = if rows.is_empty() { String::new() } else { revision.hash().to_owned() };
                Ok(Snapshot { rows, revision: hash })
            }) {
                Ok(work) => self.loaded = Some(work),
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(result) = self.loaded.as_ref().and_then(poll) {
            self.loaded = None;
            match result {
                Ok(data) => self.data = Some(data),
                Err(e) => self.error = Some(e),
            }
        }
    }

    pub(super) fn loading(&self) -> bool {
        self.loaded.is_some()
    }

    pub(super) fn restore(&self, chat: &mut Conversation, pages: usize, service: Service) {
        if chat.loaded_epoch == Some(self.epoch) {
            return;
        }
        chat.restored.clear();
        if let Some(snapshot) = &self.data {
            let live_ids: std::collections::HashSet<_> = chat.turns.iter().filter_map(|t| t.saved_id.as_ref()).collect();
            chat.restored.extend(
                snapshot
                    .rows
                    .iter()
                    .filter(|t| !live_ids.contains(&t.id))
                    .map(|row| row.restore(&snapshot.revision, self.generation, pages, service)),
            );
            chat.loaded_epoch = Some(self.epoch);
        }
    }

    pub(super) fn record(&self, question: &str, source: &Source, service: Service, created_ms: i64) -> io::Result<PendingRecord> {
        Ok(PendingRecord {
            archive: self.archive.clone(),
            revision: self.revision.clone(),
            row: ArchivedTurn {
                id: new_id()?,
                created_ms,
                question: question.to_owned(),
                answer: String::new(),
                page: source.page,
                label: source.label.clone(),
                document: source.document,
                selected: source.has_selection(),
                page_text: source.page_text,
                image: source.image,
                revision: String::new(),
                local: service == Service::Local,
                passage_start: source.passage_start,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exchange(local: bool, bytes: &[u8]) -> ArchivedTurn {
        ArchivedTurn {
            id: new_id().unwrap(),
            created_ms: 123,
            question: "/explain 术语".into(),
            answer: "第一点。\n\nSecond part.".into(),
            page: 1,
            label: "ii".into(),
            document: false,
            selected: true,
            page_text: true,
            image: false,
            local,
            revision: digest(bytes),
            passage_start: Some([40.0, 70.0]),
        }
    }

    #[test]
    fn independent_writers_and_retries_restore_both_answers_unchanged() {
        let root = craft::platform::temp::TempDir::new("reading-transcript").unwrap();
        let archive = Archive::in_directory(root.path().join("conversations"));
        let a = exchange(true, b"example");
        let b = ArchivedTurn { created_ms: a.created_ms + 10, ..exchange(false, b"example") };
        std::thread::scope(|scope| {
            for row in [&b, &a, &a] {
                let store = archive.clone();
                scope.spawn(move || store.put(row).unwrap());
            }
        });
        fs::write(archive.directory().join("zotero-enabled"), b"marker").unwrap();
        let reopened = Archive::in_directory(archive.directory().to_owned());
        assert_eq!(reopened.load().unwrap(), [a.clone(), b.clone()]);
        let collision = ArchivedTurn { answer: "different".to_owned(), ..a.clone() };
        assert_eq!(reopened.put(&collision).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(reopened.load().unwrap(), [a, b]);
        let empty = Archive::in_directory(root.path().join("other-document"));
        assert!(empty.load().unwrap().is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for entry in fs::read_dir(archive.directory()).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|ext| ext == "json")) {
                assert_eq!(entry.metadata().unwrap().permissions().mode() & 0o077, 0);
            }
        }
    }

    #[test]
    fn restore_keeps_source_scope_and_requires_consent_for_a_different_service() {
        let row = exchange(false, b"pdf bytes");
        let revision = digest(b"pdf bytes");
        let mut chat = Conversation::default();
        chat.restored.push(row.restore(&revision, 4, 2, Service::Local));
        assert!(chat.restored[0].source.has_selection());
        assert_eq!(chat.restored[0].source.passage_start, row.passage_start);
        let has_answer = |chat: &Conversation| chat.history(4, false).iter().any(|m| m.content == row.answer);
        assert!(!has_answer(&chat));
        chat.continue_restored = true;
        assert!(has_answer(&chat));
        chat.restored[0] = row.restore(&digest(b"different bytes"), 4, 2, Service::Local);
        assert_ne!(chat.restored[0].source.generation, 4);
        assert!(!has_answer(&chat));
        chat.restored[0] = row.restore(&revision, 4, 1, Service::Local);
        assert!(!has_answer(&chat));
        let local = ArchivedTurn { local: true, ..row };
        chat.restored[0] = local.restore(&revision, 4, 2, Service::Local);
        chat.continue_restored = false;
        assert!(chat.history(4, false).iter().any(|m| m.content == local.answer));
        chat.restored[0] = local.restore(&revision, 4, 2, Service::Compatible);
        assert!(chat.history(4, false).iter().all(|m| m.content != local.answer));
    }

    #[test]
    fn older_archives_keep_their_page_scope_when_document_reviews_are_restored() {
        let page = exchange(true, b"paper");
        let mut legacy = serde_json::to_value(&page).unwrap();
        legacy.as_object_mut().unwrap().remove("document");
        let legacy: ArchivedTurn = serde_json::from_value(legacy).unwrap();
        let document = ArchivedTurn { document: true, selected: false, passage_start: None, ..page };
        assert_eq!(legacy.restore(&legacy.revision, 4, 2, Service::Local).source.scope(), super::super::slash::Scope::Selection);
        assert_eq!(document.restore(&document.revision, 4, 2, Service::Local).source.scope(), super::super::slash::Scope::Document);
    }
}
