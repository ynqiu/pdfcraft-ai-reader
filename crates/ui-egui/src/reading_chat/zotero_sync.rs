//! Each completed exchange is its own Zotero note. Authors on two devices never need to
//! replace the same note, and a retry can rediscover a write whose response was lost.
use std::collections::{HashMap, HashSet};

use pdfcraft_engine::sign::keys::DigestAlg;

use super::archive::{Archive, ArchivedTurn};
use super::zotero_client::{CreateResult, Note, Zotero};
use super::zotero_note;

pub(super) struct SyncResult {
    pub(super) imported: bool,
    pub(super) warning: Option<String>,
}

pub(super) fn pull(client: &Zotero, archive: &Archive) -> Result<SyncResult, String> {
    reconcile(client, archive, false)
}

pub(super) fn sync(client: &Zotero, archive: &Archive) -> Result<SyncResult, String> {
    reconcile(client, archive, true)
}

trait Notebook {
    fn attachment(&self) -> &str;
    fn read(&self) -> Result<Vec<Note>, String>;
    fn create(&self, key: &str, html: &str) -> Result<CreateResult, String>;
}

impl Notebook for Zotero {
    fn attachment(&self) -> &str {
        self.attachment_key()
    }
    fn read(&self) -> Result<Vec<Note>, String> {
        self.notes()
    }
    fn create(&self, key: &str, html: &str) -> Result<CreateResult, String> {
        self.create_note(key, html)
    }
}

struct Contents {
    turns: HashMap<String, ArchivedTurn>,
    // A dedicated tag can survive a manual edit that removes the original page reference.
    // Reserve that key as well, so the reader never writes over the edited note.
    occupied: HashMap<String, Option<String>>,
    warning: Option<String>,
}

impl Contents {
    fn fetch(client: &impl Notebook) -> Result<Self, String> {
        let mut turns = HashMap::new();
        let mut occupied = HashMap::new();
        let mut warning = None;
        for note in client.read()? {
            let turn = match zotero_note::decode(&note, client.attachment()) {
                Ok(turn) => turn,
                Err(problem) => {
                    warning.get_or_insert(problem);
                    None
                }
            };
            occupied.insert(note.key, turn.as_ref().map(|t| t.id.clone()));
            if let Some(turn) = turn {
                turns.entry(turn.id.clone()).or_insert(turn);
            }
        }
        Ok(Self { turns, occupied, warning })
    }

    fn offer(&mut self, client: &impl Notebook, turn: &ArchivedTurn) -> Result<(), String> {
        if self.turns.contains_key(&turn.id) {
            return Ok(());
        }
        let html = match zotero_note::encode(turn, client.attachment()) {
            Ok(html) => html,
            Err(problem) => {
                self.warning.get_or_insert(problem);
                return Ok(());
            }
        };
        for attempt in 0..8 {
            let key = item_key(client.attachment(), &turn.id, attempt);
            if let std::collections::hash_map::Entry::Vacant(slot) = self.occupied.entry(key.clone()) {
                match client.create(&key, &html)? {
                    CreateResult::Created => {
                        slot.insert(Some(turn.id.clone()));
                        return Ok(());
                    }
                    CreateResult::Exists => {
                        let warning = self.warning.take();
                        *self = Self::fetch(client)?;
                        self.warning = self.warning.take().or(warning);
                    }
                }
                if self.turns.contains_key(&turn.id) {
                    return Ok(());
                }
            }
            if self.occupied.get(&key).is_some_and(Option::is_none) {
                self.warning.get_or_insert_with(|| tl!("An existing reading note has been edited. The local exchange has been kept.").to_owned());
                return Ok(());
            }
            // A different note owns this key. Try the next deterministic key without changing it.
        }
        self.warning.get_or_insert_with(|| tl!("Could not allocate a Zotero note for this exchange.").to_owned());
        Ok(())
    }
}

fn reconcile(client: &impl Notebook, archive: &Archive, write: bool) -> Result<SyncResult, String> {
    let local = archive.load().map_err(|e| e.to_string())?;
    let mut remote = Contents::fetch(client)?;
    let local_ids: HashSet<_> = local.iter().map(|t| &t.id).collect();
    let mut imported = false;
    for turn in remote.turns.values().filter(|t| !local_ids.contains(&t.id)) {
        archive.put(turn).map_err(|e| e.to_string())?;
        imported = true;
    }
    if write {
        for turn in &local {
            remote.offer(client, turn)?;
        }
    }
    Ok(SyncResult { imported, warning: remote.warning })
}

