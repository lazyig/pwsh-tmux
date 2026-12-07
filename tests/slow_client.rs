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

/// A control client whose stdout is not read. tmux 3.8's server writes to that stdout
/// itself and ends the client as "too far behind" (control_check_age,
/// control_check_reply_buffer); here the client reads its connection on (so it is not
/// dropped at the 10 s write deadline), holds the output and says what it has written,
/// and the server ends it the same way once 64 MiB are not written. Its %exit line is
/// written once stdout takes it, after what stdout had already taken, and it leaves with
/// tmux's status 0.
#[cfg(unix)]
#[test]
fn a_control_client_whose_stdout_is_not_read_is_too_far_behind() {
    use common::*;
    use std::io::{Read, Write};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let ctx = Ctx::new("ctlbehind");
    let go = std::env::temp_dir().join(format!("pwsh-tmux-ctlbehind-{}", ctx.socket));
    let _ = std::fs::remove_file(&go);
    // 28 MB of "y\n": some 70 MB of %output ("y\015\012")
    let pane = format!("while [ ! -e '{}' ]; do sleep 0.05; done; yes | head -c 28000000; echo END; exec sleep 1000", go.display());
    ctx.ok(&["-f", "/dev/null", "new-session", "-d", "-s", "s", "-x", "80", "-y", "24", "sh", "-c", &pane]);
    let mut child = ctx.command().args(["-C", "attach", "-t", "s"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    wait_for("the control client", || ctx.ok(&["list-clients"]).lines().count() == 1);
    std::fs::write(&go, b"").unwrap();
    let start = Instant::now();
    // (longer than wait_for waits: the output takes a while on a busy machine)
    let deadline = start + Duration::from_secs(300);
    while !ctx.capture("s").lines().any(|l| l == "END") {
        assert!(Instant::now() < deadline, "the pane did not finish");
        std::thread::sleep(Duration::from_millis(200));
    }
    // the client is still there, waiting for its stdout to take the %exit line
    assert!(child.try_wait().unwrap().is_none());
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut all = Vec::new();
        stdout.read_to_end(&mut all).unwrap();
        all
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        assert!(Instant::now() < deadline, "the client did not leave");
        std::thread::sleep(Duration::from_millis(50));
    };
    let all = reader.join().unwrap();
    let text = String::from_utf8_lossy(&all);
    assert!(text.ends_with("\n%exit too far behind\n"), "ends with {:?}", &text[text.len().saturating_sub(200)..]);
    assert_eq!(status.code(), Some(0), "after {:?}", start.elapsed());
    // what the pipe had taken and one batch: the rest was dropped
    assert!(all.len() < 1 << 20, "{} bytes", all.len());
    assert!(text.lines().filter(|l| !l.starts_with('%')).count() <= 1, "{text:.300}");
    // the server is fine and the client gone
    let _ = writeln!(stdin, "");
    wait_for("the client to go", || ctx.ok(&["list-clients"]).trim().is_empty());
    let _ = std::fs::remove_file(&go);
}
