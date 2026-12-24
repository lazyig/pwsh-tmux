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
    assert!(messages.contains("ai-sessions: typed resume commands into 3 of 5 panes") && messages.contains("(2 refused)"), "{messages}");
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

/// An agent that has written nothing (a claude asking about its folder's trust writes no
/// record, a new codex no rollout) is known by the session its command line resumes.
/// (Command lines are not read on Windows.)
#[cfg(unix)]
#[test]
fn an_agent_without_a_record_is_known_by_its_command_line() {
    let ai = Ai::new("ext-ai-argv");
    let claude = fake_rc(&ai);
    let codex = ai.dir.join("bin/codex").to_string_lossy().into_owned();
    assert!(Command::new("cp").args(["-p", &claude, &codex]).status().unwrap().success());
    let id = "5e5510a1-0000-4000-8000-000000000002";
    ai.ok(&["new-session", "-d", "-s", "work", &claude, "--resume", id]);
    ai.ok(&["new-window", "-d", "-t", "work:4", &codex, "resume", "c0de-1"]);
    wait_long("the snapshot", || std::fs::read_to_string(ai.snapshot()).is_ok_and(|t| t.contains(id) && t.contains("c0de-1")));
    assert_eq!(ai.ok(&["display-message", "-p", "-t", "work:1", "#{pane_ai_agent} #{pane_ai_session_id}"]), format!("claude {id}\n"));
    assert_eq!(ai.ok(&["display-message", "-p", "-t", "work:4", "#{pane_ai_agent} #{pane_ai_session_id}"]), "codex c0de-1\n");
    let list = ai.ok(&["ai-list"]);
    assert!(list.contains(&format!("work:1.0 claude {id} ")) && list.contains("work:4.0 codex c0de-1 "), "{list}");
}

/// A resumed Claude Code stopped at its folder trust dialog waits for its user (and a
/// plain claude's dialog is never answered).
#[cfg(all(unix, feature = "ext-ai-agents"))]
#[test]
fn a_claude_at_the_trust_dialog_is_waiting() {
    let ai = Ai::new("ext-ai-dialog");
    let claude = fake_rc(&ai);
    let proj = ai.dir.join("proj");
    std::fs::write(ai.dir.join("dialog"), proj.to_string_lossy().as_bytes()).unwrap();
    ai.ok(&["new-session", "-d", "-s", "work", "-c", &proj.to_string_lossy(), &claude, "--resume", "abcd-1"]);
    ai.ok(&["new-window", "-d", "-t", "work:4"]);
    let state = || ai.ok(&["display-message", "-p", "-t", "work:1", "#{ai_state} #{ai_waiting}"]);
    wait_long("waiting", || state() == "waiting 1\n");
    wait_for("the bell", || ai.ok(&["display-message", "-p", "-t", "work:1", "#{window_bell_flag}"]) == "1\n");
    assert!(!calls(&ai).contains("enter"), "{}", calls(&ai));
    // answered: the state is what the screen shows no more
    ai.ok(&["send-keys", "-t", "work:1", "Down"]);
    ai.ok(&["send-keys", "-t", "work:1", "Enter"]);
    wait_for("the answer", || state().ends_with(" 0\n"));
}

/// Restores a claude-rc entry recorded in `proj` whose command asks to trust `folder`
/// (as `form`: "dialog" or "prompt"), with `set` in the configuration.
fn restore_asking(name: &str, form: &str, folder: Option<&str>, set: &str) -> Ai {
    let ai = Ai::new(name);
    let fake = fake_rc(&ai);
    let proj = ai.dir.join("proj");
    std::fs::write(ai.dir.join(form), folder.map_or_else(|| proj.to_string_lossy().into_owned(), str::to_string)).unwrap();
    write_snapshot(&ai, &[entry("work", 2, "rc", 0, 1, &proj, "claude-rc", Some("session_trust1"))]);
    let cfg = ai.config(&format!("{}{set}", rc_templates(&fake)));
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    ai
}

#[test]
fn a_claude_rc_trust_dialog_is_answered() {
    let ai = restore_asking("ext-ai-trust", "dialog", None, "");
    wait_long("the answer", || calls(&ai).contains("enter on "));
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(calls(&ai).ends_with("\ndown\nenter on 1\n") && calls(&ai).matches('\n').count() == 3, "{}", calls(&ai));
    let messages = ai.ok(&["show-messages"]);
    assert!(messages.contains("ai-sessions: answered the question to trust ") && messages.contains(" with Enter"), "{messages}");
}

