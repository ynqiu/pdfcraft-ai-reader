//! Run a single reading turn with a locally installed CLI and its own authentication.
mod claude_catalog;
pub(super) mod model_catalog;
mod opencode_default;
mod protocol;
use std::env;
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, Weak, mpsc::Receiver};
use std::time::{Duration, Instant};

use super::{Message, Reply, Service, connection, request_images};
use protocol::Kind;

const ANSWER_LIMIT: u64 = 2 * 1024 * 1024;
const PROMPT_LIMIT: usize = 256 * 1024;
// The CLI may report no events while the model reasons about an entire paper.
const IDLE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const MAX_TURN_TIME: Duration = Duration::from_secs(60 * 60);
const EVENT_LIMIT: u64 = 4 * ANSWER_LIMIT;

struct CliActivity {
    last_progress: Instant,
    sizes: (u64, u64),
}

impl CliActivity {
    fn idle_for(&mut self, now: Instant, event_bytes: u64, answer_bytes: u64) -> Duration {
        if self.sizes != (event_bytes, answer_bytes) {
            self.sizes = (event_bytes, answer_bytes);
            self.last_progress = now;
        }
        now.duration_since(self.last_progress)
    }
}

pub(super) struct Harnesses {
    pub(super) codex: Client,
    pub(super) claude: Client,
    pub(super) opencode: Client,
}

impl Default for Harnesses {
    fn default() -> Self {
        Self { codex: Client::new(Kind::Codex), claude: Client::new(Kind::Claude), opencode: Client::new(Kind::OpenCode) }
    }
}

impl Harnesses {
    #[cfg(test)]
    pub(super) fn unavailable() -> Self {
        let mut clients = Self::default();
        for client in [&mut clients.codex, &mut clients.claude, &mut clients.opencode] {
            client.checked = true;
        }
        clients
    }

    pub(super) fn discover(&mut self) {
        for client in [&mut self.codex, &mut self.claude, &mut self.opencode] {
            client.discover();
        }
    }

    pub(super) fn recheck(&mut self) {
        for client in [&mut self.codex, &mut self.claude, &mut self.opencode] {
            client.checked = false;
        }
        self.discover();
    }

    pub(super) fn get(&self, service: Service) -> Option<&Client> {
        match service {
            Service::Codex => Some(&self.codex),
            Service::ClaudeCode => Some(&self.claude),
            Service::OpenCode => Some(&self.opencode),
            _ => None,
        }
    }

