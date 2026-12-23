//! The terminal of a -CC client (client.c:346-365): set up while it runs, put back when
//! it leaves. The client runs on a pty of the test's own.
#![cfg(unix)]

mod common;

use common::*;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Pty {
    master: File,
    /// held open, to look at the terminal before, during and after the client
    slave: File,
    data: Arc<Mutex<Vec<u8>>>,
    paused: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
    }
}

impl Pty {
    fn new() -> Pty {
        let (mut m, mut s) = (-1, -1);
        // SAFETY: openpty fills the two descriptors, which the Files then own
        let (master, slave) = unsafe {
            assert_eq!(libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), 0);
            for fd in [m, s] {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            (File::from_raw_fd(m), File::from_raw_fd(s))
        };
        let data = Arc::new(Mutex::new(Vec::new()));
        let (paused, done) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (mut reader, d, p, end) = (master.try_clone().unwrap(), data.clone(), paused.clone(), done.clone());
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while !end.load(Ordering::SeqCst) {
                let mut fd = libc::pollfd { fd: reader.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                // SAFETY: one pollfd
                if p.load(Ordering::SeqCst) || unsafe { libc::poll(&mut fd, 1, 20) } <= 0 {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                match reader.read(&mut buf) {
                    Ok(n) if n > 0 => d.lock().unwrap().extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
        });
        Pty { master, slave, data, paused, done }
    }

    /// The terminal's settings.
    fn termios(&self) -> libc::termios {
        // SAFETY: tcgetattr fills the struct
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            assert_eq!(libc::tcgetattr(self.slave.as_raw_fd(), &mut t), 0);
            t
        }
    }

    /// The settings as comparable values (PENDIN is the kernel's own, on BSD).
    fn settings(&self) -> (u64, u64, u64, u64, Vec<u8>, u64, u64) {
        let t = self.termios();
        // SAFETY: reads of a filled struct
        let (i, o) = unsafe { (libc::cfgetispeed(&t), libc::cfgetospeed(&t)) };
        let lflag = t.c_lflag & !libc::PENDIN;
        (t.c_iflag as u64, t.c_oflag as u64, t.c_cflag as u64, lflag as u64, t.c_cc.to_vec(), i as u64, o as u64)
    }

    fn client(&self, ctx: &Ctx, args: &[&str]) -> Child {
        let io = || Stdio::from(self.slave.try_clone().unwrap());
        ctx.command().args(args).stdin(io()).stdout(io()).stderr(io()).spawn().unwrap()
    }

    fn send(&self, data: &str) {
        (&self.master).write_all(data.as_bytes()).unwrap();
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.data.lock().unwrap()).into_owned()
    }

    fn wait(&self, what: &str, f: impl Fn(&str) -> bool) {
        wait_for(what, || f(&self.text()));
    }
}

/// Every line ends in "\r\n", once.
fn assert_line_ends(text: &str) {
    let b = text.as_bytes();
    for (i, _) in b.iter().enumerate().filter(|(_, c)| **c == b'\n') {
        let around = || String::from_utf8_lossy(&b[i.saturating_sub(40)..i + 1]).into_owned();
        assert!(i >= 1 && b[i - 1] == b'\r', "a bare newline: {:?}", around());
        assert!(i < 2 || b[i - 2] != b'\r', "two carriage returns: {:?}", around());
    }
}

fn wait_exit(child: &mut Child) -> std::process::ExitStatus {
    let mut status = None;
    wait_for("the client to exit", || {
        status = child.try_wait().unwrap();
        status.is_some()
    });
    status.unwrap()
}

fn session(ctx: &Ctx, command: &str) {
    ctx.ok(&["-f", "/dev/null", "new-session", "-d", "-s", "s", "-x", "80", "-y", "24", "sh", "-c", command]);
}

fn assert_set_up(t: &libc::termios) {
    assert_eq!(t.c_iflag, libc::ICRNL | libc::IXANY, "iflag");
    assert_ne!(t.c_oflag & libc::OPOST, 0, "oflag");
    assert_eq!(t.c_oflag & libc::ONLCR, 0, "oflag");
    assert_eq!(t.c_lflag & (libc::ECHO | libc::ICANON | libc::ISIG | libc::IEXTEN), 0, "lflag");
    assert_eq!(t.c_cflag & (libc::CSIZE | libc::CREAD | libc::HUPCL | libc::PARENB), libc::CS8 | libc::CREAD | libc::HUPCL, "cflag");
    assert_eq!((t.c_cc[libc::VMIN], t.c_cc[libc::VTIME]), (1, 0));
}

