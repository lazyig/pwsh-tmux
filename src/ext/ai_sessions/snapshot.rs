//! The snapshot file: which AI agent sessions ran in which tmux session and window, its
//! location, (de)serialization, and how an entry becomes the command that resumes it.

use super::json::{self, Json};
use super::launch;
use std::path::{Path, PathBuf};

/// The snapshot format's version (the `version` member). A file of another version is
/// not read.
pub const VERSION: u64 = 1;

/// The AI agent CLIs that are recognised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Agent {
    /// Claude Code Remote Control (`claude rc`, `claude remote-control`): the server
    /// process, not the sessions it starts below itself. (Before Claude: at the same
    /// place in a pane it wins.)
    ClaudeRc,
    /// Claude Code (`claude`).
    Claude,
    /// OpenAI Codex CLI (`codex`).
    Codex,
    /// Antigravity CLI (`agy`).
    Agy,
}

impl Agent {
    pub const ALL: [Agent; 4] = [Agent::ClaudeRc, Agent::Claude, Agent::Codex, Agent::Agy];

    /// Its name in the snapshot, the option names and `#{pane_ai_agent}`.
    pub fn name(self) -> &'static str {
        match self {
            Agent::ClaudeRc => "claude-rc",
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Agy => "agy",
        }
    }

    pub fn from_name(s: &str) -> Option<Agent> {
        Agent::ALL.into_iter().find(|a| a.name() == s)
    }

    /// The user option with the command that resumes a session of this agent by its id
    /// (`#{ai_session_id}` and `#{ai_session_args}` in it are replaced), and its default.
    pub fn resume_option(self) -> (String, &'static str) {
        let default = match self {
            Agent::ClaudeRc => "claude remote-control --session-id #{ai_session_id} #{ai_session_args}",
            Agent::Claude => "claude --resume #{ai_session_id} #{ai_session_args}",
            Agent::Codex => "codex resume #{ai_session_id} #{ai_session_args}",
            Agent::Agy => "agy --conversation #{ai_session_id} #{ai_session_args}",
        };
        (format!("@ai-resume-{}", self.name()), default)
    }

    /// The user option with the command that continues the agent's last session in the
    /// directory, used when the session's id is not known, and its default.
    pub fn continue_option(self) -> (String, &'static str) {
        let default = match self {
            Agent::ClaudeRc => "claude remote-control --continue #{ai_session_args}",
            Agent::Claude => "claude --continue #{ai_session_args}",
            Agent::Codex => "codex resume --last #{ai_session_args}",
            Agent::Agy => "agy --continue #{ai_session_args}",
        };
        (format!("@ai-continue-{}", self.name()), default)
    }
}

/// One pane that ran an AI agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The tmux session the window is in (for a window in several sessions, such as a
    /// session group, the oldest of them).
    pub session: String,
    pub window_index: u32,
    pub window_name: String,
    /// The window's name came from automatic-rename (restored windows rename again).
    pub automatic_rename: bool,
    pub pane_index: u32,
    /// The window's layout (#{window_layout}): applied when every pane of the window is
    /// restored.
    pub window_layout: String,
    /// How many panes the window had (agents or not).
    pub window_panes: u32,
    /// The agent's working directory (where its session is resumed).
    pub cwd: String,
    pub agent: Agent,
    /// The agent's session (conversation) id, None when it could not be found.
    pub session_id: Option<String>,
    /// The options it was started with that a restore gives it again
    /// ([`launch::options`]).
    pub args: Vec<String>,
}

impl Entry {
    /// What tells this agent session apart from others (for not restoring one twice).
    pub fn key(&self) -> String {
        match &self.session_id {
            Some(id) => format!("{}:{id}", self.agent.name()),
            None => format!("{}:?:{}:{}:{}", self.agent.name(), self.session, self.window_index, self.cwd),
        }
    }
}