    pub(super) fn get_mut(&mut self, service: Service) -> Option<&mut Client> {
        match service {
            Service::Codex => Some(&mut self.codex),
            Service::ClaudeCode => Some(&mut self.claude),
            Service::OpenCode => Some(&mut self.opencode),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct ModelCatalog {
    pub(super) models: Vec<model_catalog::Model>,
    pub(super) error: Option<String>,
    asked: bool,
    pending: Option<Receiver<Reply<Vec<model_catalog::Model>>>>,
}

impl ModelCatalog {
    pub(super) fn loading(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn default_choice_label(&self) -> String {
        let label = tl!("Default model");
        match self.models.iter().find(|model| model.id.is_empty()) {
            Some(default) => format!("{label} · {}", default.name),
            None => label.to_owned(),
        }
    }
}

pub(super) struct Client {
    kind: Kind,
    pub(super) model: String,
    detected_model: Option<String>,
    executable: Option<PathBuf>,
    checked: bool,
    catalog: ModelCatalog,
    jobs: Arc<Mutex<Jobs>>,
}

impl Client {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            model: String::new(),
            detected_model: None,
            executable: None,
            checked: false,
            catalog: Default::default(),
            jobs: Default::default(),
        }
    }

    pub(super) fn name(&self) -> &'static str {
        self.kind.name()
    }

    pub(super) fn missing_message(&self) -> String {
        crate::i18n::fmt(tl!("Install {cli}, then check again in Model settings."), &[("cli", self.name())])
    }

    pub(super) fn destination(&self) -> (Reply<String>, bool) {
        let target = match self.kind {
            Kind::Codex => tl!("OpenAI via Codex CLI").to_owned(),
            Kind::Claude => tl!("Anthropic via Claude Code").to_owned(),
            Kind::OpenCode => match self.provider_id() {
                Some(provider) => format!("OpenCode · {provider}"),
                _ => return (Err(tl!("Enter an OpenCode provider/model in Model settings.").to_owned()), false),
            },
        };
        (Ok(target), self.available())
    }

    pub(super) fn discover(&mut self) {
        if !self.checked {
            self.executable = executable(self.kind);
            if self.kind == Kind::OpenCode && self.executable.is_some() {
                self.detected_model = opencode_default::discover();
            }
            self.checked = true;
        }
    }

    pub(super) fn available(&self) -> bool {
        self.executable.is_some()
    }

    pub(super) fn missing(&self) -> bool {
        self.checked && !self.available()
    }

    pub(super) fn recipient_label(&self) -> &str {
        let model = self.effective_model();
        if model.is_empty() { self.kind.default_label() } else { model }
    }

    pub(super) fn label(&self) -> &str {
        if self.kind == Kind::Claude
            && let Some(model) = self.known_models().iter().find(|model| model.id == self.effective_model())
        {
            return &model.name;
        }
        self.recipient_label()
    }

    pub(super) fn detected_model(&self) -> Option<&str> {
        self.detected_model.as_deref()
    }

    pub(super) fn provider_id(&self) -> Option<&str> {
        let (provider, model) = self.effective_model().split_once('/')?;
        (self.kind == Kind::OpenCode && !provider.is_empty() && !model.is_empty()).then_some(provider)
    }

    pub(super) fn effective_model(&self) -> &str {
        let manual = self.model.trim();
        if manual.is_empty() { self.detected_model().unwrap_or_default() } else { manual }
    }

    pub(super) fn models(&mut self, ctx: &egui::Context, refresh: bool) -> &ModelCatalog {
        if let Some(result) = self.catalog.pending.as_ref().and_then(super::poll) {
            self.catalog.pending = None;
            match result {
                Ok(models) => {
                    self.catalog.models = models;
                    self.catalog.error = None;
                }
                Err(error) => self.catalog.error = Some(error),
            }
        }
        if (!self.catalog.asked || refresh) && !self.catalog.loading() {
            self.discover();
            self.catalog.asked = true;
            self.catalog.error = None;
            match self.request().and_then(|req| super::background(ctx, move || model_catalog::list(&req))) {
                Ok(rx) => self.catalog.pending = Some(rx),
                Err(error) => self.catalog.error = Some(error),
            }
        }
        &self.catalog
    }

    pub(super) fn cached_catalog(&self) -> &ModelCatalog {
        &self.catalog
    }

    pub(super) fn known_models(&self) -> &[model_catalog::Model] {
        &self.catalog.models
    }

    #[cfg(test)]
    pub(super) fn with_models(&mut self, models: Vec<model_catalog::Model>) {
        self.checked = true;
        self.executable = Some(PathBuf::from(self.kind.executable_name()));
        self.catalog = ModelCatalog { asked: true, models, ..Default::default() };
    }

    pub(super) fn settings(&mut self, ui: &mut egui::Ui) {
        let (label, hint, info) = match self.kind {
            Kind::Codex => (
                tl!("Codex model (optional)"),
                tl!("Use the built-in default model"),
                tl!("Uses your Codex sign-in to send this question and its PDF context to OpenAI. To sign in, run codex login in Terminal."),
            ),
            Kind::Claude => (
                tl!("Claude model (optional)"),
                tl!("Use the built-in default model"),
                tl!("Uses your Claude Code sign-in. To sign in, run claude auth login in Terminal."),
            ),
            Kind::OpenCode => (
                tl!("OpenCode model"),
                self.detected_model.as_deref().unwrap_or(tl!("provider/model")),
                tl!("Enter a built-in provider and model. To connect a provider, run opencode auth login in Terminal."),
            ),
        };
        if matches!(self.kind, Kind::Codex | Kind::Claude) {
            let label = if self.kind == Kind::Codex { tl!("Codex model") } else { tl!("Claude model (optional)") };
            let selected = if self.model.trim().is_empty() { self.catalog.default_choice_label() } else { self.label().to_owned() };
            super::picker_rows::settings_dropdown(ui, label, selected, |ui| {
                if let Some(model) = super::model_picker::cli_choices(ui, self, true) {
                    self.model = model;
                    ui.close();
                }
            });
            super::settings_form::detail(ui, |ui| {
                ui.collapsing(tl!("Enter a model ID manually"), |ui| {
                    connection::setting(ui, tl!("Model ID"), tl!("Enter the provider’s model ID"), &mut self.model, 128, None);
                });
            });
        } else {
            connection::setting(ui, label, hint, &mut self.model, 128, None);
        }
        super::settings_form::detail(ui, |ui| {
            super::settings_form::hint(ui, info);
            if ui.add(egui::Button::new(tl!("Check installation")).frame_when_inactive(false)).clicked() {
                self.checked = false;
                self.catalog.asked = false;
            }
        });
    }

    pub(super) fn request(&self) -> Reply<Request> {
        let executable = self.executable.clone().ok_or_else(|| self.missing_message())?;
        Ok(Request { kind: self.kind, executable, model: self.effective_model().to_owned(), effort: None, web_search: None, jobs: self.jobs.clone() })
    }
}

#[derive(Default)]
struct Jobs {
    closed: bool,
    children: Vec<Weak<Process>>,
}

impl Drop for Client {
    fn drop(&mut self) {
        let mut jobs = self.jobs.lock().unwrap_or_else(|p| p.into_inner());
        jobs.closed = true;
        for process in jobs.children.iter().filter_map(Weak::upgrade) {
            terminate(&mut process.child.lock().unwrap_or_else(|p| p.into_inner()));
            // A GUI process may exit before its worker gets a chance to drop TempDir.
            let _ = fs::remove_dir_all(&process.dir);
        }
    }
}

fn executable_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<_> = env::var_os("PATH").map(|path| env::split_paths(&path).filter(|d| d.is_absolute()).collect()).unwrap_or_default();
    // Finder-launched applications normally inherit only the system PATH.
    if let Some(home) = env::home_dir() {
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".opencode/bin"));
        dirs.push(home.join(".codex/packages/standalone/current/bin"));
    }
    #[cfg(target_os = "macos")]
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/Applications/Codex.app/Contents/Resources"].map(PathBuf::from));
    dirs
}