#[test]
fn a_claude_rc_trust_line_is_answered() {
    let ai = restore_asking("ext-ai-trustline", "prompt", None, "");
    wait_long("the answer", || calls(&ai).contains("line y\n"));
    let messages = ai.ok(&["show-messages"]);
    assert!(messages.contains("ai-sessions: answered the question to trust ") && messages.contains(" with y Enter"), "{messages}");
}

#[test]
fn a_trust_question_is_left_when_off_or_for_another_folder() {
    let off = "set -g @ai-claude-rc-trust off\n";
    let elsewhere = if cfg!(windows) { "C:\\elsewhere" } else { "/elsewhere" };
    let asking = [
        restore_asking("ext-ai-trust-off", "dialog", None, off),
        restore_asking("ext-ai-trust-other", "dialog", Some(elsewhere), ""),
        restore_asking("ext-ai-trustline-off", "prompt", None, off),
        restore_asking("ext-ai-trustline-other", "prompt", Some(elsewhere), ""),
    ];
    for ai in &asking[..2] {
        ai.wait_text("work:2.0", "enter to confirm");
    }
    for ai in &asking[2..] {
        ai.wait_text("work:2.0", "? [y/N]");
    }
    std::thread::sleep(std::time::Duration::from_secs(2));
    for ai in &asking {
        // only the command line: no key
        assert_eq!(calls(ai).matches('\n').count(), 1, "{}", calls(ai));
    }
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

/// A fake Claude Code as a native program named `claude` (claude.exe), so that it runs
/// as `claude rc` on every system (a script would be its interpreter). It notes each of
/// its command lines in `<dir>/calls`. As a Remote Control server (`rc`,
/// `remote-control`): with FAKE_ID set it writes its bridge pointer and starts a
/// session process below itself, which writes its own session record; with a file
/// `<dir>/ask` it then asks a yes/no question and notes the key it reads.
const FAKE_RC: &str = r##"
use std::io::{Read, Write};

#[cfg(windows)]
extern "system" {
    fn GetStdHandle(n: u32) -> *mut core::ffi::c_void;
    fn SetConsoleMode(h: *mut core::ffi::c_void, mode: u32) -> i32;
}

fn raw() {
    // (arrow keys as escape sequences, one key at a time)
    #[cfg(windows)]
    unsafe {
        SetConsoleMode(GetStdHandle(-10i32 as u32), 0x200);
    }
    #[cfg(unix)]
    let _ = std::process::Command::new("stty").args(["-icanon", "-echo", "min", "1", "time", "0"]).status();
}

/// Claude Code's trust dialog for `folder`, the cursor on option `on`.
fn draw(folder: &str, on: usize) {
    let mark = |i| if i == on { "\u{276f}" } else { " " };
    print!(
        "\x1b[2J\x1b[H Trust this folder?\r\n\r\n {}\r\n\r\n This is your home folder, so Yes lasts for this session only.\r\n\r\n {} No, exit\r\n {} Yes, I trust this folder\r\n\r\n enter to confirm \u{b7} esc to cancel\r\n",
        folder,
        mark(0),
        mark(1)
    );
    std::io::stdout().flush().unwrap();
}

/// The dialog until a key confirms: Down moves to the other option.
fn trust_dialog(folder: &str, note: &dyn Fn(String)) {
    raw();
    let mut on = 0;
    draw(folder, on);
    let mut escape = Vec::new();
    let mut key = [0u8; 1];
    while std::io::stdin().read(&mut key).unwrap_or(0) == 1 {
        match key[0] {
            b'\r' | b'\n' => {
                note(format!("enter on {}", on));
                print!("\x1b[2J\x1b[HCHOSEN-{}\r\n", on);
                std::io::stdout().flush().unwrap();
                return;
            }
            0x1b => escape = vec![0x1b],
            b if !escape.is_empty() => {
                escape.push(b);
                if escape.len() == 3 {
                    if escape[2] == b'B' {
                        note("down".to_string());
                        on = 1 - on;
                        draw(folder, on);
                    }
                    escape.clear();
                }
            }
            b => note(format!("got {}", b as char)),
        }
    }
}

fn json(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().parent().unwrap().to_path_buf();
    let note = |line: String| {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("calls")).unwrap();
        // one write: agents started together append at once, and writeln! writes the
        // line and its newline apart
        f.write_all(format!("{line}\n").as_bytes()).unwrap();
    };
    let claude = dir.join("home").join(".claude");
    let cwd = json(&std::env::current_dir().unwrap().to_string_lossy());
    let pid = std::process::id();
    let id = std::env::var("FAKE_ID").ok();
    if args.first().map(String::as_str) == Some("--print") {
        std::fs::create_dir_all(claude.join("sessions")).unwrap();
        let record = format!(
            "{{\"pid\":{},\"sessionId\":\"11111111-2222-4333-8444-555555555555\",\"cwd\":\"{}\",\"kind\":\"interactive\",\"entrypoint\":\"sdk-cli\",\"bridgeSessionId\":\"{}\"}}",
            pid, cwd, id.unwrap_or_default()
        );
        std::fs::write(claude.join("sessions").join(format!("{}.json", pid)), record).unwrap();
    } else {
        note(args.join(" "));
        if let Some(id) = &id {
            let project = claude.join("projects").join("fake");
            std::fs::create_dir_all(&project).unwrap();
            let mut start = String::new();
            if let Ok(stat) = std::fs::read_to_string("/proc/self/stat") {
                if let Some(t) = stat.rsplit(')').next().and_then(|f| f.split_whitespace().nth(19)) {
                    start = format!("\"procStart\":\"{}\",", t);
                }
            }
            let pointer = format!("{{\"sessionId\":\"{}\",\"environmentId\":\"env_1\",\"source\":\"standalone\",\"pid\":{},{}\"dir\":\"{}\"}}", id, pid, start, cwd);
            std::fs::write(project.join("bridge-pointer.json"), pointer).unwrap();
            std::process::Command::new(&exe).args(["--print", "--sdk-url", "wss://example.invalid"]).spawn().unwrap();
        }
        if let Ok(folder) = std::fs::read_to_string(dir.join("prompt")) {
            print!("Trust {}? [y/N] ", folder);
            std::io::stdout().flush().unwrap();
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
            note(format!("line {}", line.trim()));
        }
        if let Ok(folder) = std::fs::read_to_string(dir.join("dialog")) {
            trust_dialog(&folder, &note);
        }
        if dir.join("ask").exists() {
            raw();
            print!("Continue? (y/n) ");
            std::io::stdout().flush().unwrap();
            let mut key = [0u8; 1];
            if std::io::stdin().read(&mut key).unwrap_or(0) == 1 {
                note(format!("got {}", key[0] as char));
            }
        }
    }
    std::thread::sleep(std::time::Duration::from_secs(120));
}
"##;

