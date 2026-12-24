//! ext-ai-agents: the ai-* commands an agent in a pane uses for other panes (ai-run,
//! ai-wait, ai-read, ai-ls, ai-send, ai-kill), #{ai_state} and the bell when an agent
//! waits.
#![cfg(feature = "ext-ai-agents")]

mod common;
use common::*;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// A server with the extensions on and one window (200x50) whose pane is the user's;
/// `dir` is where ai-run starts its panes.
struct Ag {
    ctx: Ctx,
    dir: PathBuf,
    /// The pane the agent runs in (the session's first pane).
    me: String,
}

/// What a command printed and how it ended.
struct Out {
    ok: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Ag {
    fn new(name: &str) -> Ag {
        Ag::with(Ctx::with_ext(name), name)
    }

    fn with(ctx: Ctx, name: &str) -> Ag {
        let dir = std::env::temp_dir().join(format!("pwsh-tmux-ext-agents-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = if cfg!(unix) { std::fs::canonicalize(&dir).unwrap() } else { dir };
        ctx.ok(&["new-session", "-d", "-s", "w", "-x", "200", "-y", "50"]);
        let me = ctx.fmt("w", "#{pane_id}");
        Ag { ctx, dir, me }
    }

    /// Runs pwsh-tmux as a program in pane `pane` would (PWSH_TMUX and PWSH_TMUX_PANE
    /// set), or from outside the server's panes (None), in `dir`.
    fn run_as(&self, pane: Option<&str>, args: &[&str]) -> Out {
        let mut c = self.ctx.command();
        c.current_dir(&self.dir);
        if let Some(p) = pane {
            c.env("PWSH_TMUX", "test").env("PWSH_TMUX_PANE", p);
        }
        let out = c.args(args).output().expect("run pwsh-tmux");
        Out { ok: out.status.success(), code: out.status.code(), stdout: String::from_utf8_lossy(&out.stdout).into_owned(), stderr: String::from_utf8_lossy(&out.stderr).into_owned() }
    }

    /// As the agent in the first pane; must succeed. Its stdout.
    fn ok(&self, args: &[&str]) -> String {
        let o = self.run_as(Some(&self.me), args);
        assert!(o.ok, "{args:?} failed: {}{}", o.stdout, o.stderr);
        o.stdout
    }

    /// As the agent in the first pane; must fail. Its stdout and stderr.
    fn fails(&self, args: &[&str]) -> Out {
        let o = self.run_as(Some(&self.me), args);
        assert!(!o.ok, "{args:?} should fail but printed: {}{}", o.stdout, o.stderr);
        o
    }

    /// `ai-run` as the agent: the new pane's id.
    fn spawn(&self, args: &[&str]) -> String {
        let mut argv = vec!["ai-run"];
        argv.extend(args);
        let id = self.ok(&argv).trim().to_string();
        assert!(id.starts_with('%'), "{id}");
        id
    }

    fn fmt(&self, target: &str, f: &str) -> String {
        self.ctx.fmt(target, f)
    }

    fn exists(&self, pane: &str) -> bool {
        self.ctx.ok(&["list-panes", "-a", "-F", "#{pane_id}"]).lines().any(|l| l == pane)
    }

    fn wait_text(&self, pane: &str, text: &str) {
        wait_for(&format!("{text} in {pane}"), || self.ctx.ok(&["capture-pane", "-p", "-J", "-S", "-", "-t", pane]).contains(text));
    }

    /// Makes `name` in `dir` (a step of a [`stepper`] script).
    fn step(&self, name: &str) {
        std::fs::write(self.dir.join(name), "").unwrap();
    }
}

impl Drop for Ag {
    fn drop(&mut self) {
        let _ = self.ctx.cmd(&["kill-server"]);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A command that runs for a long time and prints nothing.
fn sleeper() -> &'static str {
    sh("sleep 600", "Start-Sleep 600")
}

/// A pane command printing `text` lines, then waiting for each file of `steps` in turn
/// before printing what comes with it (`None`: without a newline), then sleeping.
fn stepper(first: &[&str], steps: &[(&str, &[&str], Option<&str>)]) -> String {
    let lines = |ls: &[&str]| -> String {
        ls.iter().map(|l| if cfg!(windows) { format!("Write-Output '{l}'; ") } else { format!("echo '{l}'; ") }).collect()
    };
    let mut s = lines(first);
    for (file, ls, partial) in steps {
        s.push_str(&if cfg!(windows) { format!("while (!(Test-Path '{file}')) {{ Start-Sleep -Milliseconds 100 }}; ") } else { format!("while [ ! -e {file} ]; do sleep 0.1; done; ") });
        s.push_str(&lines(ls));
        if let Some(p) = partial {
            s.push_str(&if cfg!(windows) { format!("[Console]::Write('{p}'); ") } else { format!("printf '{p}'; ") });
        }
    }
    s.push_str(sh("sleep 600", "Start-Sleep 600"));
    s
}

/// Lines `prefix0` to `prefix<n-1>`, printed fast.
fn many_lines(prefix: &str, n: u32) -> String {
    if cfg!(windows) { format!("0..{} | ForEach-Object {{ '{prefix}' + $_ }}; ", n - 1) } else { format!("i=0; while [ $i -lt {n} ]; do echo {prefix}$i; i=$((i+1)); done; ") }
}

#[test]
fn ai_run_makes_a_pane_next_to_the_caller_and_marks_it() {
    let ag = Ag::new("agents-run");
    let width = ag.fmt(&ag.me, "#{pane_width}");
    let p1 = ag.spawn(&["-n", "build", sleeper()]);
    // in the caller's window, not selected, owned by the caller, titled
    assert_eq!(ag.fmt(&p1, "#{window_id}"), ag.fmt(&ag.me, "#{window_id}"));
    assert_eq!(ag.fmt(&p1, "#{pane_active} #{@ai_owner}"), format!("0 {}", ag.me));
    assert_eq!(ag.fmt(&p1, "#{pane_title}"), "\u{1f916} build");
    // the wide caller pane was split side by side
    let half = ag.fmt(&ag.me, "#{pane_width}");
    assert!(half.parse::<u32>().unwrap() < width.parse::<u32>().unwrap(), "{width} -> {half}");
    assert_eq!(ag.fmt(&ag.me, "#{pane_top}"), ag.fmt(&p1, "#{pane_top}"));
    // the next one splits the agent's newest pane, not the caller again; the title is
    // the command without -n
    let p2 = ag.spawn(&[sleeper()]);
    assert_eq!(ag.fmt(&ag.me, "#{pane_width}"), half);
    assert_eq!(ag.fmt(&p2, "#{pane_left}"), ag.fmt(&p1, "#{pane_left}"));
    assert_eq!(ag.fmt(&p2, "#{pane_title}"), format!("\u{1f916} {}", sleeper()));
    // -W: a window of its own, named like the pane
    let p3 = ag.spawn(&["-W", "-n", "server", sleeper()]);
    assert_ne!(ag.fmt(&p3, "#{window_id}"), ag.fmt(&ag.me, "#{window_id}"));
    assert_eq!(ag.fmt(&p3, "#{window_name} #{@ai_owner}"), format!("\u{1f916} server {}", ag.me));
    assert_eq!(ag.ctx.ok(&["list-windows", "-t", "w"]).lines().count(), 2);
    // the program in the pane cannot retitle it
    assert_eq!(ag.fmt(&p1, "#{allow-set-title}"), "0");
    // the pane starts where ai-run was run (-c to change it)
    #[cfg(unix)]
    wait_for("the directory", || ag.fmt(&p1, "#{pane_current_path}") == ag.dir.to_string_lossy());
    // from outside a pane: it still runs (in the current window), owned by callers
    // outside a pane, who may control it; a caller in a pane may not
    let o = ag.run_as(None, &["ai-run", sleeper()]);
    assert!(o.ok, "{}", o.stderr);
    let outside = o.stdout.trim().to_string();
    assert_eq!(ag.fmt(&outside, "[#{@ai_owner}]"), "[outside]");
    assert!(ag.fails(&["ai-kill", "-t", &outside]).stderr.contains("is not one this agent made"));
    let o = ag.run_as(None, &["ai-kill", "-t", &outside]);
    assert!(o.ok, "{}", o.stderr);
    // -T without -w
    assert!(ag.fails(&["ai-run", "-T", "1", sleeper()]).stderr.contains("-T needs -w"));
    // no room for another pane: a window of its own
    ag.ctx.ok(&["new-session", "-d", "-s", "tiny", "-x", "10", "-y", "2"]);
    let tiny = ag.fmt("tiny", "#{pane_id}");
    let o = ag.run_as(Some(&tiny), &["ai-run", sleeper()]);
    assert!(o.ok, "{}", o.stderr);
    assert_eq!(ag.ctx.ok(&["list-windows", "-t", "tiny"]).lines().count(), 2);
    assert_eq!(ag.fmt(o.stdout.trim(), "#{session_name} #{@ai_owner}"), format!("tiny {tiny}"));
}

#[test]
fn ai_run_w_prints_the_output_and_the_exit_status() {
    let ag = Ag::new("agents-run-w");
    let cmd = sh("echo first; echo second; exit 3", "Write-Output first; Write-Output second; exit 3");
    let o = ag.run_as(Some(&ag.me), &["ai-run", "-w", cmd]);
    assert_eq!(o.code, Some(3), "{}{}", o.stdout, o.stderr);
    let lines: Vec<&str> = o.stdout.lines().collect();
    assert!(lines[0].starts_with('%') && lines.contains(&"first") && lines.contains(&"second"), "{}", o.stdout);
    assert_eq!(lines.last(), Some(&"[exit 3]"), "{}", o.stdout);
    assert!(lines.iter().position(|l| *l == "first") < lines.iter().position(|l| *l == "second"));
    // the pane goes once it is done
    let pane = lines[0];
    wait_for("the pane to close", || !ag.exists(pane));
    // -k keeps it (dead); 0 is success; the rest of the command list goes on after it
    let o = ag.run_as(Some(&ag.me), &["ai-run", "-w", "-k", sh("echo kept", "Write-Output kept"), ";", "display-message", "-p", "after"]);
    assert!(o.ok, "{}", o.stderr);
    assert!(o.stdout.ends_with("kept\n[exit 0]\nafter\n"), "{}", o.stdout);
    let pane = o.stdout.lines().next().unwrap();
    assert_eq!(ag.fmt(pane, "#{pane_dead} #{pane_dead_status}"), "1 0");
    // from outside a pane too
    let o = ag.run_as(None, &["ai-run", "-w", sh("exit 0", "exit 0")]);
    assert!(o.ok && o.stdout.ends_with("[exit 0]\n"), "{}{}", o.stdout, o.stderr);
}

#[cfg(unix)]
#[test]
fn ai_run_w_reports_a_signal() {
    let ag = Ag::new("agents-run-sig");
    let o = ag.run_as(Some(&ag.me), &["ai-run", "-w", "echo before; kill -9 $$"]);
    assert_eq!(o.code, Some(137), "{}{}", o.stdout, o.stderr);
    assert!(o.stdout.ends_with("before\n[exit signal 9]\n"), "{}", o.stdout);
}

#[test]
fn ai_run_w_times_out_and_leaves_the_pane() {
    let ag = Ag::new("agents-run-timeout");
    let start = Instant::now();
    let o = ag.fails(&["ai-run", "-w", "-T", "1", sleeper()]);
    assert!(start.elapsed() < Duration::from_secs(10));
    assert!(o.stderr.contains("timeout"), "{}", o.stderr);
    let pane = o.stdout.trim();
    assert!(pane.starts_with('%'), "{}", o.stdout);
    assert_eq!(ag.fmt(pane, "#{pane_dead}"), "0");
    // -T 0: at once
    let o = ag.fails(&["ai-run", "-w", "-T", "0", sleeper()]);
    assert!(o.stderr.contains("timeout") && o.stdout.starts_with('%'), "{}{}", o.stdout, o.stderr);
}

#[test]
fn ai_wait_says_why_it_returned() {
    let ag = Ag::new("agents-wait");
    let long = "y".repeat(150);
    let mut cmd = String::from(sh("echo old-line; ", "Write-Output old-line; "));
    cmd.push_str(&many_lines("blank", 70));
    cmd.push_str(&stepper(&["ready-now", &long], &[]));
    let p = ag.spawn(&[&cmd]);
    // a line that matches, also one that wraps (150 columns in a pane of 100)
    assert_eq!(ag.ok(&["ai-wait", "-t", &p, "-p", "^ready-now$", "-T", "15"]), "match: ready-now\n");
    assert_eq!(ag.ok(&["ai-wait", "-t", &p, "-p", "^y{150}$", "-T", "15"]), format!("match: {long}\n"));
    // a line that went into the history before the wait began is not looked at
    let start = Instant::now();
    let o = ag.fails(&["ai-wait", "-t", &p, "-p", "old-line", "-T", "1"]);
    assert!(o.stderr.contains("timeout"), "{}", o.stderr);
    assert!(start.elapsed() >= Duration::from_millis(900));
    // no output for a second
    assert_eq!(ag.ok(&["ai-wait", "-t", &p, "-i", "1", "-T", "15"]), "idle\n");
    // a bad expression
    assert!(ag.fails(&["ai-wait", "-t", &p, "-p", "("]).stderr.contains("bad regex"));
    // -T 0 with nothing to report
    assert!(ag.fails(&["ai-wait", "-t", &p, "-p", "nothing-like-this", "-T", "0"]).stderr.contains("timeout"));
}

#[test]
fn ai_wait_sees_output_that_comes_while_it_waits() {
    let ag = Ag::new("agents-wait-later");
    let p = ag.spawn(&[&stepper(&["started"], &[("go", &["arrived"], None)])]);
    ag.wait_text(&p, "started");
    let mut c = ag.ctx.command();
    c.env("PWSH_TMUX", "test").env("PWSH_TMUX_PANE", &ag.me).args(["ai-wait", "-t", &p, "-p", "^arrived", "-T", "20"]);
    let child = c.stdout(std::process::Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    ag.step("go");
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "match: arrived\n");
}

#[test]
fn ai_wait_reports_the_exit() {
    let ag = Ag::new("agents-wait-exit");
    let p = ag.spawn(&[sh("sleep 1; exit 7", "Start-Sleep 1; exit 7")]);
    assert_eq!(ag.ok(&["ai-wait", "-t", &p, "-T", "15"]), "exited 7\n");
    // a pane that is dead already
    let o = ag.run_as(Some(&ag.me), &["ai-run", "-w", "-k", sh("exit 4", "exit 4")]);
    let dead = o.stdout.lines().next().unwrap().to_string();
    assert_eq!(ag.ok(&["ai-wait", "-t", &dead, "-p", "x", "-i", "5"]), "exited 4\n");
    // a pane closed while it waits: as new-pane -W, 128 + SIGHUP
    let p = ag.spawn(&[sleeper()]);
    let mut c = ag.ctx.command();
    c.env("PWSH_TMUX", "test").env("PWSH_TMUX_PANE", &ag.me).args(["ai-wait", "-t", &p, "-T", "20"]);
    let child = c.stdout(std::process::Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    ag.ctx.ok(&["kill-pane", "-t", &p]);
    let out = child.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "exited signal 1\n");
}

/// -T and -i end a wait when they are up: the server loop has no once-a-second tick, so
/// it wakes for them (several in a row, so none can ride on an unrelated wake-up such as
/// ext-ai-sessions' look every five seconds).
#[test]
fn waits_end_when_their_time_is_up() {
    let ag = Ag::new("agents-wait-time");
    let p = ag.spawn(&[sleeper()]);
    let timed = |args: &[&str], ok: bool| {
        let start = Instant::now();
        let o = ag.run_as(Some(&ag.me), args);
        let took = start.elapsed();
        assert_eq!(o.ok, ok, "{args:?}: {}{}", o.stdout, o.stderr);
        assert!(took >= Duration::from_millis(900) && took < Duration::from_millis(2500), "{args:?} took {took:?}");
        o
    };
    for _ in 0..3 {
        assert!(timed(&["ai-wait", "-t", &p, "-p", "never-printed", "-T", "1"], false).stderr.contains("timeout"));
    }
    for _ in 0..2 {
        assert_eq!(timed(&["ai-wait", "-t", &p, "-i", "1", "-T", "30"], true).stdout, "idle\n");
    }
    let o = timed(&["ai-run", "-w", "-T", "1", sleeper()], false);
    assert!(o.stderr.contains("timeout") && o.stdout.starts_with('%'), "{}{}", o.stdout, o.stderr);
}

#[test]
fn ai_read_s_prints_only_what_is_new() {
    let ag = Ag::new("agents-read");
    let long = "a".repeat(60);
    let p = ag.spawn(&[&stepper(&[&long, "b"], &[("s1", &["c"], Some("part")), ("s2", &[" more"], None), ("s3", &["d"], None)])]);
    ag.wait_text(&p, "b");
    assert_eq!(ag.ok(&["ai-read", "-t", &p, "-s"]), format!("{long}\nb\n"));
    // narrower: the lines are rewrapped, their numbers stay (ConPTY repaints its whole
    // screen after a resize, so not on Windows)
    if cfg!(unix) {
        ag.ctx.ok(&["resize-pane", "-t", &p, "-x", "25"]);
        assert_eq!(ag.fmt(&p, "#{pane_width}"), "25");
    }
    ag.step("s1");
    ag.wait_text(&p, "part");
    assert_eq!(ag.ok(&["ai-read", "-t", &p, "-s"]), "c\npart\n");
    // the line the cursor is on is not printed again while it stays as it was...
    assert_eq!(ag.ok(&["ai-read", "-t", &p, "-s"]), "");
    // ...and whole once it has grown
    ag.step("s2");
    ag.wait_text(&p, "part more");
    assert_eq!(ag.ok(&["ai-read", "-t", &p, "-s"]), "part more\n");
    // nothing new: nothing (the cursor is on an empty line)
    assert_eq!(ag.ok(&["ai-read", "-t", &p, "-s"]), "");
    ag.step("s3");
    ag.wait_text(&p, "d");
    assert_eq!(ag.ok(&["ai-read", "-t", &p, "-s"]), "d\n");
    // another reader has its own position
    assert_eq!(ag.run_as(None, &["ai-read", "-t", &p, "-s"]).stdout, format!("{long}\nb\nc\npart more\nd\n"));
    assert_eq!(ag.run_as(None, &["ai-read", "-t", &p, "-s"]).stdout, "");
    // all of it, or the last lines
    assert_eq!(ag.ok(&["ai-read", "-t", &p]), format!("{long}\nb\nc\npart more\nd\n"));
    assert_eq!(ag.ok(&["ai-read", "-t", &p, "-S", "2"]), "part more\nd\n");
    assert!(ag.fails(&["ai-read", "-t", &p, "-S", "0"]).stderr.contains("-S"));
}

#[test]
fn ai_read_s_says_when_lines_were_dropped() {
    let ag = Ag::new("agents-read-drop");
    ag.ctx.ok(&["set", "-g", "history-limit", "10"]);
    let mut cmd = many_lines("n", 5);
    cmd.push_str(&if cfg!(windows) { "while (!(Test-Path 's1')) { Start-Sleep -Milliseconds 100 }; ".to_string() } else { "while [ ! -e s1 ]; do sleep 0.1; done; ".to_string() });
    cmd.push_str(&many_lines("m", 120));
    cmd.push_str(sleeper());
    let p = ag.spawn(&[&cmd]);
    ag.wait_text(&p, "n4");
    assert_eq!(ag.ok(&["ai-read", "-t", &p, "-s"]), "n0\nn1\nn2\nn3\nn4\n");
    ag.step("s1");
    ag.wait_text(&p, "m119");
    let out = ag.ok(&["ai-read", "-t", &p, "-s"]);
    let first = out.lines().next().unwrap();
    assert!(first.starts_with("[... ") && first.ends_with(" lines dropped]"), "{out}");
    let dropped: usize = first[5..first.len() - 15].parse().unwrap();
    // the rest follows on with nothing missing (ConPTY may leave out lines that scroll
    // past between two of its frames, so not counted on Windows)
    let rest: Vec<&str> = out.lines().skip(1).collect();
    assert_eq!(rest.last(), Some(&"m119"), "{out}");
    if cfg!(unix) {
        let n = rest.len();
        assert_eq!(dropped + n, 120, "{out}");
        assert_eq!(rest[0], format!("m{}", 120 - n));
    }
}

#[test]
fn ai_ls_lists_every_pane() {
    let ag = Ag::new("agents-ls");
    let o = ag.run_as(Some(&ag.me), &["ai-run", "-w", "-k", sh("exit 3", "exit 3")]);
    let dead = o.stdout.lines().next().unwrap().to_string();
    let alive = ag.spawn(&[sleeper()]);
    ag.ctx.ok(&["set", "-p", "-t", &ag.me, "@ai_allow", "on"]);
    let text = ag.ok(&["ai-ls"]);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "PANE\tTARGET\tSTATUS\tOWNER\tAGENT\tSTATE\tCOMMAND\tCWD");
    assert_eq!(lines.len(), 4, "{text}");
    let line = |p: &str| lines.iter().find(|l| l.starts_with(&format!("{p}\t"))).copied().unwrap_or_else(|| panic!("{p} in {text}"));
    assert!(line(&dead).starts_with(&format!("{dead}\tw:1.1\tdead:3\t{}\t-\tdone\t", ag.me)), "{text}");
    assert!(line(&alive).contains(&format!("\talive\t{}\t-\tidle\t", ag.me)), "{text}");
    assert!(line(&ag.me).starts_with(&format!("{}\tw:1.0\talive\t-+allow\t-\tidle\t", ag.me)), "{text}");

    let json = ag.ok(&["ai-ls", "-j"]);
    assert!(json.starts_with("[\n{") && json.ends_with("}\n]\n"), "{json}");
    let objects: Vec<&str> = json.lines().filter(|l| l.starts_with('{')).collect();
    assert_eq!(objects.len(), 3, "{json}");
    let keys = ["pane", "target", "session", "window", "index", "command", "cwd", "title", "alive", "exit_status", "exit_signal", "owner", "allow", "agent", "state"];
    for o in &objects {
        let mut at = 0;
        for k in keys {
            let i = o[at..].find(&format!("\"{k}\":")).unwrap_or_else(|| panic!("{k} after {at} in {o}"));
            at += i + 1;
        }
    }
    let object = |p: &str| *objects.iter().find(|o| o.starts_with(&format!("{{\"pane\":\"{p}\""))).unwrap();
    assert!(object(&dead).contains(&format!("\"alive\":false,\"exit_status\":3,\"exit_signal\":null,\"owner\":\"{}\",\"allow\":false,\"agent\":\"\",\"state\":\"done\"", ag.me)), "{json}");
    assert!(object(&alive).contains(&format!("\"alive\":true,\"exit_status\":null,\"exit_signal\":null,\"owner\":\"{}\"", ag.me)), "{json}");
    assert!(object(&ag.me).contains("\"session\":\"w\",\"window\":1,\"index\":0,") && object(&ag.me).contains("\"owner\":\"\",\"allow\":true,"), "{json}");
}

#[test]
fn ai_send_and_ai_kill_only_touch_the_callers_panes() {
    let ag = Ag::new("agents-guard");
    let mine = ag.spawn(&[CAT]);
    ag.ok(&["ai-send", "-t", &mine, "-l", "typed-here"]);
    ag.ok(&["ai-send", "-t", &mine, "Enter"]);
    ag.wait_text(&mine, "typed-here");
    // the user's pane, another agent's, or from no pane at all: refused
    let o = ag.fails(&["ai-send", "-t", &ag.me, "echo no", "Enter"]);
    assert!(o.stderr.contains("is not one this agent made") && o.stderr.contains("@ai_allow"), "{}", o.stderr);
    assert!(ag.fails(&["ai-kill", "-t", &ag.me]).stderr.contains("is not one this agent made"));
    let other = ag.run_as(Some(&mine), &["ai-kill", "-t", &mine]);
    assert!(!other.ok && other.stderr.contains("is not one this agent made"), "{}", other.stderr);
    let outside = ag.run_as(None, &["ai-send", "-t", &mine, "x"]);
    assert!(!outside.ok, "{}", outside.stdout);
    assert!(ag.exists(&mine) && ag.exists(&ag.me));
    // the user hands a pane over
    ag.ctx.ok(&["set", "-p", "-t", &ag.me, "@ai_allow", "on"]);
    let o = ag.run_as(Some(&mine), &["ai-send", "-t", &ag.me, "-l", "echo handed-over"]);
    assert!(o.ok, "{}", o.stderr);
    ag.run_as(Some(&mine), &["ai-send", "-t", &ag.me, "Enter"]);
    ag.wait_text(&ag.me, "handed-over");
    // closing its own pane
    ag.ok(&["ai-kill", "-t", &mine]);
    assert!(!ag.exists(&mine));
}

#[test]
fn ai_state_is_derived_or_set() {
    let ag = Ag::new("agents-state");
    assert_eq!(ag.fmt(&ag.me, "#{ai_state} [#{ai_agent}]"), "idle []");
    // a dead pane is done
    let o = ag.run_as(Some(&ag.me), &["ai-run", "-w", "-k", sh("exit 0", "exit 0")]);
    let dead = o.stdout.lines().next().unwrap().to_string();
    assert_eq!(ag.fmt(&dead, "#{ai_state}"), "done");
    // what the agent's hooks say wins; empty is unset
    ag.ctx.ok(&["set", "-p", "-t", &ag.me, "@ai_state", "working"]);
    assert_eq!(ag.fmt(&ag.me, "#{ai_state}"), "working");
    ag.ctx.ok(&["set", "-p", "-t", &ag.me, "@ai_state", ""]);
    assert_eq!(ag.fmt(&ag.me, "#{ai_state}"), "idle");
    // a hook run in the pane names it by itself (the client's PWSH_TMUX_PANE)
    let o = ag.run_as(Some(&ag.me), &["set", "-p", "@ai_state", "waiting"]);
    assert!(o.ok, "{}", o.stderr);
    assert_eq!(ag.fmt(&ag.me, "#{ai_state}"), "waiting");
}

/// `<dir>/claude`: a fake Claude Code that writes its session record as Claude Code does
/// and then runs `body`.
#[cfg(target_os = "linux")]
fn fake_claude(ag: &Ag, body: &str) {
    script(ag, "claude", &format!("{}{body}", record("busy")));
}

/// `<dir>/<name>`: a fake agent (a script, found by its name) running `body`.
#[cfg(target_os = "linux")]
fn script(ag: &Ag, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = ag.dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Shell that writes the session record of the shell running it, with `status`.
#[cfg(target_os = "linux")]
fn record(status: &str) -> String {
    format!("mkdir -p \"$HOME/.claude/sessions\"; printf '{{\"pid\":%d,\"sessionId\":\"abcd-1234\",\"cwd\":\"%s\",\"kind\":\"interactive\",\"status\":\"{status}\"}}' $$ \"$PWD\" > \"$HOME/.claude/sessions/$$.json\"\n")
}

/// Shell that writes the record with each status in turn, each but the first once the
/// file named after its place is there; nothing is printed.
#[cfg(target_os = "linux")]
fn records(statuses: &[&str]) -> String {
    let mut s = String::new();
    for (i, status) in statuses.iter().enumerate() {
        if i > 0 {
            s.push_str(&format!("while [ ! -e s{i} ]; do sleep 0.1; done\n"));
        }
        s.push_str(&record(status));
    }
    s.push_str("exec sleep 600\n");
    s
}

/// Waits for `#{ai_agent} #{ai_state}` of `pane` to be `want` (the panes are looked at
/// every few seconds).
#[cfg(target_os = "linux")]
fn becomes(ag: &Ag, pane: &str, want: &str) {
    let start = Instant::now();
    while ag.fmt(pane, "#{ai_agent} #{ai_state}") != want {
        assert!(start.elapsed() < Duration::from_secs(40), "want {want}: {}", ag.fmt(pane, "#{ai_agent} #{ai_state}"));
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// An agent in window 2, run with `args` in `ag.dir`: its pane.
#[cfg(target_os = "linux")]
fn window(ag: &Ag, args: &str) -> String {
    ag.ctx.ok(&["new-window", "-d", "-t", "w:2", "-c", &ag.dir.to_string_lossy(), args]);
    ag.fmt("w:2", "#{pane_id}")
}

/// Claude Code's session record says whether it works, with no hook and no output; the
/// status line, which counts the agents that work, follows.
#[cfg(target_os = "linux")]
#[test]
fn claude_session_record_says_whether_it_works() {
    let ag = Ag::new("agents-record");
    script(&ag, "claude", &records(&["busy", "idle", "waiting", "shell", "busy"]));
    ag.ctx.ok(&["set", "-g", "status-right", "[#{ai_working}/#{ai_idle}]"]);
    ag.ctx.ok(&["set", "-g", "status-interval", "0"]);
    let t = Term::attach(&ag.ctx, &["attach", "-t", "w"], 120, 30);
    let status = |s: &str| wait_for(s, || t.contents().contains(s));
    let p = window(&ag, "./claude");
    becomes(&ag, &p, "claude working");
    status("[1/0]");
    assert!(ag.ok(&["ai-ls"]).lines().any(|l| l.starts_with(&format!("{p}\t")) && l.contains("\tclaude\tworking\t")));
    // also over a hook's idle, which may be late
    ag.ctx.ok(&["set", "-p", "-t", &p, "@ai_state", "idle"]);
    assert_eq!(ag.fmt(&p, "#{ai_state}"), "working");
    ag.ctx.ok(&["set", "-pu", "-t", &p, "@ai_state"]);
    ag.step("s1");
    becomes(&ag, &p, "claude idle");
    status("[0/1]");
    // without a working sign a hook's word stands
    ag.ctx.ok(&["set", "-p", "-t", &p, "@ai_state", "working"]);
    assert_eq!(ag.fmt(&p, "#{ai_state}"), "working");
    ag.ctx.ok(&["set", "-pu", "-t", &p, "@ai_state"]);
    ag.step("s2");
    becomes(&ag, &p, "claude waiting");
    wait_for("the bell", || ag.fmt("w:2", "#{window_bell_flag}") == "1");
    ag.step("s3");
    becomes(&ag, &p, "claude idle");
    ag.step("s4");
    becomes(&ag, &p, "claude working");
    status("[1/0]");
}

/// The window tab and the ai module follow the session record, with no hook and no
/// output, and drop their marks when the agent has gone from the pane.
#[cfg(all(target_os = "linux", feature = "ext-catppuccin"))]
#[test]
fn the_status_line_marks_where_an_agent_works_and_waits() {
    let ag = Ag::new("agents-record-mark");
    // (the pane stays after its Claude Code has ended)
    script(&ag, "claude", &records(&["busy", "waiting"]).replace("exec sleep 600\n", "while [ ! -e s2 ]; do sleep 0.1; done\n"));
    ag.ctx.ok(&["set", "-g", "status-interval", "0"]);
    let t = Term::attach(&ag.ctx, &["attach", "-t", "w"], 120, 30);
    let row = || t.row(29);
    let p = window(&ag, "./claude; exec sleep 600");
    ag.ctx.ok(&["rename-window", "-t", "w:2", "two"]);
    wait_for("the working mark", || row().contains("\u{f051f} two"));
    assert_eq!(ag.fmt("w:2", "#{window_ai_state} [#{ai_waiting_where}]"), "working []");
    assert!(!row().contains("w:2"), "{}", row());
    ag.step("s1");
    wait_for("the waiting mark", || row().contains("\u{f02d7} two") && row().contains(" w:2"));
    assert_eq!(ag.fmt("w:2", "#{window_ai_state} #{ai_waiting_where}"), "waiting w:2");
    ag.step("s2");
    wait_for("no mark", || !row().contains('\u{f02d7}') && !row().contains(" w:2"));
    assert_eq!(ag.fmt(&p, "[#{window_ai_state}#{ai_waiting_where}]"), "[]");
}

/// Claude Code Remote Control has no record of its own: those of the sessions it runs
/// below itself say what it does.
#[cfg(target_os = "linux")]
#[test]
fn claude_rc_works_when_a_session_below_it_does() {
    let ag = Ag::new("agents-record-rc");
    script(&ag, "one", &records(&["busy", "idle"]));
    script(&ag, "two", &format!("{}while [ ! -e t1 ]; do sleep 0.1; done\n{}exec sleep 600\n", record("idle"), record("busy")));
    script(&ag, "claude", "echo 'Remote Control ready'\n./one &\n./two &\nwait\n");
    let p = window(&ag, "./claude remote-control");
    becomes(&ag, &p, "claude-rc working");
    assert_eq!(ag.fmt("w", "#{ai_working}"), "1");
    ag.step("s1");
    becomes(&ag, &p, "claude-rc idle");
    assert_eq!(ag.fmt("w", "#{ai_working} #{ai_idle}"), "0 1");
    ag.step("t1");
    becomes(&ag, &p, "claude-rc working");
}

/// Without a session record the screen's working line says it: codex's status line,
/// Claude Code's footer and Antigravity's.
#[cfg(target_os = "linux")]
#[test]
fn a_working_line_on_the_screen_says_an_agent_works() {
    let ag = Ag::new("agents-screen");
    for (name, args, want, shows) in [
        ("codex", "./codex", "codex", "\\342\\200\\242 Working (5s \\342\\200\\242 esc to interrupt)\\n\\n\\342\\200\\272 \\n"),
        ("claude", "./claude --resume abcd-9999", "claude", "\\342\\235\\257 \\n  \\342\\217\\265\\342\\217\\265 accept edits on \\302\\267 esc to interrupt\\n"),
        ("agy", "./agy", "agy", "\\342\\243\\257 Generating...\\n > \\n esc to cancel\\n"),
    ] {
        script(&ag, name, &format!("printf '\\033[2J\\033[H{shows}'\nwhile [ ! -e {name}-done ]; do sleep 0.1; done\nprintf '\\033[2J\\033[H done\\n > \\n  ? for shortcuts\\n'\nexec sleep 600\n"));
        let p = window(&ag, args);
        becomes(&ag, &p, &format!("{want} working"));
        // for as long as the line is there, also when nothing more is printed
        std::thread::sleep(Duration::from_millis(3500));
        assert_eq!(ag.fmt(&p, "#{ai_state}"), "working", "{name}");
        ag.step(&format!("{name}-done"));
        becomes(&ag, &p, &format!("{want} idle"));
        ag.ctx.ok(&["kill-pane", "-t", &p]);
    }
}

/// A fake Claude Code at a permission prompt: its screen says it waits, with no hook and
/// over a hook's `working` or `idle`; once the prompt is answered (its output and input
/// box in its place) it does not.
#[cfg(target_os = "linux")]
#[test]
fn an_agent_at_a_permission_prompt_waits_for_its_user() {
    let ag = Ag::new("agents-prompt");
    let prompt = "printf '\\033[2J\\033[H Bash command\\n\\n   rm -rf build\\n\\n Do you want to proceed?\\n \\342\\235\\257 1. Yes\\n   2. No, and tell Claude what to do differently (esc)\\n\\n Esc to cancel\\n'";
    let answered = "printf '\\033[2J\\033[H done, removed\\n\\342\\235\\257 \\n  ? for shortcuts\\n'";
    let mut script = String::new();
    for (step, shows) in [("ask", prompt), ("answer", answered), ("again", prompt)] {
        script.push_str(&format!("while [ ! -e {step} ]; do sleep 0.1; done\n{shows}\n"));
    }
    script.push_str("exec sleep 600\n");
    fake_claude(&ag, &script);
    ag.ctx.ok(&["set", "-g", "@bells", "0"]);
    ag.ctx.ok(&["set-hook", "-g", "alert-bell", "set -gF @bells '#{e|+:#{@bells},1}'"]);
    ag.ctx.ok(&["new-window", "-d", "-t", "w:2", "-c", &ag.dir.to_string_lossy(), "./claude"]);
    let p = ag.fmt("w:2", "#{pane_id}");
    let state = || ag.fmt(&p, "#{ai_state}");
    let bells = || ag.ctx.ok(&["show", "-gv", "@bells"]).trim().to_string();
    let start = Instant::now();
    while ag.fmt(&p, "#{ai_agent}") != "claude" {
        assert!(start.elapsed() < Duration::from_secs(40), "not found");
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_ne!(state(), "waiting");
    // within a second, with slack for a loaded machine
    let soon = |want: &str, is: bool| {
        let start = Instant::now();
        while (state() == want) != is {
            assert!(start.elapsed() < Duration::from_secs(3), "{want} {is}: {}", state());
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    ag.step("ask");
    soon("waiting", true);
    wait_for("the bell", || bells() == "1");
    assert_eq!(ag.fmt("w:2", "#{window_bell_flag}"), "1");
    assert_eq!(ag.fmt("w", "#{ai_waiting}"), "1");
    assert_eq!(ag.ok(&["ai-next", "-p"]).trim(), p);
    assert!(ag.ok(&["ai-ls"]).lines().any(|l| l.starts_with(&format!("{p}\t")) && l.contains("\tclaude\twaiting\t")));
    // over what a hook said before the prompt; what else @ai_state says stays
    for (set, shown) in [("working", "waiting"), ("idle", "waiting"), ("waiting", "waiting"), ("done", "done"), ("other", "other")] {
        ag.ctx.ok(&["set", "-p", "-t", &p, "@ai_state", set]);
        assert_eq!(state(), shown, "@ai_state {set}");
    }
    ag.ctx.ok(&["set", "-p", "-t", &p, "@ai_state", "working"]);
    std::thread::sleep(Duration::from_millis(1500));
    // once a transition: `done` and `other` left the state, `working` returned to it
    assert_eq!(bells(), "2");
    ag.step("answer");
    soon("waiting", false);
    assert_eq!(state(), "working");
    assert_eq!(ag.fmt("w", "#{ai_waiting}"), "0");
    ag.ctx.ok(&["set", "-pu", "-t", &p, "@ai_state"]);
    ag.step("again");
    soon("waiting", true);
    wait_for("the bell again", || bells() == "3");
}

#[test]
fn a_pane_that_starts_waiting_rings_its_window_once() {
    let ag = Ag::new("agents-bell");
    ag.ctx.ok(&["new-window", "-d", "-t", "w:2"]);
    ag.ctx.ok(&["new-window", "-d", "-t", "w:3"]);
    ag.ctx.ok(&["set", "-g", "@bells", "0"]);
    ag.ctx.ok(&["set-hook", "-g", "alert-bell", "set -gF @bells '#{e|+:#{@bells},1}'"]);
    let bells = || ag.ctx.ok(&["show", "-gv", "@bells"]).trim().to_string();
    assert_eq!(ag.fmt("w:2", "#{window_bell_flag}"), "0");
    ag.ctx.ok(&["set", "-p", "-t", "w:2", "@ai_state", "waiting"]);
    wait_for("the bell", || ag.fmt("w:2", "#{window_bell_flag}") == "1");
    assert_eq!(bells(), "1");
    // once: it stays waiting
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(bells(), "1");
    // again after it stopped waiting
    ag.ctx.ok(&["set", "-p", "-t", "w:2", "@ai_state", "working"]);
    std::thread::sleep(Duration::from_millis(1500));
    ag.ctx.ok(&["set", "-p", "-t", "w:2", "@ai_state", "waiting"]);
    wait_for("the second bell", || bells() == "2");
    // monitor-bell off: no flag
    ag.ctx.ok(&["set", "-w", "-t", "w:3", "monitor-bell", "off"]);
    ag.ctx.ok(&["set", "-p", "-t", "w:3", "@ai_state", "waiting"]);
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(ag.fmt("w:3", "#{window_bell_flag}"), "0");
}

/// `@ai_state` set by a command that runs after the server loop has looked for waiting
/// panes in its turn (a hook on the pane's output, here its title) still rings at once:
/// no other event comes to wake the loop (the pane prints nothing more, and the bells
/// are counted in a file: a command's connection would be an event).
#[cfg(unix)]
#[test]
fn a_hook_on_output_that_sets_waiting_rings() {
    let ag = Ag::new("agents-bell-hook");
    let dir = ag.dir.to_string_lossy().into_owned();
    let script = stepper(&[], &[("t0", &[], Some("\\033]2;wait0\\007")), ("t1", &[], Some("\\033]2;wait1\\007")), ("t2", &[], Some("\\033]2;wait2\\007"))]);
    ag.ctx.ok(&["new-window", "-d", "-t", "w:2", "-c", &dir, &script]);
    // (no name check after the output either, whose timer would wake the loop)
    ag.ctx.ok(&["set", "-w", "-t", "w:2", "automatic-rename", "off"]);
    let bells = ag.dir.join("bells");
    ag.ctx.ok(&["set-hook", "-g", "alert-bell", &format!("run-shell -b 'echo rang >> {}'", bells.display())]);
    ag.ctx.ok(&["set-hook", "-g", "pane-title-changed", "set -p -t w:2 @ai_state waiting"]);
    for i in 0..3 {
        ag.ctx.ok(&["set", "-p", "-t", "w:2", "@ai_state", "working"]);
        ag.step(&format!("t{i}"));
        std::thread::sleep(Duration::from_millis(1500));
        let rang = std::fs::read_to_string(&bells).unwrap_or_default().lines().count();
        assert_eq!(rang, i + 1, "round {i}, title {}", ag.fmt("w:2", "#{pane_title}"));
    }
}

/// ai-next (prefix a): to an agent that waits, the next after the current pane, else to
/// an idle one; working agents and panes with no agent are passed over.
#[test]
fn ai_next_goes_to_an_agent_that_waits_then_to_an_idle_one() {
    let ag = Ag::new("agents-next");
    for w in ["2", "3", "4", "5"] {
        ag.ctx.ok(&["new-window", "-d", "-t", &format!("w:{w}")]);
    }
    let id = |w: &str| ag.fmt(&format!("w:{w}"), "#{pane_id}");
    // no agents yet (the first pane is a shell): nothing to go to
    let o = ag.fails(&["ai-next", "-p"]);
    assert!(o.stderr.contains("no agent"), "{}", o.stderr);
    ag.ctx.ok(&["set", "-p", "-t", "w:2", "@ai_state", "idle"]);
    ag.ctx.ok(&["set", "-p", "-t", "w:3", "@ai_state", "working"]);
    ag.ctx.ok(&["set", "-p", "-t", "w:4", "@ai_state", "waiting"]);
    ag.ctx.ok(&["set", "-p", "-t", "w:5", "@ai_state", "waiting"]);
    assert_eq!(ag.fmt("w", "#{ai_agents} #{ai_working} #{ai_waiting} #{ai_idle}"), "4 1 2 1");
    assert_eq!(ag.ok(&["ai-next", "-p"]).trim(), id("4"));
    // the key, from an attached client
    let t = Term::attach(&ag.ctx, &["attach", "-t", "w"], 120, 30);
    wait_for("the client", || ag.ctx.ok(&["list-clients"]).lines().count() == 1);
    let current = || ag.ctx.ok(&["display", "-p", "-t", "w", "#{window_index}"]).trim().to_string();
    t.prefix(b"a");
    wait_for("window 4", || current() == "4");
    t.prefix(b"a");
    wait_for("window 5", || current() == "5");
    t.prefix(b"a");
    wait_for("back to window 4", || current() == "4");
    // none waits: the idle one
    ag.ctx.ok(&["set", "-p", "-t", "w:4", "@ai_state", "idle"]);
    ag.ctx.ok(&["set", "-p", "-t", "w:5", "@ai_state", "working"]);
    t.prefix(b"a");
    wait_for("window 2", || current() == "2");
    // a pane whose hooks cleared @ai_state (and no agent found in it) is no agent's
    ag.ctx.ok(&["set", "-pu", "-t", "w:4", "@ai_state"]);
    assert_eq!(ag.ok(&["ai-next", "-p"]).trim(), id("2"));
    assert!(ag.ctx.ok(&["list-keys", "-T", "prefix", "a"]).contains("ai-next"));
}

#[test]
fn ai_help_documents_the_commands() {
    let ag = Ag::new("agents-help");
    let help = ag.ok(&["ai-help"]);
    for c in ["ai-run", "ai-wait", "ai-read", "ai-ls", "ai-next", "ai-send", "ai-kill", "#{ai_state}", "#{ai_waiting}", "#{window_ai_state}", "#{ai_waiting_where}", "not a security boundary"] {
        assert!(help.contains(c), "{c} in {help}");
    }
}

#[test]
fn no_ext_refuses_the_commands() {
    let ag = Ag::with(Ctx::new("agents-noext"), "agents-noext");
    let o = ag.fails(&["ai-run", sleeper()]);
    assert!(o.stderr.contains("extensions are turned off"), "{}", o.stderr);
    assert!(ag.fails(&["ai-wait", "-t", &ag.me]).stderr.contains("extensions are turned off"));
    assert_eq!(ag.fmt(&ag.me, "[#{ai_state}][#{ai_agent}]"), "[][]");
    assert_eq!(ag.fmt(&ag.me, "[#{window_ai_state}][#{ai_waiting_where}]"), "[][]");
    ag.ctx.ok(&["set", "-p", "-t", &ag.me, "@ai_state", "waiting"]);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(ag.ctx.ok(&["list-panes", "-a"]).lines().count(), 1);
}

#[test]
fn ai_run_c_is_relative_to_where_ai_run_was_run() {
    let ag = Ag::new("agents-run-c");
    std::fs::create_dir_all(ag.dir.join("sub")).unwrap();
    let o = ag.run_as(Some(&ag.me), &["ai-run", "-w", "-c", "sub", sh("pwd", "(Get-Location).Path")]);
    assert!(o.ok, "{}{}", o.stdout, o.stderr);
    let lines: Vec<&str> = o.stdout.lines().collect();
    let printed = lines[lines.len() - 2];
    if cfg!(unix) {
        assert_eq!(printed, ag.dir.join("sub").to_string_lossy(), "{}", o.stdout);
    } else {
        assert!(printed.ends_with("sub"), "{}", o.stdout);
    }
}

#[test]
fn ai_run_w_closes_the_pane_after_its_pane_died_hook() {
    let ag = Ag::new("agents-run-died");
    ag.ctx.ok(&["set-hook", "-g", "pane-died", "set -gF @died '[#{hook_pane}] [#{pane_id}] [#{pane_dead_status}]'"]);
    let o = ag.run_as(Some(&ag.me), &["ai-run", "-w", sh("exit 5", "exit 5")]);
    assert_eq!(o.code, Some(5), "{}{}", o.stdout, o.stderr);
    let pane = o.stdout.lines().next().unwrap();
    // the hook ran on the dead pane, before ai-run closed it
    assert_eq!(ag.ctx.ok(&["show", "-gv", "@died"]).trim(), format!("[{pane}] [{pane}] [5]"));
    wait_for("the pane to close", || !ag.exists(pane));
}

/// The pane `ai-run -w` closes after its output: what that changes is reported at once
/// (here its window closing, to a control client), as after a command, though no event
/// follows to wake the server loop (a control client's command: the client stays).
#[cfg(unix)]
#[test]
fn ai_run_w_reports_the_close_at_once() {
    use std::io::{BufRead, BufReader, Write};
    let ag = Ag::new("agents-run-close");
    let mut c = ag.ctx.command();
    c.current_dir(&ag.dir).env("PWSH_TMUX", "test").env("PWSH_TMUX_PANE", &ag.me).args(["-C", "attach", "-t", "w"]);
    let mut child = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let out = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send((Instant::now(), line)).is_err() {
                break;
            }
        }
    });
    let mut stdin = child.stdin.take().unwrap();
    for round in 0..3 {
        writeln!(stdin, "ai-run -w -W 'sleep 0.3; echo done{round}'").unwrap();
        stdin.flush().unwrap();
        // the window closed within a second of the output
        let mut exited = None::<Instant>;
        loop {
            let left = exited.map_or(Duration::from_secs(20), |t| Duration::from_secs(1).saturating_sub(t.elapsed()));
            let Ok((at, line)) = rx.recv_timeout(left) else { panic!("round {round}: no %window-close, the output at {exited:?}") };
            if line == "[exit 0]" {
                exited = Some(at);
            }
            if line.starts_with("%window-close") {
                assert!(exited.is_some(), "round {round}: closed before the output");
                break;
            }
        }
    }
    drop(stdin);
    let _ = child.wait();
}

/// A full-screen program (alternate screen): `ai-read -s` prints its screen, not the
/// history of the normal screen under it.
#[cfg(unix)]
#[test]
fn ai_read_s_on_the_alternate_screen_prints_that_screen() {
    let ag = Ag::new("agents-read-alt");
    let mut cmd = many_lines("hist", 80);
    cmd.push_str(&stepper(&[], &[("s1", &[], Some("\\033[?1049h\\033[HALTSCREEN"))]));
    let p = ag.spawn(&[&cmd]);
    ag.wait_text(&p, "hist79");
    assert!(ag.ok(&["ai-read", "-t", &p, "-s"]).ends_with("hist79\n"));
    ag.step("s1");
    wait_for("the alternate screen", || ag.fmt(&p, "#{alternate_on}") == "1" && ag.ctx.capture(&p).contains("ALTSCREEN"));
    assert_eq!(ag.ok(&["ai-read", "-t", &p, "-s"]), "ALTSCREEN\n");
    assert_eq!(ag.ok(&["ai-read", "-t", &p, "-s", "-S", "1"]), "ALTSCREEN\n");
}

/// A program that redraws the last lines in place (a progress display): `ai-read -s`
/// prints the lines that changed, not the whole screen again.
#[cfg(unix)]
#[test]
fn ai_read_s_after_a_redraw_prints_what_changed() {
    let ag = Ag::new("agents-read-redraw");
    let p = ag.spawn(&[&stepper(&["l0", "l1", "l2", "prog a", "prog b"], &[("s1", &[], Some("\\033[2A\\033[Jdone")), ("s2", &[], Some("\\033[2J\\033[Hfresh"))])]);
    ag.wait_text(&p, "prog b");
    assert_eq!(ag.ok(&["ai-read", "-t", &p, "-s"]), "l0\nl1\nl2\nprog a\nprog b\n");
    ag.step("s1");
    wait_for("the redraw", || !ag.ctx.capture(&p).contains("prog b"));
    assert_eq!(ag.ok(&["ai-read", "-t", &p, "-s"]), "done\n");
    // the screen cleared and written again from the top: read again
    ag.step("s2");
    wait_for("the clear", || ag.ctx.capture(&p).contains("fresh"));
    assert_eq!(ag.ok(&["ai-read", "-t", &p, "-s"]), "fresh\n");
}

/// kill-server while commands wait: they fail (exit status not 0), they do not end as
/// if they had succeeded.
#[test]
fn waits_fail_when_the_server_exits() {
    let ag = Ag::new("agents-wait-kill");
    let p = ag.spawn(&[sleeper()]);
    let start = |args: &[&str]| {
        let mut c = ag.ctx.command();
        c.env("PWSH_TMUX", "test").env("PWSH_TMUX_PANE", &ag.me).args(args);
        c.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap()
    };
    let wait = start(&["ai-wait", "-t", &p, "-p", "never-printed", "-T", "60"]);
    let run = start(&["ai-run", "-w", sleeper()]);
    wait_for("the ai-run pane", || ag.ctx.ok(&["list-panes", "-a"]).lines().count() == 3);
    std::thread::sleep(Duration::from_millis(300));
    ag.ctx.ok(&["kill-server"]);
    for child in [wait, run] {
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && err.contains("server exited"), "{:?} {err}", out.status);
    }
}

/// A command client waiting in ai-wait or ai-run -w that SIGTERM or SIGHUP ends exits
/// with 128 + the signal, where tmux's command client exits with 0 (as wait-for's still
/// does): a program that kills the wait on a timeout of its own does not see success.
#[cfg(unix)]
#[test]
fn a_wait_a_signal_ends_exits_with_128_and_the_signal() {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let ag = Ag::new("agents-wait-signal");
    let p = ag.spawn(&[sleeper()]);
    for (args, signal, code) in [
        (vec!["ai-wait", "-t", &p], "TERM", 143),
        (vec!["ai-wait", "-t", &p, "-p", "never-printed"], "HUP", 129),
        (vec!["ai-run", "-w", sleeper()], "TERM", 143),
        (vec!["wait-for", "never"], "TERM", 0),
    ] {
        let mut c = ag.ctx.command();
        c.env("PWSH_TMUX", "test").env("PWSH_TMUX_PANE", &ag.me).args(&args);
        // ignored from before exec, so no signal can arrive while it still kills
        // SAFETY: signal(2) is async-signal-safe
        unsafe {
            c.pre_exec(|| {
                libc::signal(libc::SIGTERM, libc::SIG_IGN);
                libc::signal(libc::SIGHUP, libc::SIG_IGN);
                Ok(())
            });
        }
        let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let pid = child.id().to_string();
        // a signal before the client has caught it is ignored: send it until it goes
        let start = Instant::now();
        while child.try_wait().unwrap().is_none() {
            assert!(start.elapsed() < Duration::from_secs(20), "{args:?} did not exit on SIG{signal}");
            Command::new("kill").args([&format!("-{signal}"), &pid]).status().unwrap();
            for _ in 0..40 {
                if child.try_wait().unwrap().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?} SIG{signal}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{args:?}");
    }
}

/// A client that goes while it waits: the rest of its command list does not run, even
/// when the wait would end right after.
#[test]
fn a_wait_whose_client_went_runs_nothing_more() {
    let ag = Ag::new("agents-wait-gone");
    for i in 0..3 {
        let go = format!("go{i}");
        let hit = format!("hit{i}");
        let p = ag.spawn(&[&stepper(&["started"], &[(&go, &[&hit], None)])]);
        ag.wait_text(&p, "started");
        let mut c = ag.ctx.command();
        let after = format!("@after{i}");
        c.env("PWSH_TMUX", "test").env("PWSH_TMUX_PANE", &ag.me).args(["ai-wait", "-t", &p, "-p", &format!("^{hit}"), ";", "set", "-g", &after, "yes"]);
        let mut child = c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(400));
        child.kill().unwrap();
        child.wait().unwrap();
        // the server learns that the client went when its reader thread has the cpu and
        // sees the end of the connection: a wait that ends before that still has its client
        // (a pause of 50 ms was too short on a loaded machine; nothing shows the server
        // having noticed, a command client has no session to list)
        std::thread::sleep(Duration::from_millis(500));
        ag.step(&go);
        ag.wait_text(&p, &hit);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(ag.ctx.ok(&["show", "-gqv", &after]).trim(), "", "round {i}");
    }
}

/// An attached client's queue waits behind its ai-wait, as it waits behind run-shell:
/// a key pressed meanwhile runs after the rest of the waiting command list.
#[test]
fn an_attached_clients_keys_wait_behind_its_wait() {
    let ag = Ag::new("agents-blocked");
    let p = ag.spawn(&[sleeper()]);
    ag.ctx.ok(&["set", "-g", "@order", "start"]);
    ag.ctx.ok(&["bind", "W", &format!("ai-wait -t {p} -i 2 ; set -ga @order ,W-done")]);
    ag.ctx.ok(&["bind", "E", "set -ga @order ,E"]);
    let t = Term::attach(&ag.ctx, &["attach", "-t", "w"], 120, 30);
    wait_for("the client", || ag.ctx.ok(&["list-clients"]).lines().count() == 1);
    t.prefix(b"W");
    t.prefix(b"E");
    std::thread::sleep(Duration::from_millis(500));
    let order = || ag.ctx.ok(&["show", "-gv", "@order"]).trim().to_string();
    assert_eq!(order(), "start");
    wait_for("the wait to end", || order() != "start");
    wait_for("E", || order().ends_with(",E"));
    assert_eq!(order(), "start,W-done,E");
}