#[test]
fn a_cc_client_sets_the_terminal_up_and_puts_it_back_at_detach() {
    let ctx = Ctx::new("cctty");
    let go = ctx.temp("go");
    let _ = std::fs::remove_file(&go);
    session(&ctx, &format!("while [ ! -e '{}' ]; do sleep 0.05; done; seq -f %.0f 1 200000; echo END; exec sleep 1000", go.display()));
    let pty = Pty::new();
    let before = pty.settings();
    let mut child = pty.client(&ctx, &["-CC", "attach", "-t", "s"]);
    pty.wait("the attach", |t| t.contains("\x1bP1000p") && t.contains("%session-changed"));
    assert_set_up(&pty.termios());
    // a signal tmux's control client ignores does not end it
    for sig in [libc::SIGINT, libc::SIGQUIT] {
        // SAFETY: the client this test started
        unsafe { libc::kill(child.id() as libc::pid_t, sig) };
    }
    // nobody reads for a while, so writes are cut wherever the terminal is full
    pty.paused.store(true, Ordering::SeqCst);
    std::fs::write(&go, b"").unwrap();
    std::thread::sleep(Duration::from_secs(2));
    pty.paused.store(false, Ordering::SeqCst);
    wait_for("all the output", || {
        let d = pty.data.lock().unwrap();
        String::from_utf8_lossy(&d[d.len().saturating_sub(4096)..]).contains("END")
    });
    // the command typed is not echoed; the terminal's CR ends it
    pty.send("display-message -p 'MARK-#{session_name}'\r");
    pty.wait("the reply", |t| t.contains("MARK-s\r\n%end"));
    assert!(!pty.text().contains("display-message"), "the input was echoed");
    pty.send("detach-client\r");
    pty.wait("the end", |t| t.ends_with("\x1b\\"));
    assert_eq!(wait_exit(&mut child).code(), Some(0));
    assert_eq!(pty.settings(), before);
    let text = pty.text();
    assert_line_ends(&text);
    assert!(text.contains("%exit\r\n\x1b\\"), "{:?}", &text[text.len() - 100..]);
    // the pane's lines, all of them and in order
    let output: String = text.lines().filter_map(|l| l.strip_prefix("%output %0 ")).collect();
    let output = output.replace("\\015", "").replace("\\012", "\n");
    let mut expect: String = (1..=200000).map(|n| format!("{n}\n")).collect();
    expect.push_str("END\n");
    assert!(output.ends_with(&expect), "{} bytes", output.len());
    let _ = std::fs::remove_file(&go);
}

#[test]
fn a_cc_client_puts_the_terminal_back_when_the_server_or_a_signal_ends_it() {
    // kill-server, then SIGTERM and SIGHUP
    for end in [None, Some(libc::SIGTERM), Some(libc::SIGHUP)] {
        let ctx = Ctx::new("ccend");
        session(&ctx, "exec cat");
        let pty = Pty::new();
        let before = pty.settings();
        let mut child = pty.client(&ctx, &["-CC", "attach", "-t", "s"]);
        pty.wait("the attach", |t| t.contains("%session-changed"));
        assert_set_up(&pty.termios());
        match end {
            None => drop(ctx.ok(&["kill-server"])),
            // SAFETY: the client this test started
            Some(sig) => assert_eq!(unsafe { libc::kill(child.id() as libc::pid_t, sig) }, 0),
        }
        wait_exit(&mut child);
        pty.wait("the end", |t| t.ends_with("\x1b\\"));
        assert_eq!(pty.settings(), before, "{end:?}");
        assert_line_ends(&pty.text());
    }
}

/// A client a signal ends while its terminal takes nothing leaves by its alarm, which
/// puts the terminal back too.
#[test]
fn a_cc_client_that_is_stuck_writing_puts_the_terminal_back() {
    let ctx = Ctx::new("ccstuck");
    session(&ctx, "sleep 1; seq -f %.0f 1 3000000; exec sleep 1000");
    let pty = Pty::new();
    let before = pty.settings();
    let mut child = pty.client(&ctx, &["-CC", "attach", "-t", "s"]);
    pty.wait("the attach", |t| t.contains("%session-changed"));
    pty.paused.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_secs(3));
    // SAFETY: the client this test started
    assert_eq!(unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) }, 0);
    wait_exit(&mut child);
    assert_eq!(pty.settings(), before);
}

#[test]
fn other_clients_leave_the_terminal_as_it_is_and_cc_needs_one() {
    let ctx = Ctx::new("ccnot");
    session(&ctx, "exec cat");
    let pty = Pty::new();
    let before = pty.settings();
    // -C: the kernel makes the line ends
    let mut child = pty.client(&ctx, &["-C", "attach", "-t", "s"]);
    pty.wait("the attach", |t| t.contains("%session-changed"));
    assert_eq!(pty.settings(), before);
    pty.send("detach-client\n");
    assert_eq!(wait_exit(&mut child).code(), Some(0));
    pty.wait("the exit", |t| t.ends_with("%exit\r\n"));
    assert_line_ends(&pty.text());
    // a command of a -CC client that does not attach
    let mut child = pty.client(&ctx, &["-CC", "display-message", "-p", "ONE\nTWO"]);
    assert_eq!(wait_exit(&mut child).code(), Some(0));
    pty.wait("the reply", |t| t.contains("TWO"));
    assert_eq!(pty.settings(), before);
    assert_line_ends(&pty.text());

    let out = ctx.command().args(["-CC", "attach", "-t", "s"]).stdin(Stdio::null()).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("tcgetattr failed: "), "{out:?}");
}