/// Builds [`FAKE_RC`] (once) and puts it in `ai`'s bin: its path, with forward slashes.
fn fake_rc(ai: &Ai) -> String {
    static BUILT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    let name = if cfg!(windows) { "claude.exe" } else { "claude" };
    let exe = BUILT.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("pwsh-tmux-ext-ai-fake-rc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("fake.rs"), FAKE_RC).unwrap();
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let out = Command::new(rustc).args(["--edition", "2021", "-o", name, "fake.rs"]).current_dir(&dir).output().expect("run rustc");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let exe = std::fs::read(dir.join(name)).unwrap();
        let _ = std::fs::remove_dir_all(dir);
        exe
    });
    let path = ai.dir.join("bin").join(name);
    // (written by another process, so that no test forking meanwhile holds it open for
    // writing when it is run)
    let tmp = ai.dir.join("claude.bin");
    std::fs::write(&tmp, exe).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Command::new("cp").arg("-p").arg(&tmp).arg(&path).status().unwrap().success());
    }
    #[cfg(windows)]
    std::fs::copy(&tmp, &path).unwrap();
    path.to_string_lossy().replace('\\', "/")
}

/// Templates that run the fake claude by its path (a login shell's PATH may put a real
/// claude first).
fn rc_templates(fake: &str) -> String {
    let run = if cfg!(windows) { format!("& '{fake}'") } else { format!("'{fake}'") };
    format!("set -g @ai-resume-claude-rc \"{run} remote-control --session-id #{{ai_session_id}}\"\nset -g @ai-continue-claude-rc \"{run} remote-control --continue\"\n{TEMPLATES}")
}

/// The fake claude's command lines and keys read so far.
fn calls(ai: &Ai) -> String {
    std::fs::read_to_string(ai.dir.join("calls")).unwrap_or_default()
}