fn item_key(attachment: &str, id: &str, attempt: u8) -> String {
    // Eight 5-bit digits from a hash of both identities; compatible with Zotero's item-key
    // alphabet. The full independent 128-bit exchange ID is kept in the note itself.
    const ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
    let digest = DigestAlg::Sha256.digest(&[attachment.as_bytes(), id.as_bytes(), &[attempt]]);
    let bits = digest.iter().take(5).fold(0u64, |v, &b| (v << 8) | u64::from(b));
    (0..8).rev().map(|i| char::from(ALPHABET[((bits >> (i * 5)) & 31) as usize])).collect()
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    #[derive(Default)]
    struct Library {
        notes: RefCell<HashMap<String, String>>,
        lose_reply: Cell<bool>,
    }

    impl Notebook for Library {
        fn attachment(&self) -> &str {
            "ABCD2345"
        }

        fn read(&self) -> Result<Vec<Note>, String> {
            Ok(self.notes.borrow().iter().map(|(key, html)| Note { key: key.clone(), html: html.clone() }).collect())
        }

        fn create(&self, key: &str, html: &str) -> Result<CreateResult, String> {
            use std::collections::hash_map::Entry;
            match self.notes.borrow_mut().entry(key.to_owned()) {
                Entry::Occupied(_) => Ok(CreateResult::Exists),
                Entry::Vacant(place) => {
                    place.insert(html.to_owned());
                    if self.lose_reply.replace(false) { Err("disconnected".into()) } else { Ok(CreateResult::Created) }
                }
            }
        }
    }

    fn turn(id: char) -> ArchivedTurn {
        ArchivedTurn {
            id: id.to_string().repeat(32),
            created_ms: 17,
            question: format!("/explain 样本 {id} & A<B>\n\n?"),
            answer: "  段落\n\n <img src='ignored'> &amp;\r\n第二行".to_owned(),
            page: 2,
            label: "iv".to_owned(),
            document: false,
            selected: true,
            page_text: true,
            image: false,
            revision: "a".repeat(64),
            local: false,
            passage_start: Some([1.5, 10.0]),
        }
    }

    #[test]
    fn two_devices_recover_and_merge_complete_turns_after_a_lost_response() {
        let temp = tempfile::tempdir().unwrap();
        let one = Archive::in_directory(temp.path().join("one"));
        let two = Archive::in_directory(temp.path().join("two"));
        let notebook = Library::default();
        let first = turn('a');
        let second = ArchivedTurn { document: true, selected: false, passage_start: None, ..turn('b') };
        one.put(&first).unwrap();
        two.put(&second).unwrap();

        notebook.lose_reply.set(true);
        assert!(reconcile(&notebook, &one, true).is_err());
        assert!(!reconcile(&notebook, &one, true).unwrap().imported);
        // The note editor can add a versioned wrapper and serialize line breaks as HTML.
        for html in notebook.notes.borrow_mut().values_mut() {
            *html = format!("<div data-schema-version=\"9\">{}</div>", html.replace("<br/>", "<br>"));
        }
        let unrelated = zotero_note::encode(&turn('c'), "WXYZ9876").unwrap();
        notebook.notes.borrow_mut().insert("WXYZ2345".into(), unrelated.clone());

        assert!(reconcile(&notebook, &two, false).unwrap().imported);
        assert_eq!(two.load().unwrap(), [first.clone(), second.clone()]);
        assert_eq!(notebook.notes.borrow().len(), 2, "restoring on the second machine needs no write access");
        reconcile(&notebook, &two, true).unwrap();
        assert!(reconcile(&notebook, &one, false).unwrap().imported);
        assert_eq!(one.load().unwrap(), [first, second]);
        assert_eq!(notebook.notes.borrow()["WXYZ2345"], unrelated);
        assert_eq!(notebook.notes.borrow().len(), 3);
    }

    #[test]
    fn long_unicode_question_survives_reopening_and_note_sync() {
        let temp = tempfile::tempdir().unwrap();
        let local_dir = temp.path().join("local");
        let imported = Archive::in_directory(temp.path().join("imported"));
        let notebook = Library::default();
        let question = format!("{}\n最后一问？", "请解释 α 和 β 🧪 的差别。A < B & C\n".repeat(500));
        let original = ArchivedTurn { question, ..turn('a') };
        Archive::in_directory(local_dir.clone()).put(&original).unwrap();

        let reopened = Archive::in_directory(local_dir);
        assert_eq!(reopened.load().unwrap(), std::slice::from_ref(&original));
        assert!(reconcile(&notebook, &reopened, true).unwrap().warning.is_none());
        let pulled = reconcile(&notebook, &imported, false).unwrap();
        assert!(pulled.imported);
        assert!(pulled.warning.is_none());
        assert_eq!(imported.load().unwrap(), [original]);
    }

    #[test]
    fn preserving_a_note_manually_changed_in_zotero_does_not_duplicate_it() {
        let temp = tempfile::tempdir().unwrap();
        let archive = Archive::in_directory(temp.path().join("archive"));
        let row = turn('a');
        archive.put(&row).unwrap();
        let notebook = Library::default();
        reconcile(&notebook, &archive, true).unwrap();
        for html in notebook.notes.borrow_mut().values_mut() {
            *html = html.replace("第二行", "已修订");
        }
        reconcile(&notebook, &archive, true).unwrap();
        let cloud = notebook.notes.borrow();
        assert_eq!(cloud.len(), 1);
        assert!(cloud.values().next().unwrap().contains("已修订"));
        drop(cloud);

        let edited = "<p>Standalone changes without the original reference</p>";
        for html in notebook.notes.borrow_mut().values_mut() {
            *html = edited.to_owned();
        }
        let next = turn('b');
        archive.put(&next).unwrap();
        let malformed = "<p>#pdfcraft-chat-v1-";
        notebook.notes.borrow_mut().insert("ADDED234".into(), malformed.into());
        assert!(reconcile(&notebook, &archive, true).unwrap().warning.is_some());
        let cloud = notebook.notes.borrow();
        assert_eq!(cloud.len(), 3, "one unreadable item cannot block new exchanges");
        assert!(cloud.values().any(|html| html == edited));
        assert!(cloud.values().any(|html| html == malformed));
        assert_eq!(archive.load().unwrap(), [row, next]);
    }
}