fn executable(kind: Kind) -> Option<PathBuf> {
    let name = format!("{}{}", kind.executable_name(), env::consts::EXE_SUFFIX);
    executable_dirs().into_iter().map(|dir| dir.join(&name)).find(|path| {
        let Ok(meta) = fs::metadata(path) else { return false };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 == 0 {
                return false;
            }
        }
        meta.is_file()
    })
}

pub(super) struct Request {
    kind: Kind,
    executable: PathBuf,
    model: String,
    pub(super) effort: Option<String>,
    pub(super) web_search: Option<String>,
    jobs: Arc<Mutex<Jobs>>,
}

impl Request {
    pub(super) fn chat(&self, messages: &[Message], images: &[&[u8]]) -> Reply<String> {
        let Some(terms) = self.web_search.as_deref() else {
            return self.run(messages, images, false, IDLE_TIMEOUT, MAX_TURN_TIME);
        };
        let terms = terms.trim();
        if self.kind != Kind::Codex
            || terms.is_empty()
            || terms.contains(['\r', '\n'])
            || terms.chars().nth(super::web_search::MAX_QUERY_CHARS).is_some()
        {
            return Err(tl!("Enter keywords for the web search.").to_owned());
        }
        let mut conversation = messages.to_vec();
        let question = conversation.last_mut().filter(|m| m.role == "user").ok_or_else(|| self.kind.failed())?;
        // Only the public terms go to a fresh process with web search. Keep PDF material,
        // selected files, private follow-ups, prior turns and images in the answer process.
        let results = self.run(&[Message::user(terms)], &[], true, IDLE_TIMEOUT, MAX_TURN_TIME)?;
        question.content.push_str("\n\nQuoted web search results (sources and excerpts):\n");
        question.content.push_str(&super::limited(&results, 8000));
        self.run(&conversation, images, false, IDLE_TIMEOUT, MAX_TURN_TIME)
    }