#[test]
fn a_claude_rc_pane_is_recorded_and_comes_back() {
    let ai = Ai::new("ext-ai-rc");
    let fake = fake_rc(&ai);
    let proj = ai.dir.join("proj");
    let proj_s = proj.to_string_lossy().into_owned();
    let id = "session_0123456789abcdefghijklmn";
    let cfg = ai.config(&rc_templates(&fake));
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "work", "-n", "rc", "-c", &proj_s, "-e", &format!("FAKE_ID={id}"), &fake, "rc"]);
    wait_long("the snapshot", || std::fs::read_to_string(ai.snapshot()).is_ok_and(|t| t.contains(id)));
    // the server, not the session it runs below itself
    wait_for("the session's record", || std::fs::read_dir(ai.home().join(".claude/sessions")).is_ok_and(|d| d.count() == 1));
    ai.ok(&["ai-save"]);
    assert_eq!(ai.ok(&["display-message", "-p", "-t", "work:", "#{pane_ai_agent} #{pane_ai_session_id}"]), format!("claude-rc {id}\n"));
    assert!(ai.ok(&["ai-list"]).contains(&format!(" claude-rc {id} ")));
    let text = std::fs::read_to_string(ai.snapshot()).unwrap();
    assert!(text.contains("\"agent\": \"claude-rc\"") && !text.contains("\"agent\": \"claude\"") && !text.contains("11111111-"), "{text}");
    ai.ok(&["kill-server"]);
    wait_for("the server to go", || !ai.cmd(&["list-sessions"]).0);
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    wait_long("the resume command", || calls(&ai).contains(&format!("remote-control --session-id {id}\n")));
}

#[test]
fn a_claude_rc_without_an_id_is_continued() {
    let ai = Ai::new("ext-ai-rc-noid");
    let fake = fake_rc(&ai);
    let proj = ai.dir.join("proj");
    let cfg = ai.config(&rc_templates(&fake));
    // on Unix the command line says it is a server; where it cannot be read, the bridge
    // pointer does, which this one does not write
    #[cfg(unix)]
    {
        ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "live", "-c", &proj.to_string_lossy(), &fake, "remote-control", "--name", "x"]);
        wait_long("the snapshot", || std::fs::read_to_string(ai.snapshot()).is_ok_and(|t| t.contains("\"agent\": \"claude-rc\", \"session_id\": null")));
        ai.ok(&["kill-server"]);
        wait_for("the server to go", || !ai.cmd(&["list-sessions"]).0);
    }
    #[cfg(windows)]
    write_snapshot(&ai, &[entry("live", 0, "rc", 0, 1, &proj, "claude-rc", None)]);
    std::fs::remove_file(ai.dir.join("calls")).ok();
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    wait_long("the continue command", || calls(&ai).contains("remote-control --continue\n"));
}

/// `@ai-restore-claude-rc off` leaves claude-rc entries out, keeps them in the snapshot,
/// and restores them once it is on again.
#[test]
fn claude_rc_restore_off_keeps_the_entry() {
    let ai = Ai::new("ext-ai-rc-off");
    let proj = ai.dir.join("proj");
    let entries = [entry("work", 2, "rc", 0, 1, &proj, "claude-rc", Some("session_off1")), entry("work", 4, "c", 0, 1, &proj, "claude", Some("aaaa-1"))];
    write_snapshot(&ai, &entries);
    // the default commands, shown only
    let cfg = ai.config(&format!("{TEMPLATES}set -g @ai-restore off\n"));
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    let plan = ai.ok(&["ai-restore", "-n"]);
    assert!(plan.contains(": claude remote-control --session-id session_off1\n"), "{plan}");
    ai.ok(&["set", "-g", "@ai-restore-claude-rc", "off"]);
    let plan = ai.ok(&["ai-restore", "-n"]);
    assert!(!plan.contains("claude-rc") && plan.contains("RESUMED-aaaa-1"), "{plan}");
    ai.ok(&["kill-server"]);
    wait_for("the server to go", || !ai.cmd(&["list-sessions"]).0);

    // the automatic restore leaves it out, also when it is all there is
    for entries in [&entries[..], &entries[..1]] {
        write_snapshot(&ai, entries);
        let cfg = ai.config(&format!("{TEMPLATES}set -g @ai-restore-claude-rc off\n"));
        ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
        if entries.len() > 1 {
            assert_eq!(ai.windows("work"), "4 c 1\n");
        } else {
            assert!(!ai.cmd(&["list-windows", "-t", "work"]).0);
        }
        let messages = ai.ok(&["show-messages"]);
        assert!(messages.contains("not restored, @ai-restore-claude-rc is off: work:2.0 claude-rc session_off1"), "{messages}");
        assert!(std::fs::read_to_string(ai.snapshot()).unwrap().contains("session_off1"));
        ai.ok(&["kill-server"]);
        wait_for("the server to go", || !ai.cmd(&["list-sessions"]).0);
    }

    // on again (the snapshot the last server wrote still has it)
    let fake = fake_rc(&ai);
    let cfg = ai.config(&rc_templates(&fake));
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    wait_long("the resume command", || calls(&ai).contains("remote-control --session-id session_off1\n"));
}

