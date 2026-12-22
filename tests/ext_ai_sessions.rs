//! ext-ai-sessions: AI agent sessions found in panes are written to a snapshot, which a
//! new server restores before its first command.
#![cfg(feature = "ext-ai-sessions")]

mod common;
use common::*;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A server with the extensions on, its own home (where the agents' records and the
/// snapshot are) and `bin` first on PATH (for fake agents).
struct Ai {
    ctx: Ctx,
    dir: PathBuf,
}

impl Ai {
    fn new(name: &str) -> Ai {
        Ai::with(Ctx::with_ext(name), name)
    }

    fn with(ctx: Ctx, name: &str) -> Ai {
        let dir = std::env::temp_dir().join(format!("pwsh-tmux-ext-ai-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["home", "bin", "proj"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        // (zsh would start its new-user wizard in a home without startup files)
        std::fs::write(dir.join("home/.zshrc"), "").unwrap();
        let dir = if cfg!(unix) { std::fs::canonicalize(&dir).unwrap() } else { dir };
        Ai { ctx, dir }
    }

    fn home(&self) -> PathBuf {
        self.dir.join("home")
    }

    fn command(&self) -> Command {
        let mut c = self.ctx.command();
        let path = std::env::join_paths(std::iter::once(self.dir.join("bin")).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap();
        c.env("HOME", self.home()).env("PATH", path);
        if cfg!(windows) {
            c.env("USERPROFILE", self.home()).env("LOCALAPPDATA", self.home().join("AppData").join("Local"));
        }
        c
    }

    fn cmd(&self, args: &[&str]) -> (bool, String) {
        let out = self.command().args(args).output().expect("run pwsh-tmux");
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr))
    }

    fn ok(&self, args: &[&str]) -> String {
        let (ok, text) = self.cmd(args);
        assert!(ok, "{args:?} failed: {text}");
        text
    }

    /// The snapshot file of this server.
    fn snapshot(&self) -> PathBuf {
        let dir = if cfg!(windows) { self.home().join("AppData").join("Local") } else { self.home().join(".local").join("state") };
        dir.join("pwsh-tmux").join(format!("ai-sessions-{}.json", self.ctx.socket))
    }

    fn restored(&self) -> PathBuf {
        PathBuf::from(format!("{}.restored", self.snapshot().display()))
    }

    /// A configuration file with `text`, for -f.
    fn config(&self, text: &str) -> String {
        let path = self.dir.join("test.conf");
        std::fs::write(&path, text).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn windows(&self, session: &str) -> String {
        self.ok(&["list-windows", "-t", session, "-F", "#{window_index} #{window_name} #{window_panes}"])
    }

    /// Waits until pane `target` shows `text`.
    fn wait_text(&self, target: &str, text: &str) {
        wait_for(&format!("{text} in {target}"), || self.ok(&["capture-pane", "-p", "-J", "-t", target]).contains(text));
    }
}

impl Drop for Ai {
    fn drop(&mut self) {
        let _ = self.cmd(&["kill-server"]);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// `s` as a JSON string.
fn js(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A snapshot entry.
fn entry(session: &str, index: u32, name: &str, pane: u32, panes: u32, cwd: &Path, agent: &str, id: Option<&str>) -> String {
    format!(
        "{{\"session\":{},\"window_index\":{index},\"window_name\":{},\"pane_index\":{pane},\"window_layout\":\"\",\"window_panes\":{panes},\"cwd\":{},\"agent\":{},\"session_id\":{}}}",
        js(session),
        js(name),
        js(&cwd.to_string_lossy()),
        js(agent),
        id.map_or_else(|| "null".to_string(), js),
    )
}

fn write_snapshot(ai: &Ai, entries: &[String]) {
    let path = ai.snapshot();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, format!("{{\"version\":1,\"saved_at\":0,\"entries\":[{}]}}", entries.join(","))).unwrap();
    // (as the server writes them: a snapshot others could write is not restored)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path.parent().unwrap(), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

/// Resume commands that only print what they were given.
const TEMPLATES: &str = "set -g @ai-resume-claude 'echo RESUMED-#{ai_session_id}'\nset -g @ai-continue-codex 'echo CONTINUED-codex'\n";

#[test]
fn a_snapshot_is_restored_before_the_first_command() {
    let ai = Ai::new("ext-ai-start");
    let proj = ai.dir.join("proj");
    write_snapshot(
        &ai,
        &[
            entry("work", 3, "agents", 0, 2, &proj, "claude", Some("aaaa-1")),
            entry("work", 3, "agents", 1, 2, &proj, "claude", Some("bbbb-2")),
            entry("work", 7, "cx", 0, 1, &proj, "codex", None),
            // refused: an id that is not one, and one that would be an option
            entry("work", 9, "bad", 0, 1, &proj, "claude", Some("x; touch pwned")),
            entry("work", 10, "flag", 0, 1, &proj, "claude", Some("--dangerously-skip-permissions")),
        ],
    );
    let cfg = ai.config(TEMPLATES);
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    assert_eq!(ai.ok(&["list-sessions", "-F", "#{session_name}"]), "other\nwork\n");
    assert_eq!(ai.windows("work"), "3 agents 2\n7 cx 1\n");
    ai.wait_text("work:3.0", "RESUMED-aaaa-1");
    ai.wait_text("work:3.1", "RESUMED-bbbb-2");
    ai.wait_text("work:7.0", "CONTINUED-codex");
    assert_eq!(ai.ok(&["display-message", "-p", "-t", "work:3.0", "#{pane_current_path}"]).trim_end(), proj.to_string_lossy());
    let messages = ai.ok(&["show-messages"]);
    assert!(messages.contains("ai-sessions: restored 3 of 5 panes") && messages.contains("(2 refused)"), "{messages}");
    // restored once: the snapshot is now the backup, and the new one has what was
    // restored (not what was refused)
    assert!(ai.restored().exists());
    let text = std::fs::read_to_string(ai.snapshot()).unwrap();
    assert!(text.contains("aaaa-1") && text.contains("bbbb-2") && text.contains("\"codex\"") && !text.contains("pwned") && !text.contains("--dangerously"), "{text}");
    // and nothing restored is restored again
    assert_eq!(ai.ok(&["ai-restore", "-n"]), "");
    ai.ok(&["ai-restore"]);
    assert_eq!(ai.windows("work"), "3 agents 2\n7 cx 1\n");
    assert!(!ai.dir.join("proj/pwned").exists());
}

/// attach-session starts the server (CMD_STARTSERVER), so a plain attach after a reboot
/// finds the restored sessions
#[test]
fn attach_starts_the_server_and_restores() {
    let ai = Ai::new("ext-ai-attach");
    let proj = ai.dir.join("proj");
    write_snapshot(&ai, &[entry("work", 2, "agent", 0, 1, &proj, "claude", Some("cccc-3"))]);
    let cfg = ai.config(TEMPLATES);
    // stdin is not a terminal, so the attach itself fails once the session is found
    let _ = ai.command().args(["-f", &cfg, "attach", "-t", "work"]).output().unwrap();
    assert_eq!(ai.windows("work"), "2 agent 1\n");
    ai.wait_text("work:2.0", "RESUMED-cccc-3");
}

/// a server started from a Claude Code tool does not hand that session's markers to its
/// panes (a claude there would save nothing), but keeps other Claude Code settings
#[test]
fn claude_session_markers_are_not_given_to_panes() {
    let ai = Ai::new("ext-ai-markers");
    let out = ai.command()
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_CHILD_SESSION", "1")
        .env("CLAUDE_CODE_SESSION_ID", "parent")
        .env("CLAUDE_CODE_USE_BEDROCK", "1")
        .args(["-f", &ai.config(""), "new-session", "-d", "-s", "m"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    for name in ["CLAUDECODE", "CLAUDE_CODE_CHILD_SESSION", "CLAUDE_CODE_SESSION_ID"] {
        assert!(!ai.cmd(&["show-environment", "-g", name]).0, "{name} is still set");
    }
    assert_eq!(ai.ok(&["show-environment", "-g", "CLAUDE_CODE_USE_BEDROCK"]).trim_end(), "CLAUDE_CODE_USE_BEDROCK=1");
}

#[test]
fn a_taken_index_moves_the_window_and_sessions_are_kept() {
    let ai = Ai::new("ext-ai-taken");
    let proj = ai.dir.join("proj");
    write_snapshot(&ai, &[entry("main", 1, "agent #1", 0, 1, &proj, "claude", Some("cccc-3"))]);
    // the configuration made session main with window 1 already
    let cfg = ai.config(&format!("{TEMPLATES}new-session -d -s main -n mine\n"));
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    // (the name is data: its # is not a format)
    assert_eq!(ai.windows("main"), "1 mine 1\n2 agent #1 1\n");
    ai.wait_text("main:2", "RESUMED-cccc-3");
}

#[test]
fn restore_off_keeps_the_snapshot_for_ai_restore() {
    let ai = Ai::new("ext-ai-off");
    let proj = ai.dir.join("proj");
    write_snapshot(&ai, &[entry("work", 2, "agents", 0, 1, &proj, "claude", Some("dddd-4"))]);
    let cfg = ai.config(&format!("{TEMPLATES}set -g @ai-restore off\n"));
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    assert_eq!(ai.ok(&["list-sessions", "-F", "#{session_name}"]), "other\n");
    assert!(ai.snapshot().exists());
    // what would be restored
    let plan = ai.ok(&["ai-restore", "-n"]);
    assert!(plan.starts_with("work:2.0 claude dddd-4 ") && plan.trim_end().ends_with(": echo RESUMED-dddd-4"), "{plan}");
    assert_eq!(ai.ok(&["list-sessions", "-F", "#{session_name}"]), "other\n");
    ai.ok(&["ai-restore"]);
    assert_eq!(ai.windows("work"), "2 agents 1\n");
    ai.wait_text("work:2", "RESUMED-dddd-4");
    // a manual restore leaves the file, and does not restore twice
    assert!(ai.snapshot().exists());
    ai.ok(&["ai-restore"]);
    assert_eq!(ai.windows("work"), "2 agents 1\n");
    let list = ai.ok(&["ai-list"]);
    assert!(list.starts_with(&format!("snapshot: {}\n", ai.snapshot().display())), "{list}");
}

#[test]
fn no_ext_restores_nothing_and_refuses_the_commands() {
    let ai = Ai::with(Ctx::new("ext-ai-noext"), "ext-ai-noext");
    let proj = ai.dir.join("proj");
    write_snapshot(&ai, &[entry("work", 2, "agents", 0, 1, &proj, "claude", Some("eeee-5"))]);
    let cfg = ai.config(TEMPLATES);
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    assert_eq!(ai.ok(&["list-sessions", "-F", "#{session_name}"]), "other\n");
    assert!(ai.snapshot().exists());
    let (ok, text) = ai.cmd(&["ai-list"]);
    assert!(!ok && text.contains("extensions are turned off"), "{text}");
    assert_eq!(ai.ok(&["display-message", "-p", "[#{pane_ai_agent}]"]), "[]\n");
}

/// A fake Claude Code: writes its session record as Claude Code does, then becomes
/// `sleep` (the record's pid stays its own).
#[cfg(target_os = "linux")]
fn fake_claude(ai: &Ai) {
    use std::os::unix::fs::PermissionsExt;
    let script = "#!/bin/sh\nmkdir -p \"$HOME/.claude/sessions\"\nprintf '{\"pid\":%d,\"sessionId\":\"%s\",\"cwd\":\"%s\",\"kind\":\"interactive\",\"status\":\"idle\"}' $$ \"$FAKE_ID\" \"$PWD\" > \"$HOME/.claude/sessions/$$.json\"\nexec sleep 600\n";
    let path = ai.dir.join("bin/claude");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Waits (longer than wait_for: the panes are looked at every 5 seconds) until `f`.
#[cfg(target_os = "linux")]
fn wait_long(what: &str, mut f: impl FnMut() -> bool) {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(40) {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("timed out waiting for {what}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_claude_pane_comes_back_after_kill_server() {
    let ai = Ai::new("ext-ai-claude");
    fake_claude(&ai);
    let proj = ai.dir.join("proj");
    let id = "0f9e8d7c-6b5a-4321-8765-43210fedcba9";
    let cfg = ai.config(TEMPLATES);
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "work", "-n", "agent", "-c", &proj.to_string_lossy(), "-e", &format!("FAKE_ID={id}"), "claude"]);
    ai.ok(&["new-window", "-d", "-t", "work:4", "-n", "shell"]);
    wait_long("the snapshot", || std::fs::read_to_string(ai.snapshot()).is_ok_and(|t| t.contains(id)));
    let text = std::fs::read_to_string(ai.snapshot()).unwrap();
    for part in ["\"session\": \"work\"", "\"window_index\": 1", "\"window_name\": \"agent\"", "\"agent\": \"claude\"", &format!("\"cwd\": {}", js(&proj.to_string_lossy()))] {
        assert!(text.contains(part), "{part} in {text}");
    }
    assert_eq!(ai.ok(&["display-message", "-p", "-t", "work:1", "#{pane_ai_agent} #{pane_ai_session_id}"]), format!("claude {id}\n"));
    assert_eq!(ai.ok(&["display-message", "-p", "-t", "work:4", "[#{pane_ai_agent}]"]), "[]\n");
    assert!(ai.ok(&["ai-list"]).contains(&format!("work:1.0 claude {id} {}\n", proj.display())));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(ai.snapshot()).unwrap().permissions().mode() & 0o777, 0o600);

    // kill-server leaves the snapshot as it was
    ai.ok(&["kill-server"]);
    wait_for("the server to go", || !ai.cmd(&["list-sessions"]).0);
    assert_eq!(std::fs::read_to_string(ai.snapshot()).unwrap(), text);

    // a new server brings back the agent's window only
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    assert_eq!(ai.windows("work"), "1 agent 1\n");
    ai.wait_text("work:1", &format!("RESUMED-{id}"));
    assert!(ai.restored().exists() && std::fs::read_to_string(ai.snapshot()).unwrap().contains(id));
    ai.ok(&["ai-restore"]);
    assert_eq!(ai.windows("work"), "1 agent 1\n");
}

#[cfg(target_os = "linux")]
#[test]
fn an_agent_that_ends_drops_out_of_the_snapshot() {
    let ai = Ai::new("ext-ai-ends");
    fake_claude(&ai);
    let id = "1234abcd-0000-4000-8000-000000000001";
    ai.ok(&["new-session", "-d", "-s", "work", "-e", &format!("FAKE_ID={id}"), "claude"]);
    ai.ok(&["new-window", "-d", "-t", "work:4", "-n", "shell"]);
    wait_long("the snapshot", || std::fs::read_to_string(ai.snapshot()).is_ok_and(|t| t.contains(id)));
    let pid = ai.ok(&["display-message", "-p", "-t", "work:1", "#{pane_pid}"]);
    assert!(Command::new("kill").arg(pid.trim()).status().unwrap().success());
    wait_long("an empty snapshot", || std::fs::read_to_string(ai.snapshot()).is_ok_and(|t| !t.contains(id) && t.contains("\"entries\": []")));
    // ai-save writes now
    ai.ok(&["ai-save"]);
    assert!(std::fs::read_to_string(ai.snapshot()).unwrap().contains("\"entries\": []"));
}

/// The ai-* commands do not take tmux's prefixes: `a` is still attach-session (the only
/// tmux command starting with it), and `ai-li` is still ai-list (`ai-l` too without
/// ext-ai-agents, whose ai-ls shares it).
#[test]
fn tmux_prefixes_keep_their_commands() {
    for ai in [Ai::new("ext-ai-prefix"), Ai::with(Ctx::new("ext-ai-prefix-noext"), "ext-ai-prefix-noext")] {
        ai.ok(&["new-session", "-d", "-s", "s1"]);
        // (without a terminal attach fails, but as attach-session)
        let (ok, text) = ai.cmd(&["a", "-t", "s1"]);
        assert!(!ok && !text.contains("unknown command") && !text.contains("ambiguous"), "{text}");
        // (and a configuration line with it parses as attach-session too)
        let (_, text) = ai.cmd(&["source-file", "-n", &ai.config("a -t s1\n")]);
        assert!(!text.contains("unknown command") && !text.contains("ambiguous"), "{text}");
        let prefix = if cfg!(feature = "ext-ai-agents") { "ai-li" } else { "ai-l" };
        let (_, text) = ai.cmd(&[prefix]);
        assert!(!text.contains("unknown command") && !text.contains("ambiguous"), "{text}");
        // an ai-* prefix of several is ambiguous as any other
        let (ok, text) = ai.cmd(&["source-file", "-n", &ai.config("ai\n")]);
        let all = if cfg!(feature = "ext-ai-agents") {
            "ai-list, ai-restore, ai-save, ai-help, ai-kill, ai-ls, ai-next, ai-read, ai-run, ai-send, ai-wait"
        } else {
            "ai-list, ai-restore, ai-save"
        };
        assert!(!ok && text.contains(&format!("ambiguous command: ai, could be: {all}")), "{text}");
    }
}

/// A server that cannot listen (its socket path is too long) runs the configuration, but
/// leaves the snapshot for the server that will.
#[cfg(unix)]
#[test]
fn a_server_that_cannot_listen_leaves_the_snapshot() {
    let ai = Ai::new("ext-ai-nolisten");
    let proj = ai.dir.join("proj");
    write_snapshot(&ai, &[entry("work", 2, "agents", 0, 1, &proj, "claude", Some("ffff-6"))]);
    let long = ai.dir.join("x".repeat(120));
    std::fs::create_dir_all(&long).unwrap();
    let cfg = ai.config(TEMPLATES);
    let out = ai.command().env("PWSH_TMUX_TMPDIR", &long).args(["-f", &cfg, "new-session", "-d", "-s", "other"]).output().unwrap();
    assert!(!out.status.success());
    assert!(ai.snapshot().exists() && !ai.restored().exists());
    // the next server restores it
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    assert_eq!(ai.windows("work"), "2 agents 1\n");
    assert!(ai.restored().exists() && std::fs::read_to_string(ai.snapshot()).unwrap().contains("ffff-6"));
}

/// A server that restores and goes before its agents are found running (one started
/// while the machine shuts down) leaves them in the snapshot for the next server; a
/// server that finds only the backup says ai-restore can restore it.
#[test]
fn a_server_gone_before_its_agents_start_leaves_them_to_the_next() {
    let ai = Ai::new("ext-ai-shutdown");
    let proj = ai.dir.join("proj");
    write_snapshot(&ai, &[entry("work", 2, "agents", 0, 1, &proj, "claude", Some("eeee-5"))]);
    let cfg = ai.config(TEMPLATES);
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    assert_eq!(ai.windows("work"), "2 agents 1\n");
    // (the resume command only prints: no agent is ever found running)
    ai.ok(&["kill-server"]);
    wait_for("the server to go", || !ai.cmd(&["list-sessions"]).0);
    assert!(std::fs::read_to_string(ai.snapshot()).unwrap().contains("eeee-5"));
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    assert_eq!(ai.windows("work"), "2 agents 1\n");
    ai.wait_text("work:2.0", "RESUMED-eeee-5");
    // no snapshot, only the backup: nothing is restored, but the message log says where
    // it is
    ai.ok(&["kill-server"]);
    wait_for("the server to go", || !ai.cmd(&["list-sessions"]).0);
    std::fs::remove_file(ai.snapshot()).unwrap();
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    assert!(!ai.cmd(&["list-windows", "-t", "work"]).0);
    let messages = ai.ok(&["show-messages"]);
    assert!(messages.contains("ai-sessions: no snapshot, ai-restore restores the last one restored:"), "{messages}");
    // an error names the file that was read: here the backup (nothing restored, so this
    // server writes no snapshot meanwhile)
    let saved = std::fs::read(ai.restored()).unwrap();
    std::fs::write(ai.restored(), "not json").unwrap();
    let (ok, text) = ai.cmd(&["ai-restore"]);
    assert!(!ok && text.contains(&format!("{}: ", ai.restored().display())), "{text}");
    std::fs::write(ai.restored(), saved).unwrap();
    ai.ok(&["ai-restore"]);
    assert_eq!(ai.windows("work"), "2 agents 1\n");
}