/// Whether `id` may be put in a command line: 1 to 128 of `A-Z a-z 0-9 . _ -`, the first
/// a letter or digit. (The ids of all three agents are UUIDs; anything else in a snapshot
/// is refused, so that a changed file cannot type other commands into a shell, nor an
/// option such as `--dangerously-skip-permissions` into the agent's command line.)
pub fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id.as_bytes()[0].is_ascii_alphanumeric() && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The command typed into a restored pane: the agent's resume template with the id, or
/// its continue template without one, with the options kept (`#{ai_session_args}`; a
/// template without it gets none). `option` looks up a user option (None when unset).
/// None when the id is not a [`valid_id`].
pub fn resume_command(agent: Agent, id: Option<&str>, args: &[String], option: impl Fn(&str) -> Option<String>) -> Option<String> {
    if id.is_some_and(|id| !valid_id(id)) {
        return None;
    }
    let (name, default) = if id.is_some() { agent.resume_option() } else { agent.continue_option() };
    let mut command = option(&name).unwrap_or_else(|| default.to_string());
    if let Some(id) = id {
        command = command.replace("#{ai_session_id}", id);
    }
    let args = launch::expansion(agent, &command, args);
    if args.is_empty() {
        // (with the space before it)
        command = command.replace(" #{ai_session_args}", "");
    }
    Some(command.replace("#{ai_session_args}", &args))
}

/// The snapshot as JSON (an entry per line, so a person can read it).
pub fn to_json(entries: &[Entry], saved_at: u64) -> String {
    let s = json::string;
    let mut out = format!("{{\n  \"version\": {VERSION},\n  \"saved_at\": {saved_at},\n  \"entries\": [");
    for (i, e) in entries.iter().enumerate() {
        out.push_str(if i == 0 { "\n    " } else { ",\n    " });
        let args = match e.args.as_slice() {
            [] => String::new(),
            words => format!(", \"args\": [{}]", words.iter().map(|w| s(w)).collect::<Vec<_>>().join(", ")),
        };
        out.push_str(&format!(
            "{{\"session\": {}, \"window_index\": {}, \"window_name\": {}, \"automatic_rename\": {}, \"pane_index\": {}, \"window_layout\": {}, \"window_panes\": {}, \"cwd\": {}, \"agent\": {}, \"session_id\": {}{args}}}",
            s(&e.session),
            e.window_index,
            s(&e.window_name),
            e.automatic_rename,
            e.pane_index,
            s(&e.window_layout),
            e.window_panes,
            s(&e.cwd),
            s(e.agent.name()),
            e.session_id.as_deref().map_or_else(|| "null".to_string(), s),
        ));
    }
    out.push_str(if entries.is_empty() { "]\n}\n" } else { "\n  ]\n}\n" });
    out
}

/// The entries of a snapshot, and how many were refused (an unknown agent, a bad id, a
/// missing member). Err when the file is not a snapshot of this [`VERSION`].
pub fn from_json(text: &str) -> Result<(Vec<Entry>, usize), String> {
    let v = json::parse(text).ok_or("not valid JSON")?;
    match v.get("version").and_then(Json::as_u64) {
        Some(VERSION) => {}
        Some(n) => return Err(format!("unsupported version {n}")),
        None => return Err("no version".into()),
    }
    let list = v.get("entries").and_then(Json::as_array).ok_or("no entries")?;
    let mut entries = Vec::new();
    let mut refused = 0;
    for e in list {
        match entry(e) {
            Some(e) => entries.push(e),
            None => refused += 1,
        }
    }
    Ok((entries, refused))
}