#[test]
fn a_question_after_a_claude_rc_restore_is_answered() {
    let ai = Ai::new("ext-ai-rc-ask");
    let fake = fake_rc(&ai);
    let proj = ai.dir.join("proj");
    std::fs::write(ai.dir.join("ask"), "").unwrap();
    write_snapshot(&ai, &[entry("work", 2, "rc", 0, 1, &proj, "claude-rc", Some("session_ask1"))]);
    let cfg = ai.config(&rc_templates(&fake));
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    wait_long("the answer", || calls(&ai).contains("got y\n"));
    let messages = ai.ok(&["show-messages"]);
    assert!(messages.contains("ai-sessions: answered \"continue? (y/n)\" in %"), "{messages}");
}

#[test]
fn claude_rc_answer_off_leaves_the_question() {
    let ai = Ai::new("ext-ai-rc-noask");
    let fake = fake_rc(&ai);
    let proj = ai.dir.join("proj");
    std::fs::write(ai.dir.join("ask"), "").unwrap();
    write_snapshot(&ai, &[entry("work", 2, "rc", 0, 1, &proj, "claude-rc", Some("session_ask2"))]);
    let cfg = ai.config(&format!("{}set -g @ai-claude-rc-answer off\n", rc_templates(&fake)));
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    ai.wait_text("work:2.0", "Continue? (y/n)");
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(!calls(&ai).contains("got"), "{}", calls(&ai));
}

/// The options each agent was started with are saved (but not those that pick the
/// session) and given to it again, and are still there once it runs again. (Command
/// lines are not read on Windows.)
#[cfg(unix)]
#[test]
fn agents_come_back_with_the_options_they_were_started_with() {
    let ai = Ai::new("ext-ai-args");
    let claude = fake_rc(&ai);
    let codex = ai.dir.join("bin/codex").to_string_lossy().into_owned();
    assert!(Command::new("cp").args(["-p", &claude, &codex]).status().unwrap().success());
    let cfg = ai.config(&format!(
        "{}set -g @ai-resume-claude \"'{claude}' --resume #{{ai_session_id}} #{{ai_session_args}}\"\nset -g @ai-resume-codex \"'{codex}' resume #{{ai_session_id}} #{{ai_session_args}}\"\n\
         set -g @ai-resume-claude-rc \"'{claude}' remote-control --session-id #{{ai_session_id}} #{{ai_session_args}}\"\n",
        rc_templates(&claude)
    ));
    let id = "5e5510a1-0000-4000-8000-000000000003";
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "work", &claude, "--resume", id, "--permission-mode", "auto", "--model", "opus", "fix it"]);
    ai.ok(&["new-window", "-d", "-t", "work:4", &codex, "resume", "c0de-2", "-s", "read-only", "-m", "gpt-5", "-C", "/"]);
    ai.ok(&["new-window", "-d", "-t", "work:6", "-e", "FAKE_ID=session_args1", &claude, "rc", "--permission-mode", "plan", "--spawn", "worktree"]);
    let args = |window: &str| ai.ok(&["display-message", "-p", "-t", window, "#{pane_ai_agent} #{pane_ai_args}"]);
    let all = || {
        args("work:1") == "claude --permission-mode auto --model opus\n"
            && args("work:4") == "codex -s read-only -m gpt-5\n"
            && args("work:6") == "claude-rc --permission-mode plan --spawn worktree\n"
    };
    wait_long("the options", all);
    ai.ok(&["ai-save"]);
    let text = std::fs::read_to_string(ai.snapshot()).unwrap();
    assert!(text.contains(r#""args": ["--permission-mode", "auto", "--model", "opus"]"#) && text.contains(r#""args": ["-s", "read-only", "-m", "gpt-5"]"#), "{text}");
    assert!(ai.ok(&["ai-list"]).contains(" --permission-mode auto --model opus\n"));

    ai.ok(&["kill-server"]);
    wait_for("the server to go", || !ai.cmd(&["list-sessions"]).0);
    std::fs::remove_file(ai.dir.join("calls")).unwrap();
    ai.ok(&["-f", &cfg, "new-session", "-d", "-s", "other"]);
    for line in [
        format!("--resume {id} --permission-mode auto --model opus\n"),
        "resume c0de-2 -s read-only -m gpt-5\n".to_string(),
        // (a session named by its id takes no --spawn)
        "remote-control --session-id session_args1 --permission-mode plan\n".to_string(),
    ] {
        wait_long(&line, || calls(&ai).contains(&line));
    }
    // and running again, they are found with the same options
    wait_long("the options again", || args("work:1") == "claude --permission-mode auto --model opus\n" && args("work:4") == "codex -s read-only -m gpt-5\n");
}