    fn run(&self, messages: &[Message], images: &[&[u8]], web_search: bool, idle_timeout: Duration, max_time: Duration) -> Reply<String> {
        let temporary = |_| tl!("Could not prepare the temporary CLI request.").to_string();
        let large = || tl!("The question is too large for the local CLI.").to_string();
        request_images::validate(images)?;
        if messages.iter().map(|m| m.content.len()).sum::<usize>() > PROMPT_LIMIT {
            return Err(large());
        }
        let prompt = serde_json::to_vec(messages).map_err(|_| large())?;
        if prompt.len() > PROMPT_LIMIT {
            return Err(large());
        }
        let mut dir = tempfile::Builder::new();
        dir.prefix("pdfcraft-reading-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            dir.permissions(fs::Permissions::from_mode(0o700));
        }
        let dir = dir.tempdir().map_err(temporary)?;
        let answer = dir.path().join("response");
        // An unnamed stdin file avoids a blocked writer if an executable exits early.
        let mut stdin = tempfile::tempfile_in(dir.path()).map_err(temporary)?;
        let mut cmd = self.command(dir.path());
        let events = self.prepare(&mut cmd, &prompt, images, &mut stdin, &answer, web_search)?;
        stdin.rewind().map_err(temporary)?;
        cmd.stdin(Stdio::from(stdin)).stderr(Stdio::null());
        let output_limit = self.kind.output_limit();
        let child = self.spawn(&mut cmd, dir.path())?;
        let start = Instant::now();
        let mut activity = CliActivity { last_progress: start, sizes: (0, 0) };
        loop {
            let event_bytes = events.metadata().map_err(temporary)?.len();
            let answer_bytes = if self.kind == Kind::Codex { fs::metadata(&answer).map_or(0, |info| info.len()) } else { event_bytes };
            if event_bytes > EVENT_LIMIT || answer_bytes > output_limit {
                return Err(tl!("The CLI answer exceeded the size limit.").into());
            }
            if let Some(status) = child.child.lock().unwrap_or_else(|p| p.into_inner()).try_wait().map_err(|_| self.kind.failed())? {
                if !status.success() {
                    return Err(self.kind.failed());
                }
                break;
            }
            if activity.idle_for(Instant::now(), event_bytes, answer_bytes) >= idle_timeout {
                return Err(crate::i18n::fmt(
                    tl!("{cli} has not reported progress. Check the network connection and try sending the question again."),
                    &[("cli", self.kind.name())],
                ));
            }
            if start.elapsed() >= max_time {
                return Err(
                    tl!("The CLI reached the time limit for one request. You can retry with a lower reasoning effort or a page selection.").into()
                );
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        if web_search {
            require_web_search(events)?;
        }
        let empty = || tl!("The CLI returned no complete answer.").to_owned();
        let mut text = String::new();
        File::open(answer).and_then(|file| file.take(output_limit + 1).read_to_string(&mut text)).map_err(|_| empty())?;
        if text.len() as u64 > output_limit {
            return Err(tl!("The CLI answer exceeded the size limit.").into());
        }
        if text.trim().is_empty() {
            return Err(empty());
        }
        self.kind.answer(text)
    }

    fn command(&self, cwd: &Path) -> Command {
        let mut cmd = Command::new(&self.executable);
        cmd.current_dir(cwd).env_clear();
        // Preserve the CLI's own credential store and OS networking, without inheriting API
        // keys, editor thread/daemon state or endpoint overrides from the launching shell.
        for key in [
            "HOME",
            "USERPROFILE",
            "LOCALAPPDATA",
            "APPDATA",
            "SYSTEMROOT",
            "CODEX_HOME",
            "CLAUDE_CONFIG_DIR",
            "XDG_DATA_HOME",
            "TMP",
            "TMPDIR",
            "TEMP",
            "LANG",
            "LC_ALL",
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "NO_PROXY",
            "no_proxy",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
        ] {
            if let Some(value) = env::var_os(key) {
                cmd.env(key, value);
            }
        }
        // Claude Code uses the macOS account name to find its saved sign-in in Keychain.
        #[cfg(target_os = "macos")]
        if self.kind == Kind::Claude
            && let Some(user) = env::var_os("USER")
        {
            cmd.env("USER", user);
        }
        // An npm-installed CLI also needs its Node interpreter when launched from Finder.
        if let Ok(search_path) = env::join_paths(executable_dirs()) {
            cmd.env("PATH", search_path);
        }
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x08000000);
        cmd
    }

    fn spawn(&self, cmd: &mut Command, dir: &Path) -> Reply<Arc<Process>> {
        let mut jobs = self.jobs.lock().unwrap_or_else(|p| p.into_inner());
        if jobs.closed {
            return Err(self.kind.failed());
        }
        let child = cmd.spawn().map_err(|_| tl!("Could not start the selected CLI. Check its installation.").to_owned())?;
        let child = Arc::new(Process { child: Mutex::new(child), dir: dir.to_owned() });
        jobs.children.retain(|job| job.strong_count() > 0);
        jobs.children.push(Arc::downgrade(&child));
        Ok(child)
    }
}

fn require_web_search(mut events: File) -> Reply<()> {
    let unconfirmed =
        || tl!("Codex did not report a completed web search. Retry or turn off web search to answer from the supplied sources.").to_owned();
    events.rewind().map_err(|_| unconfirmed())?;
    let stream = serde_json::Deserializer::from_reader(BufReader::new(events.take(EVENT_LIMIT))).into_iter::<serde_json::Value>();
    for event in stream {
        let event = event.map_err(|_| unconfirmed())?;
        // codex exec --json reports a server-side web_search_call as a completed web_search
        // item (verified with Codex CLI 0.178). A started call alone is insufficient.
        if event["type"] == "item.completed" && event["item"]["type"] == "web_search" {
            return Ok(());
        }
    }
    Err(unconfirmed())
}

/// Owns the subprocess until its exit is observed, including early returns and window shutdown.
struct Process {
    child: Mutex<Child>,
    dir: PathBuf,
}

impl Drop for Process {
    fn drop(&mut self) {
        terminate(self.child.get_mut().unwrap_or_else(|p| p.into_inner()));
    }
}

fn terminate(child: &mut Child) {
    if child.try_wait().is_ok_and(|status| status.is_some()) {
        return;
    }
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process_group};
        let _ = kill_process_group(Pid::from_child(child), Signal::KILL);
    }
    #[cfg(windows)]
    if let Some(root) = env::var_os("SYSTEMROOT") {
        use std::os::windows::process::CommandExt;
        let _ = Command::new(Path::new(&root).join("System32/taskkill.exe"))
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .creation_flags(0x08000000)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fixture(program: &str) -> (tempfile::TempDir, Client) {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("codex");
        fs::write(&executable, format!("#!/bin/sh\nset -eu\n{program}\n")).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let mut client = Client::new(Kind::Codex);
        client.model = "fixture-vision".into();
        client.executable = Some(executable);
        client.checked = true;
        (dir, client)
    }

    #[test]
    fn a_mock_cli_receives_the_history_and_image_and_only_its_final_answer_reaches_the_reader() {
        let program = r#"
            images='' model='' answer='' json=''
            for arg in "$@"; do
              case "$arg" in *PRIVATE_EXCERPT*) exit 91;; esac
            done
            while [ "$#" -gt 0 ]; do
              case "$1" in
                --json) json=yes;;
                --image) images="$images:$(cat "$2")"; shift;;
                --output-last-message) answer="$2"; shift;;
                --model) model="$2"; shift;;
              esac
              shift
            done
            test "$model" = fixture-vision
            test "$json" = yes
            test "$images" = ":page-fixture:screenshot-fixture"
            test -z "${CODEX_THREAD_ID:-}" && test -z "${OPENAI_API_KEY:-}"
            echo 'Internal diagnostic' >&2
            echo 'Intermediate output'
            echo "$PWD" > "$answer"
            cat >> "$answer"
        "#;
        let (_dir, client) = fixture(program);
        let messages = [
            Message::system("Reading instructions"),
            Message::user("Earlier question"),
            Message::assistant("Earlier answer"),
            Message::user("A new question containing PRIVATE_EXCERPT"),
        ];
        let result = client.request().unwrap().chat(&messages, &[b"page-fixture", b"screenshot-fixture"]).unwrap();
        let (cwd, reply) = result.split_once('\n').unwrap();
        assert!(!Path::new(cwd).exists(), "the temporary image and answer must be removed");
        let reply: serde_json::Value = serde_json::from_str(reply).unwrap();
        assert_eq!(reply, serde_json::to_value(messages).unwrap());
    }

    #[test]
    fn codex_separates_public_search_from_private_evidence_and_rejects_unfinished_lookups() {
        let (_dir, client) = fixture(
            r#"
            mode='' answer='' image=''
            while [ "$#" -gt 0 ]; do
              case "$1" in
                'web_search="live"') mode=live;;
                'web_search="disabled"') mode=disabled;;
                --output-last-message) answer="$2"; shift;;
                --image) image=$(cat "$2"); shift;;
              esac
              shift
            done
            prompt=$(cat)
            if [ "$mode" = live ]; then
              test -z "$image"
              case "$prompt" in *PRIVATE*) exit 2;; esac
              printf '%s\n' '{"type":"item.started","item":{"type":"web_search"}}'
              case "$prompt" in *'completed lookup'*) printf '%s\n' '{"type":"item.completed","item":{"type":"web_search"}}';; esac
              printf '%s' 'public result' > "$answer"
            else
              test "$mode" = disabled
              test "$image" = PRIVATE_IMAGE
              case "$prompt" in *PRIVATE_HISTORY*PRIVATE_FILE*) ;; *) exit 3;; esac
              case "$prompt" in *'public result'*) echo 'combined reply';; *) echo 'local reply';; esac > "$answer"
            fi
        "#,
        );
        let mut request = client.request().unwrap();
        let messages = [Message::assistant("PRIVATE_HISTORY"), Message::user("PRIVATE_FILE excerpt")];
        let images: &[&[u8]] = &[b"PRIVATE_IMAGE"];
        assert_eq!(request.chat(&messages, images).unwrap().trim(), "local reply");
        request.web_search = Some("lookup without a result".into());
        assert!(request.chat(&messages, images).is_err());
        request.web_search = Some("completed lookup".into());
        assert_eq!(request.chat(&messages, images).unwrap().trim(), "combined reply");
    }

    #[test]
    fn claude_reads_both_images_from_stdin_and_only_returns_the_completed_markdown() {
        let program = r#"
            input=$(cat)
            case "$input" in *earlier*current*cGFnZQ==*c2NyZWVu*) ;; *) exit 4 ;; esac
            printf '%s\n' '{"type":"assistant","message":{"content":"draft"}}' \
                '{"type":"result","subtype":"success","is_error":false,"result":"**Final**"}'
        "#;
        let (_dir, mut client) = fixture(program);
        client.kind = Kind::Claude;
        let messages = [Message::assistant("earlier"), Message::user("current")];
        assert_eq!(client.request().unwrap().chat(&messages, &[b"page", b"screen"]).unwrap(), "**Final**");
        assert!(
            Kind::Claude
                .answer(r#"{"type":"result","subtype":"success","is_error":false,"stop_reason":"max_tokens","result":"draft"}"#.into())
                .is_err()
        );
    }

    #[test]
    fn opencode_receives_separate_files_and_requires_a_finished_answer_from_the_selected_provider() {
        let program = r#"
            images=''
            while [ "$#" -gt 0 ]; do
              case "$1" in
                --file) images="$images:$(cat "$2")"; shift;;
                --model) test "$2" = demo/vision; shift;;
              esac
              shift
            done
            test "$images" = ":page:screen"
            test "$(dirname "$OPENCODE_DB")" -ef "$PWD"
            case "$OPENCODE_CONFIG_CONTENT" in *'"permission":{"*":"deny"}'*) ;; *) exit 5 ;; esac
            case "$(cat)" in *earlier*current*) ;; *) exit 6 ;; esac
            printf '%s\n' '{"type":"step_start"}' '{"type":"text","part":{"text":"**Final**"}}' \
                '{"type":"step_finish","part":{"reason":"stop"}}'
        "#;
        let (_dir, mut client) = fixture(program);
        client.kind = Kind::OpenCode;
        let messages = [Message::assistant("earlier"), Message::user("current")];
        assert!(client.request().unwrap().chat(&messages, &[]).is_err());
        client.model = "demo/vision".into();
        assert_eq!(client.request().unwrap().chat(&messages, &[b"page", b"screen"]).unwrap(), "**Final**");
        assert!(Kind::OpenCode.answer(r#"{"type":"text","part":{"text":"draft"}}"#.into()).is_err());
    }

    #[test]
    fn failed_partial_and_oversized_answers_are_not_published() {
        let program = r#"
            while [ "$1" != --output-last-message ]; do shift; done
            printf 'partial answer' > "$2"
            exit 1
        "#;
        let (_dir, client) = fixture(program);
        let messages = [Message::user("test")];
        assert_eq!(client.request().unwrap().chat(&messages, &[]).unwrap_err(), Kind::Codex.failed());

        let program = r#"
            while [ "$1" != --output-last-message ]; do shift; done
            dd if=/dev/zero of="$2" bs=1024 count=2049 2>/dev/null
        "#;
        let (_dir, client) = fixture(program);
        assert!(client.request().unwrap().chat(&messages, &[]).is_err());
    }

    #[test]
    fn continued_codex_events_keep_a_slow_turn_alive_until_the_final_answer() {
        let (_dir, client) = fixture(r#"printf '%s\n' '{"type":"item.completed"}'"#);
        let request = client.request().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let answer = temp.path().join("response");
        let mut cmd = request.command(temp.path());
        let mut stdin = tempfile::tempfile().unwrap();
        let events = request.prepare(&mut cmd, b"[]", &[], &mut stdin, &answer, false).unwrap();

        // Use the actual CLI output destination, with a logical clock so process startup and
        // host scheduling cannot consume the small artificial idle budget in this regression.
        let start = Instant::now();
        let mut now = start;
        let mut activity = CliActivity { last_progress: start, sizes: (0, 0) };
        let step = IDLE_TIMEOUT / 2;
        for _ in 0..3 {
            now += step;
            assert!(cmd.status().unwrap().success());
            let bytes = events.metadata().unwrap().len();
            assert!(bytes > activity.sizes.0);
            assert!(activity.idle_for(now, bytes, 0) < step);
            assert!(activity.idle_for(now + step / 2, bytes, 0) < IDLE_TIMEOUT);
        }
        assert!(now.duration_since(start) > IDLE_TIMEOUT);
        fs::write(&answer, "Finished reading").unwrap();
        let sizes = (events.metadata().unwrap().len(), answer.metadata().unwrap().len());
        assert!(activity.idle_for(now + step, sizes.0, sizes.1) < step);
        assert!(activity.idle_for(now + step + IDLE_TIMEOUT, sizes.0, sizes.1) >= IDLE_TIMEOUT);
    }

    #[test]
    fn a_timed_out_or_closed_client_stops_its_process_and_rejects_queued_requests() {
        let (_dir, client) = fixture(
            r#"printf '%s\n' '{"type":"turn.started"}'
               while :; do echo 'retrying' >&2; sleep 0.08; done"#,
        );
        let request = client.request().unwrap();
        let messages = [Message::user("test")];
        let stalled = request.run(&messages, &[], false, Duration::from_millis(300), Duration::from_secs(5)).unwrap_err();
        assert_eq!(
            stalled,
            crate::i18n::fmt(
                tl!("{cli} has not reported progress. Check the network connection and try sending the question again."),
                &[("cli", Kind::Codex.name())]
            )
        );
        let expired = request.run(&messages, &[], false, IDLE_TIMEOUT, Duration::ZERO).unwrap_err();
        assert_eq!(expired, tl!("The CLI reached the time limit for one request. You can retry with a lower reasoning effort or a page selection."));
        assert!(client.jobs.lock().unwrap().children.iter().all(|entry| entry.upgrade().is_none()));
        let executable = request.executable.clone();
        drop(client);
        assert!(executable.exists());
        assert_eq!(request.chat(&messages, &[]).unwrap_err(), Kind::Codex.failed());
    }

    #[test]
    fn closing_the_window_reaps_an_active_request_and_removes_its_page_image() {
        let (_dir, client) = fixture("exec sleep 60");
        let request = client.request().unwrap();
        let worker = std::thread::spawn(move || request.chat(&[Message::user("test")], &[b"page"]));
        let start = Instant::now();
        let process = loop {
            if let Some(job) = client.jobs.lock().unwrap().children.iter().find_map(Weak::upgrade) {
                break job;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "mock CLI did not start");
            std::thread::yield_now();
        };
        assert!(process.dir.join("image-0.png").is_file());
        drop(client);
        assert!(process.child.lock().unwrap().try_wait().unwrap().is_some());
        assert!(!process.dir.exists());
        assert!(worker.join().unwrap().is_err());
    }
}