fn entry(e: &Json) -> Option<Entry> {
    let text = |k: &str| e.get(k).and_then(Json::as_str).map(str::to_string);
    let num = |k: &str| e.get(k).and_then(Json::as_u64).and_then(|n| u32::try_from(n).ok());
    let session_id = match e.get("session_id") {
        None | Some(Json::Null) => None,
        Some(Json::Str(id)) if valid_id(id) => Some(id.clone()),
        Some(_) => return None,
    };
    let session = text("session")?;
    let cwd = text("cwd")?;
    // names and directories are data, but none of them holds a control character
    if session.is_empty() || [&session, &cwd].iter().any(|s| s.chars().any(char::is_control)) {
        return None;
    }
    let agent = Agent::from_name(&text("agent")?)?;
    // (checked again, as the file may have been changed)
    let words: Option<Vec<String>> = e.get("args").and_then(Json::as_array).and_then(|a| a.iter().map(|w| w.as_str().map(str::to_string)).collect());
    let args = launch::options(agent, &words.unwrap_or_default());
    Some(Entry {
        session,
        window_index: num("window_index")?,
        window_name: text("window_name").unwrap_or_default(),
        automatic_rename: matches!(e.get("automatic_rename"), Some(Json::Bool(true))),
        pane_index: num("pane_index").unwrap_or(0),
        window_layout: text("window_layout").unwrap_or_default(),
        window_panes: num("window_panes").unwrap_or(0),
        cwd,
        agent,
        session_id,
        args,
    })
}

/// The name that tells this server's snapshot apart from other servers': the socket name
/// (-L, `default` without one), or for a socket path (-S) `s-` and a hash of it. A name
/// with characters that do not belong in a file name is hashed too.
pub fn label(socket_name: Option<&str>, socket_path: Option<&str>) -> String {
    if let Some(p) = socket_path.filter(|p| !p.is_empty()) {
        return format!("s-{:016x}", fnv1a(p.as_bytes()));
    }
    let name = socket_name.filter(|n| !n.is_empty()).unwrap_or("default");
    if name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) && !name.starts_with('.') {
        name.to_string()
    } else {
        format!("n-{:016x}", fnv1a(name.as_bytes()))
    }
}

/// FNV-1a, 64 bits: stable across builds and platforms (unlike std's hasher).
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

/// This server's label, from the variables the client sets for -L and -S.
pub fn own_label() -> String {
    let var = |k: &str| std::env::var(k).ok();
    // a relative -S path names the socket it is from the server's directory
    let path = var("PWSH_TMUX_SOCKET_PATH").map(|p| match std::fs::canonicalize(&p) {
        Ok(full) if Path::new(&p).is_relative() => full.to_string_lossy().into_owned(),
        _ => p,
    });
    label(var("PWSH_TMUX_SOCKET").as_deref(), path.as_deref())
}

/// The largest snapshot read (bigger files are not a snapshot this program wrote).
pub const MAX_SNAPSHOT: u64 = 1 << 20;

/// Reads at most `max` bytes of `path`: Err when it is bigger or not valid UTF-8, Ok(None)
/// when there is no such file.
pub fn read_capped(path: &Path, max: u64) -> std::io::Result<Option<String>> {
    use std::io::Read;
    let f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut buf = Vec::new();
    f.take(max + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max {
        return Err(std::io::Error::other(format!("larger than {max} bytes")));
    }
    String::from_utf8(buf).map(Some).map_err(|_| std::io::Error::other("not UTF-8"))
}

/// The snapshot at `path` (Ok(None) when there is none), read only from a directory and a
/// file that are the user's own and that no one else can write (on Unix), so another
/// user cannot have a snapshot restored into this server.
pub fn read_snapshot(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(m) => {
            if !m.file_type().is_file() {
                return Err(std::io::Error::other("not a regular file"));
            }
            private(&m)?;
        }
    }
    if let Some(dir) = path.parent() {
        private(&std::fs::symlink_metadata(dir)?)?;
    }
    read_capped(path, MAX_SNAPSHOT)
}

/// Err unless the file or directory is the user's own and no one else can write it.
#[cfg(unix)]
fn private(m: &std::fs::Metadata) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    if m.uid() != unsafe { libc::geteuid() } {
        return Err(std::io::Error::other("owned by another user"));
    }
    if m.mode() & 0o022 != 0 {
        return Err(std::io::Error::other("writable by others"));
    }
    Ok(())
}

