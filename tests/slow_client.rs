//! A client that stops reading (tmux's TTY_BLOCK): it is not disconnected, the server
//! does not queue the output it cannot take, and once it reads again it is redrawn.

mod common;

/// Like the tmux 3.8 run of the same scenario: the attached client is stopped with
/// SIGSTOP while two panes print 300000 lines each, stays stopped for longer than the
/// write timeout of command clients, then continues and shows the final screen.
#[cfg(unix)]
#[test]
fn a_stopped_client_is_kept_and_redrawn_when_it_continues() {
    use common::*;
    use std::time::Duration;

    let ctx = Ctx::new("slow");
    let go = std::env::temp_dir().join(format!("pwsh-tmux-slow-{}", ctx.socket));
    let _ = std::fs::remove_file(&go);
    let pane = format!("while [ ! -e '{}' ]; do sleep 0.05; done; seq 1 300000; echo END; exec sleep 1000", go.display());
    ctx.ok(&["-f", "/dev/null", "new-session", "-d", "-s", "s", "-x", "120", "-y", "32", "sh", "-c", &pane]);
    ctx.ok(&["set", "-g", "status", "off"]);
    ctx.ok(&["split-window", "-h", "-t", "s", "sh", "-c", &pane]);
    let t = Term::attach(&ctx, &["attach", "-t", "s"], 120, 32);
    wait_for("the client", || ctx.ok(&["list-clients", "-F", "#{client_width}x#{client_height}"]).trim() == "120x32");
    std::thread::sleep(Duration::from_millis(500));
    let pid = t.child.process_id().unwrap().to_string();
    let counters = || {
        let v = ctx.ok(&["list-clients", "-F", "#{client_written} #{client_discarded}"]);
        let v: Vec<u64> = v.split_whitespace().map(|n| n.parse().unwrap()).collect();
        assert_eq!(v.len(), 2, "one client");
        (v[0], v[1])
    };
    let (written0, _) = counters();

    assert!(std::process::Command::new("kill").args(["-STOP", &pid]).status().unwrap().success());
    std::fs::write(&go, b"").unwrap();
    let done = |p: &str| ctx.capture(p).lines().any(|l| l == "END");
    wait_for("both panes to finish", || done("s:0.0") && done("s:0.1"));
    // longer than IO_TIMEOUT: an attached client is not dropped for not reading
    std::thread::sleep(Duration::from_secs(11));
    let (written, discarded) = counters();
    // 2 x 1.9 MB of pane output; what was queued is the socket's buffer and about one
    // block threshold (1 + 120 * 32 * 8 bytes), not the frames of every render
    assert!(written - written0 < 1 << 20, "written {}", written - written0);
    assert!(discarded > 100_000, "discarded {discarded}");

    assert!(std::process::Command::new("kill").args(["-CONT", &pid]).status().unwrap().success());
    t.wait_screen("the final screen", |s| {
        let rows: Vec<&str> = s.lines().collect();
        rows.len() >= 31 && rows[29].starts_with("300000 ") && rows[29].ends_with("│300000")
            && rows[30].starts_with("END ") && rows[30].ends_with("│END")
    });
    // the whole screen, not only the last rows: the redraw after unblocking
    let rows: Vec<String> = t.contents().lines().map(str::to_string).collect();
    let width: usize = ctx.fmt("s:0.0", "#{pane_width}").parse().unwrap();
    let left: Vec<String> = ctx.capture("s:0.0").lines().map(str::to_string).collect();
    for (y, l) in left.iter().enumerate().take(31) {
        assert!(rows[y].starts_with(&format!("{l:<width$}│")), "row {y}: {:?} vs {l:?}", rows[y]);
    }
    assert_eq!(ctx.ok(&["list-clients"]).lines().count(), 1);
    let _ = std::fs::remove_file(&go);
}

/// What a control client's reader has collected so far, with a thread that reads its
/// stdout (a pipe) as fast as `pause_ms` allows once `go` is set.
#[cfg(unix)]
struct Drain {
    data: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    go: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(unix)]
impl Drain {
    fn start(mut stdout: std::process::ChildStdout, pause_ms: u64) -> Drain {
        use std::io::Read;
        use std::sync::atomic::Ordering;
        let data = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let go = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (d, g) = (data.clone(), go.clone());
        std::thread::spawn(move || {
            while !g.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let mut buf = [0u8; 32 * 1024];
            while let Ok(n) = stdout.read(&mut buf) {
                if n == 0 {
                    break;
                }
                d.lock().unwrap().extend_from_slice(&buf[..n]);
                std::thread::sleep(std::time::Duration::from_millis(pause_ms));
            }
        });
        Drain { data, go }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.data.lock().unwrap()).into_owned()
    }

    fn wait_for(&self, what: &str, secs: u64, f: impl Fn(&str) -> bool) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        while !f(&self.text()) {
            let t = self.text();
            assert!(std::time::Instant::now() < end, "no {what}; got {} bytes ending {:?}", t.len(), &t[t.len().saturating_sub(200)..]);
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// The text of the %output lines of a pane (the escapes \ooo undone), of %output or %extended-output.
#[cfg(unix)]
fn output_text(all: &str, pane: &str) -> String {
    let prefix = format!("%output {pane} ");
    let extended = format!("%extended-output {pane} ");
    let mut out = Vec::new();
    for line in all.lines() {
        // (%extended-output: the age, then " : ")
        let Some(rest) = line.strip_prefix(&prefix).or_else(|| line.strip_prefix(&extended).and_then(|r| r.split_once(" : ").map(|x| x.1))) else { continue };
        let b = rest.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(u8::is_ascii_digit) {
                out.push(u8::from_str_radix(&rest[i + 1..i + 4], 8).unwrap());
                i += 4;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// tmux 3.8 does not end a control client whose stdout is slow but takes what is written:
/// server_client_check_pane_buffer stops reading the pane while the client has output it
/// has not written, so the program writing to the pane blocks. Here the client's stdout
/// is not read at all for a while (the pane stops short of its end, and nothing is
/// dropped), then read slowly: every line of the pane arrives, in order, and the client
/// leaves with a plain %exit.
#[cfg(unix)]
#[test]
fn a_control_client_that_reads_slowly_holds_the_pane_back_and_loses_nothing() {
    use common::*;
    use std::io::Write;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let ctx = Ctx::new("ctlthrottle");
    let go = std::env::temp_dir().join(format!("pwsh-tmux-ctlthrottle-{}", ctx.socket));
    let _ = std::fs::remove_file(&go);
    // 300000 numbered lines, 2 MB of pane output
    let pane = format!("while [ ! -e '{}' ]; do sleep 0.05; done; seq 1 300000; echo END; exec sleep 1000", go.display());
    ctx.ok(&["-f", "/dev/null", "new-session", "-d", "-s", "s", "-x", "80", "-y", "24", "sh", "-c", &pane]);
    let mut child = ctx.command().args(["-C", "attach", "-t", "s"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let drain = Drain::start(child.stdout.take().unwrap(), 2);
    wait_for("the control client", || ctx.ok(&["list-clients"]).lines().count() == 1);
    std::fs::write(&go, b"").unwrap();

    // nobody reads the client's stdout: the pane's program is blocked well before its end
    // (an unthrottled pane would be done in a moment, its output queued in the client)
    std::thread::sleep(Duration::from_secs(5));
    let screen = ctx.capture("s");
    assert!(!screen.lines().any(|l| l == "END"), "the pane ran to its end with stdout not read:\n{screen}");
    let last: u32 = screen.lines().rev().find_map(|l| l.trim().parse().ok()).unwrap_or(0);
    assert!(last < 300000, "the pane printed all of it ({last})");
    assert!(child.try_wait().unwrap().is_none());
    let before = last;
    std::thread::sleep(Duration::from_secs(1));
    let after: u32 = ctx.capture("s").lines().rev().find_map(|l| l.trim().parse().ok()).unwrap_or(0);
    assert_eq!(before, after, "the pane went on while its output could not be taken");

    // now read it, slowly
    drain.go.store(true, std::sync::atomic::Ordering::SeqCst);
    let start = Instant::now();
    drain.wait_for("END", 120, |t| t.contains("END"));
    let text = drain.text();
    assert!(!text.contains("too far behind"), "{:.300}", text);
    let lines = output_text(&text, "%0").replace('\r', "");
    let mut expect = String::new();
    for n in 1..=300000 {
        expect.push_str(&n.to_string());
        expect.push('\n');
    }
    expect.push_str("END\n");
    assert!(lines.ends_with(&expect), "the pane's output is not whole after {:?}: {} bytes, ends {:?}", start.elapsed(), lines.len(), &lines[lines.len().saturating_sub(60)..]);
    let _ = writeln!(stdin);
    drain.wait_for("the exit", 60, |t| t.ends_with("%exit\n"));
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(0));
    let _ = std::fs::remove_file(&go);
}

/// A control client with pause-after, as tmux 3.8: a pane whose output waited longer than
/// the time is paused (%pause), not the client ended, however much the panes write. The
/// age is looked at as the client writes (control_write_pending): here its stdout is not
/// read for 4 s with 2 s allowed, and the first output it takes brings the %pause of the
/// panes with output left behind. (Four panes, so that output is certain to be left
/// behind the part being written when stdout stops.) A paused pane is read again and runs
/// to its end, and its output goes on after %continue.
#[cfg(unix)]
#[test]
fn a_control_client_with_pause_after_has_the_pane_paused_not_ended() {
    use common::*;
    use std::io::Write;
    use std::process::Stdio;
    use std::time::Duration;

    let ctx = Ctx::new("ctlpause");
    let go = std::env::temp_dir().join(format!("pwsh-tmux-ctlpause-{}", ctx.socket));
    let _ = std::fs::remove_file(&go);
    let pane = format!("while [ ! -e '{}' ]; do sleep 0.05; done; seq 1 100000; echo END; while [ ! -e '{}.2' ]; do sleep 0.05; done; echo AGAIN; exec sleep 1000", go.display(), go.display());
    ctx.ok(&["-f", "/dev/null", "new-session", "-d", "-s", "s", "-x", "80", "-y", "24", "sh", "-c", &pane]);
    for _ in 0..3 {
        ctx.ok(&["new-window", "-d", "-t", "s:", "sh", "-c", &pane]);
    }
    let mut child = ctx.command().args(["-C", "attach", "-t", "s"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let drain = Drain::start(child.stdout.take().unwrap(), 0);
    wait_for("the control client", || ctx.ok(&["list-clients"]).lines().count() == 1);
    writeln!(stdin, "refresh-client -f pause-after=2").unwrap();
    stdin.flush().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    std::fs::write(&go, b"").unwrap();
    // stdout is not read: the panes stop (and their output has waited for a long time)
    std::thread::sleep(Duration::from_secs(4));
    assert!(child.try_wait().unwrap().is_none());
    drain.go.store(true, std::sync::atomic::Ordering::SeqCst);
    drain.wait_for("a pause", 60, |t| t.lines().any(|l| l.starts_with("%pause %")));
    let text = drain.text();
    assert!(text.contains("%extended-output %"), "{:.300}", text);
    assert!(!text.contains("%exit"), "the client was ended: {:.300}", text);
    let paused: Vec<String> = text.lines().filter(|l| l.starts_with("%pause %")).map(|l| l[7..].to_string()).collect();
    // paused, a pane is read again and runs to its end
    for p in &paused {
        let id = p.trim_start_matches('%');
        wait_for("the pane to finish", || ctx.capture(&format!("%{id}")).lines().any(|l| l == "END"));
    }
    assert!(child.try_wait().unwrap().is_none());
    for p in &paused {
        writeln!(stdin, "refresh-client -A '{p}:continue'").unwrap();
    }
    stdin.flush().unwrap();
    for p in &paused {
        drain.wait_for("the continue", 60, |t| t.contains(&format!("\n%continue {p}\n")));
    }
    std::fs::write(format!("{}.2", go.display()), b"").unwrap();
    for p in &paused {
        drain.wait_for("output after it", 60, |t| output_text(t, p).ends_with("AGAIN\r\n"));
    }
    assert!(!drain.text().contains("%exit"));
    let _ = writeln!(stdin);
    drain.wait_for("the exit", 60, |t| t.ends_with("%exit\n"));
    assert_eq!(child.wait().unwrap().code(), Some(0));
    let _ = std::fs::remove_file(&go);
    let _ = std::fs::remove_file(format!("{}.2", go.display()));
}

/// A pane held back for a control client still exits, is killed and is respawned. As in
/// tmux a pane that has exited keeps its window until the output it wrote has been read
/// (window_pane_destroy_ready looks at what the terminal still holds), and that output
/// comes first, then the window goes. Killing or respawning a held pane is at once.
#[cfg(unix)]
#[test]
fn a_pane_held_back_for_a_control_client_still_exits_is_killed_and_respawned() {
    use common::*;
    use std::io::Write;
    use std::process::Stdio;
    use std::time::Duration;

    let ctx = Ctx::new("ctlheld");
    ctx.ok(&["-f", "/dev/null", "new-session", "-d", "-s", "s", "-x", "80", "-y", "24", "sh", "-c", "seq 1 300000"]);
    ctx.ok(&["new-window", "-d", "-t", "s:", "sh", "-c", "exec sleep 1000"]);
    let mut child = ctx.command().args(["-C", "attach", "-t", "s"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let drain = Drain::start(child.stdout.take().unwrap(), 1);
    wait_for("the control client", || ctx.ok(&["list-clients"]).lines().count() == 1);
    // the pane has exited, its output not read: the window stays
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(ctx.ok(&["list-windows", "-t", "s", "-F", "#{window_index}"]).lines().count(), 2, "the window went with output unread");
    assert!(child.try_wait().unwrap().is_none());
    // read: all of it, then the window goes
    drain.go.store(true, std::sync::atomic::Ordering::SeqCst);
    drain.wait_for("the window to go", 120, |t| t.contains("\n%window-close @0\n"));
    let text = drain.text();
    let lines = output_text(&text, "%0").replace('\r', "");
    assert!(lines.ends_with("299999\n300000\n"), "ends {:?}", &lines[lines.len().saturating_sub(40)..]);
    assert!(text.find("\n%output %0 ").unwrap() < text.find("\n%window-close @0\n").unwrap());
    assert!(!text.contains("too far behind"));

    // a held pane: killed and respawned without waiting for the client. (The first client
    // leaves; a second one, whose stdout nobody reads, is the only one the pane shows.)
    let _ = writeln!(stdin);
    drain.wait_for("the exit", 60, |t| t.ends_with("%exit\n"));
    assert_eq!(child.wait().unwrap().code(), Some(0));
    ctx.ok(&["new-window", "-d", "-t", "s:", "sh", "-c", "seq 1 300000; exec sleep 1000"]);
    let held = ctx.ok(&["list-windows", "-t", "s", "-F", "#{window_index}"]).lines().last().unwrap().to_string();
    let target = format!("s:{held}");
    let mut second = ctx.command().args(["-C", "attach", "-t", "s"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let _stdin2 = second.stdin.take().unwrap();
    let _stdout2 = second.stdout.take().unwrap();
    wait_for("the second client", || ctx.ok(&["list-clients"]).lines().count() == 1);
    // (a new pane's output may be all read before the client attached: respawn it, which
    // prints again with the client there)
    ctx.ok(&["respawn-pane", "-k", "-t", &target, "sh", "-c", "seq 1 300000; exec sleep 1000"]);
    std::thread::sleep(Duration::from_secs(4));
    let screen = ctx.capture(&target);
    assert!(!screen.lines().any(|l| l.trim() == "300000"), "the pane was not held back:\n{screen}");
    let before = ctx.capture(&target);
    ctx.ok(&["respawn-pane", "-k", "-t", &target, "sh", "-c", "echo RESPAWNED; exec sleep 1000"]);
    wait_for("the respawned pane", || ctx.capture(&target).contains("RESPAWNED"));
    assert_ne!(before, ctx.capture(&target));
    ctx.ok(&["kill-window", "-t", &target]);
    assert_eq!(ctx.ok(&["list-windows", "-t", "s", "-F", "#{window_index}"]).lines().count(), 1);
    assert!(second.try_wait().unwrap().is_none());
    second.kill().unwrap();
    let _ = second.wait();
}

/// control_pane_offset: a control client that cannot take more holds back the panes it has
/// been given output of. It has no record (control_add_pane) of a pane that has written
/// nothing yet, so that pane is read: its first output reaches the screen, and so does a
/// respawned pane's.
#[cfg(unix)]
#[test]
fn a_held_back_pane_does_not_stop_panes_the_control_client_has_nothing_of() {
    use common::*;
    use std::process::Stdio;
    use std::time::Duration;

    let ctx = Ctx::new("ctlothers");
    ctx.ok(&["-f", "/dev/null", "new-session", "-d", "-s", "s", "-x", "80", "-y", "24", "sh", "-c", "exec cat"]);
    let quiet = |name: &str| ctx.ok(&["new-window", "-d", "-P", "-F", "#{pane_id}", "-t", "s:", "-n", name, "sh", "-c", "exec cat"]).trim().to_string();
    let (first, second) = (quiet("first"), quiet("second"));
    // (stdout is a pipe that nobody reads)
    let mut child = ctx.command().args(["-C", "attach", "-t", "s"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let _stdin = child.stdin.take().unwrap();
    let _stdout = child.stdout.take().unwrap();
    wait_for("the control client", || ctx.ok(&["list-clients"]).lines().count() == 1);
    let flood = ctx.ok(&["new-window", "-d", "-P", "-F", "#{pane_id}", "-t", "s:", "sh", "-c", "seq 1 3000000; exec sleep 1000"]).trim().to_string();
    let mut last = String::new();
    wait_for("the flooding pane to be held back", || {
        std::thread::sleep(Duration::from_millis(500));
        let screen = ctx.capture(&flood);
        let held = !screen.trim().is_empty() && screen == last;
        last = screen;
        held
    });
    assert!(!last.lines().any(|l| l == "3000000"), "the pane was not held back:\n{last}");

    ctx.ok(&["send-keys", "-t", &first, "-l", "FIRSTWORDS"]);
    wait_for("the other pane's output", || ctx.capture(&first).contains("FIRSTWORDS"));

    ctx.ok(&["respawn-pane", "-k", "-t", &flood, "sh", "-c", "sleep 1; echo RESPAWNED; exec sleep 1000"]);
    // (output of another pane before the new program's: the reader goes round its loop)
    ctx.ok(&["send-keys", "-t", &second, "-l", "SECONDWORDS"]);
    wait_for("a third pane's output", || ctx.capture(&second).contains("SECONDWORDS"));
    wait_for("the respawned pane", || ctx.capture(&flood).contains("RESPAWNED"));
    assert!(child.try_wait().unwrap().is_none());
    child.kill().unwrap();
    let _ = child.wait();
}