#[cfg(not(unix))]
fn private(_m: &std::fs::Metadata) -> std::io::Result<()> {
    Ok(())
}

/// The directory of the snapshots: `$XDG_STATE_HOME/pwsh-tmux` (`~/.local/state/pwsh-tmux`
/// without it) on Unix, `%LOCALAPPDATA%\pwsh-tmux` on Windows.
pub fn state_dir() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(windows) {
        var("LOCALAPPDATA").or_else(|| var("USERPROFILE").map(|h| h.join("AppData").join("Local")))?
    } else {
        var("XDG_STATE_HOME").filter(|p| p.is_absolute()).or_else(|| var("HOME").map(|h| h.join(".local").join("state")))?
    };
    Some(base.join("pwsh-tmux"))
}

/// The snapshot file for `label` in `dir`.
pub fn file(dir: &Path, label: &str) -> PathBuf {
    dir.join(format!("ai-sessions-{label}.json"))
}

/// The one backup an automatic restore leaves: `<file>.restored`.
pub fn restored_file(file: &Path) -> PathBuf {
    let mut s = file.as_os_str().to_owned();
    s.push(".restored");
    PathBuf::from(s)
}

/// Writes `text` to `path` at once: a temporary file in the same directory (made 0700,
/// the file 0600 on Unix: it names directories and session ids), flushed, then renamed
/// over `path`.
pub fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().ok_or_else(|| std::io::Error::other("no directory"))?;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    // the directory must be a real one of the user's (not a link, nor another user's);
    // one made before by a looser umask is ours to tighten
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.file_type().is_dir() {
        return Err(std::io::Error::other(format!("{} is not a directory", dir.display())));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        private(&std::fs::symlink_metadata(dir)?).map_err(|e| std::io::Error::other(format!("{}: {e}", dir.display())))?;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    // a file left by a crash is removed; then the temporary file must be new (no link
    // followed)
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let result = (|| {
        let mut f = opts.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<Entry> {
        vec![
            Entry {
                session: "work".into(),
                window_index: 2,
                window_name: "a \"quoted\" #{name}".into(),
                automatic_rename: false,
                pane_index: 1,
                window_layout: "b25d,80x24,0,0{40x24,0,0,1,39x24,41,0,2}".into(),
                window_panes: 2,
                cwd: "/home/u/proj dir/한글".into(),
                agent: Agent::Claude,
                session_id: Some("7c4f0b9e-1d2a-4c3b-9e8f-0a1b2c3d4e5f".into()),
                args: vec!["--permission-mode".into(), "auto".into()],
            },
            Entry {
                session: "w2".into(),
                window_index: 0,
                window_name: "codex".into(),
                automatic_rename: true,
                pane_index: 0,
                window_layout: String::new(),
                window_panes: 1,
                cwd: r"C:\Users\u\src".into(),
                agent: Agent::Codex,
                session_id: None,
                args: Vec::new(),
            },
        ]
    }

    #[test]
    fn snapshots_read_back() {
        let text = to_json(&sample(), 1_800_000_000);
        assert!(text.contains("\"version\": 1") && text.contains("\"saved_at\": 1800000000"), "{text}");
        assert_eq!(from_json(&text), Ok((sample(), 0)));
        assert_eq!(from_json(&to_json(&[], 5)), Ok((vec![], 0)));
        assert!(from_json(&text.replace("\"version\": 1", "\"version\": 2")).is_err());
        assert!(from_json("{\"entries\": []}").is_err());
        assert!(from_json("not json").is_err());
    }

    #[test]
    fn bad_entries_are_refused() {
        let good = r#"{"session":"s","window_index":1,"cwd":"/","agent":"claude","session_id":"abc"}"#;
        let snap = |e: &str| format!("{{\"version\":1,\"entries\":[{good},{e}]}}");
        for bad in [
            r#"{"session":"s","window_index":1,"cwd":"/","agent":"claude","session_id":"x; rm -rf ~"}"#,
            r#"{"session":"s","window_index":1,"cwd":"/","agent":"claude","session_id":"$(id)"}"#,
            r#"{"session":"s","window_index":1,"cwd":"/","agent":"claude","session_id":5}"#,
            r#"{"session":"s","window_index":1,"cwd":"/","agent":"bash","session_id":"abc"}"#,
            r#"{"session":"s","window_index":-1,"cwd":"/","agent":"claude"}"#,
            r#"{"session":"","window_index":1,"cwd":"/","agent":"claude"}"#,
            r#"{"session":"s\n","window_index":1,"cwd":"/","agent":"claude"}"#,
            r#"{"window_index":1,"cwd":"/","agent":"claude"}"#,
        ] {
            let (entries, refused) = from_json(&snap(bad)).unwrap();
            assert_eq!((entries.len(), refused), (1, 1), "{bad}");
        }
        // an id that is missing or null: the continue command
        let (entries, _) = from_json(&snap(r#"{"session":"s","window_index":1,"cwd":"/","agent":"agy","session_id":null}"#)).unwrap();
        assert_eq!(entries[1].session_id, None);
    }

    #[test]
    fn options_are_saved_and_checked_again() {
        let snap = |extra: &str| format!("{{\"version\":1,\"entries\":[{{\"session\":\"s\",\"window_index\":1,\"cwd\":\"/\",\"agent\":\"claude\"{extra}}}]}}");
        let args = |extra: &str| from_json(&snap(extra)).unwrap().0[0].args.join(" ");
        // a file written before options were kept
        assert_eq!(args(""), "");
        assert_eq!(args(r#","args":["--model","opus"]"#), "--model opus");
        // a changed file: what would not have been kept is dropped
        assert_eq!(args(r#","args":["--model","x; rm -rf ~","--resume","a","$(id)","--verbose"]"#), "--verbose");
        assert_eq!(args(r#","args":["--verbose",5]"#), "");
        assert_eq!(args(r#","args":"--verbose""#), "");
        // no member without options
        assert!(!to_json(&from_json(&snap("")).unwrap().0, 0).contains("args"));
    }

    #[test]
    fn ids_are_checked() {
        for ok in ["7c4f0b9e-1d2a-4c3b-9e8f-0a1b2c3d4e5f", "a", "A.b_c-9", &"x".repeat(128)] {
            assert!(valid_id(ok), "{ok}");
        }
        for bad in ["", &"x".repeat(129), "a b", "a;b", "$(x)", "`x`", "a/b", "#{x}", "a\nb", "é", "--resume=x'", "--dangerously-skip-permissions", "-r", ".x", "_x"] {
            assert!(!valid_id(bad), "{bad}");
        }
    }

    #[test]
    fn resume_commands_come_from_templates() {
        let none = |_: &str| None;
        let id = "0123-abcd";
        assert_eq!(resume_command(Agent::Claude, Some(id), &[], none).as_deref(), Some("claude --resume 0123-abcd"));
        assert_eq!(resume_command(Agent::Codex, Some(id), &[], none).as_deref(), Some("codex resume 0123-abcd"));
        assert_eq!(resume_command(Agent::Agy, Some(id), &[], none).as_deref(), Some("agy --conversation 0123-abcd"));
        assert_eq!(resume_command(Agent::Claude, None, &[], none).as_deref(), Some("claude --continue"));
        assert_eq!(resume_command(Agent::Codex, None, &[], none).as_deref(), Some("codex resume --last"));
        assert_eq!(resume_command(Agent::Agy, None, &[], none).as_deref(), Some("agy --continue"));
        let mine = |n: &str| (n == "@ai-resume-claude").then(|| "my-claude -r #{ai_session_id} # #{ai_session_id}".to_string());
        assert_eq!(resume_command(Agent::Claude, Some(id), &[], mine).as_deref(), Some("my-claude -r 0123-abcd # 0123-abcd"));
        assert_eq!(resume_command(Agent::Claude, Some("a;b"), &[], none), None);
        assert_eq!(resume_command(Agent::ClaudeRc, Some("session_0aB"), &[], none).as_deref(), Some("claude remote-control --session-id session_0aB"));
        assert_eq!(resume_command(Agent::ClaudeRc, None, &[], none).as_deref(), Some("claude remote-control --continue"));
        assert_eq!(Agent::ClaudeRc.resume_option().0, "@ai-resume-claude-rc");
        assert_eq!(Agent::ClaudeRc.continue_option().0, "@ai-continue-claude-rc");
        assert_eq!(Agent::from_name("claude-rc"), Some(Agent::ClaudeRc));
        assert_eq!(Agent::from_name("claude"), Some(Agent::Claude));
        assert_eq!(Agent::Claude.resume_option().0, "@ai-resume-claude");
        assert_eq!(Agent::Agy.continue_option().0, "@ai-continue-agy");
    }

    #[test]
    fn templates_get_the_kept_options() {
        let none = |_: &str| None;
        let args: Vec<String> = ["--model", "m"].map(String::from).to_vec();
        for (agent, resumed, continued) in [
            (Agent::ClaudeRc, "claude remote-control --session-id i1 --model m", "claude remote-control --continue --model m"),
            (Agent::Claude, "claude --resume i1 --model m", "claude --continue --model m"),
            (Agent::Codex, "codex resume i1 --model m", "codex resume --last --model m"),
            (Agent::Agy, "agy --conversation i1 --model m", "agy --continue --model m"),
        ] {
            assert_eq!(resume_command(agent, Some("i1"), &args, none).as_deref(), Some(resumed));
            assert_eq!(resume_command(agent, None, &args, none).as_deref(), Some(continued));
        }
        let mine = |_: &str| Some("x #{ai_session_args} -- #{ai_session_id}".to_string());
        assert_eq!(resume_command(Agent::Claude, Some("i1"), &args, mine).as_deref(), Some("x --model m -- i1"));
        assert_eq!(resume_command(Agent::Claude, Some("i1"), &[], mine).as_deref(), Some("x -- i1"));
        let without = |_: &str| Some("x #{ai_session_id}".to_string());
        assert_eq!(resume_command(Agent::Claude, Some("i1"), &args, without).as_deref(), Some("x i1"));
    }

    #[test]
    fn labels_name_the_server() {
        assert_eq!(label(None, None), "default");
        assert_eq!(label(Some(""), Some("")), "default");
        assert_eq!(label(Some("work"), None), "work");
        assert_eq!(label(Some("t-ext.1_2"), None), "t-ext.1_2");
        let s = label(Some("work"), Some("/tmp/sock"));
        assert!(s.starts_with("s-") && s.len() == 18, "{s}");
        assert_eq!(s, label(None, Some("/tmp/sock")));
        assert_ne!(s, label(None, Some("/tmp/sock2")));
        for odd in ["a/b", "..", ".hidden", "a b", "é"] {
            let l = label(Some(odd), None);
            assert!(l.starts_with("n-") && l.len() == 18, "{odd} -> {l}");
        }
        // stable across releases: the hash is FNV-1a
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
        let dir = Path::new("state");
        assert_eq!(file(dir, "work"), dir.join("ai-sessions-work.json"));
        assert_eq!(restored_file(&file(dir, "work")), dir.join("ai-sessions-work.json.restored"));
    }

    #[test]
    fn writes_are_atomic_and_private() {
        let dir = std::env::temp_dir().join(format!("pwsh-tmux-ai-snap-{}", std::process::id()));
        let path = file(&dir.join("sub"), "x");
        write_atomic(&path, "one").unwrap();
        write_atomic(&path, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
        // no temporary file is left behind
        assert_eq!(std::fs::read_dir(dir.join("sub")).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(dir.join("sub")).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
