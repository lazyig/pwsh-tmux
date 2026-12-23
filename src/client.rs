//! Command-line client: sends the command line to the server (starting it if needed),
//! prints replies, and becomes a terminal proxy when the server attaches it.

use crate::ipc;
use crate::protocol::*;
use crate::term;
use interprocess::local_socket::Stream;
use std::io::{BufReader, Read, Write};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// Names a file the client appends its terminal output to (used by the tests).
pub const OUTPUT_COPY: &str = "PWSH_TMUX_OUTPUT_COPY";

/// How much the client reads from the server at once. One read can take many
/// frames, so the server, whose writes do not wait, finds room in the pipe sooner
/// (a Windows pipe hands a write straight to a waiting read of this size).
const READ_BUFFER: usize = 64 * 1024;

/// Whether `buffered` (what the reader holds) starts with a whole output frame.
/// Its handling flushes the terminal, so the frame before it need not.
fn output_frame_buffered(buffered: &[u8]) -> bool {
    match buffered {
        [kind, a, b, c, d, rest @ ..] if *kind == S_OUTPUT => rest.len() >= u32::from_le_bytes([*a, *b, *c, *d]) as usize,
        _ => false,
    }
}

/// A control client that queues its output (CAP_CONTROL_ACK) holds no more than this
/// before it stops reading the connection: the server ends it as too far behind at
/// CONTROL_MAX_UNWRITTEN (replies) plus CONTROL_MAX_OUTPUT_UNWRITTEN (pane output), so this
/// is only reached by a server that does not (it then drops the connection at its write
/// deadline, as before).
const CONTROL_QUEUE_LIMIT: usize = (CONTROL_MAX_UNWRITTEN + CONTROL_MAX_OUTPUT_UNWRITTEN) as usize + (1 << 20);

/// tmux's CONTROL_BUFFER_HIGH, the most its server puts in the stdout buffer: the control
/// output thread fills its write buffer to this much once no more than CONTROL_BUFFER_LOW
/// is left in it (control_write_callback). A frame larger than this is written in parts,
/// so the output not written yet is held (and ages) as tmux's pane blocks do.
const CONTROL_WRITE_BATCH: usize = 8192;

/// How long stdout may take nothing before the server is told: a reader that is only a
/// moment behind is not worth two messages (meanwhile the server reads no more than
/// CONTROL_THROTTLE ahead).
#[cfg(unix)]
const CONTROL_STALL_GRACE_MS: i32 = 10;

/// The control client's stdout as its output thread writes it: looked at once, so that
/// each write takes what there is room for and does not wait, as tmux's to the
/// non-blocking descriptor it writes to (control_start's setblocking). What a write
/// leaves of the buffer is what decides whether panes are held, so a full pipe or
/// terminal must take the part that fits.
#[cfg(unix)]
struct ControlStdout {
    /// S_IFSOCK or S_IFIFO, which need something done for each write.
    kind: libc::mode_t,
    /// A terminal, opened again by its name: a description of its own, non-blocking,
    /// where the one it came with is stdin's too and stays as it is.
    terminal: Option<std::fs::File>,
    /// The terminal -CC set up without ONLCR (term::control_tty).
    crlf: Option<Crlf>,
}

#[cfg(unix)]
impl ControlStdout {
    fn new() -> ControlStdout {
        // SAFETY: fstat fills the struct
        let kind = unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            if libc::fstat(libc::STDOUT_FILENO, &mut st) == 0 { st.st_mode & libc::S_IFMT } else { 0 }
        };
        let crlf = term::control_tty::crlf(libc::STDOUT_FILENO).then(Crlf::default);
        ControlStdout { kind, terminal: reopen_terminal(libc::STDOUT_FILENO), crlf }
    }

    fn fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        self.terminal.as_ref().map_or(libc::STDOUT_FILENO, |f| f.as_raw_fd())
    }

    /// Waits up to `timeout` milliseconds (-1: no limit) for stdout to take more, or to
    /// fail, which the next write reports. False if it did neither.
    fn writable(&self, timeout: i32) -> bool {
        let mut p = libc::pollfd { fd: self.fd(), events: libc::POLLOUT, revents: 0 };
        loop {
            // SAFETY: one pollfd of this thread's
            let n = unsafe { libc::poll(&mut p, 1, timeout) };
            if n >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return n != 0;
            }
        }
    }

    /// Whether stdout takes more now.
    fn can_write(&self) -> bool {
        self.writable(0)
    }

    /// One write of `data`. A socket is told not to wait for this one call, and a pipe
    /// is made non-blocking for this one call, as whoever shares it expects it to block.
    /// A terminal is written through its own non-blocking description, and a file takes
    /// everything. (A terminal that could not be opened again is written as it is: a
    /// write may then wait, as it did before, and the server is not told.)
    fn write_now(&self, data: &[u8]) -> std::io::Result<usize> {
        let fd = self.fd();
        // SAFETY: `data`'s pointer and length, and the descriptor's flags
        let (n, error) = unsafe {
            let flags = if self.kind == libc::S_IFIFO { libc::fcntl(fd, libc::F_GETFL) } else { -1 };
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
            let n = if self.kind == libc::S_IFSOCK {
                libc::send(fd, data.as_ptr().cast(), data.len(), libc::MSG_DONTWAIT)
            } else {
                libc::write(fd, data.as_ptr().cast(), data.len())
            };
            let error = std::io::Error::last_os_error();
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFL, flags);
            }
            (n, error)
        };
        if n >= 0 { Ok(n as usize) } else { Err(error) }
    }

    /// tmux's write event (libevent's, for control_write_callback): waits for stdout to
    /// take more, then writes what of `data` (the write buffer, which may be empty) it
    /// takes, and returns how much that is (all of it for a stdout that is gone: it takes
    /// nothing more, and what is left is dropped as it comes, so the client can still
    /// leave). While stdout takes nothing, the server hears through `state` how much is in
    /// the buffer (C_STDOUT), which decides whether tmux would read the client's panes
    /// (control_pane_offset).
    fn write(&mut self, data: &[u8], mut state: impl FnMut(u8)) -> usize {
        if !self.writable(0) && !self.writable(CONTROL_STALL_GRACE_MS) {
            state(if data.len() >= CONTROL_BUFFER_LOW { STDOUT_FULL } else { STDOUT_STUCK });
            self.writable(-1);
            state(STDOUT_WRITING);
        }
        if data.is_empty() {
            return 0;
        }
        let written = match self.crlf.take() {
            Some(mut crlf) => {
                let n = crlf.write(data, |d| self.write_now(d));
                self.crlf = Some(crlf);
                n
            }
            None => self.write_now(data),
        };
        match written {
            Ok(n) => n,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock) => 0,
            Err(_) => data.len(),
        }
    }
}

/// The "\r\n" a terminal without ONLCR needs, written a part at a time.
#[cfg(any(unix, test))]
#[derive(Default)]
struct Crlf {
    /// The '\r' of the '\n' the next data starts with is written: only the '\n' is owed.
    owed: bool,
    translated: Vec<u8>,
}

#[cfg(any(unix, test))]
impl Crlf {
    /// One write of `data` with "\r\n" for each '\n', through `write`. Returns how many
    /// bytes of `data` were taken: a '\n' is once its '\n' is written. What is not taken
    /// is to be given again, from there, in the next call.
    fn write(&mut self, data: &[u8], write: impl FnOnce(&[u8]) -> std::io::Result<usize>) -> std::io::Result<usize> {
        self.translated.clear();
        add_crs(data, self.owed, &mut self.translated);
        let mut left = write(&self.translated)?;
        let mut taken = 0;
        for &b in data {
            let len = if b == b'\n' && !(taken == 0 && self.owed) { 2 } else { 1 };
            if left < len {
                break;
            }
            left -= len;
            taken += 1;
        }
        // (one byte over: the '\r' of the next, a '\n')
        self.owed = left == 1 || (taken == 0 && self.owed);
        Ok(taken)
    }
}

/// Appends `data` to `out` with a '\r' before each '\n', but not before the first byte
/// when `owed` says it has one.
fn add_crs(data: &[u8], owed: bool, out: &mut Vec<u8>) {
    for (i, &b) in data.iter().enumerate() {
        if b == b'\n' && !(i == 0 && owed) {
            out.push(b'\r');
        }
        out.push(b);
    }
}

/// stdout or stderr as the main thread writes them: with the '\r' a -CC terminal needs
/// from the client. (The control output thread has written all of its own by then.)
struct TermOut<W> {
    out: W,
    crlf: bool,
}

impl<W: Write> TermOut<W> {
    /// `fd`: 1 for stdout, 2 for stderr.
    fn new(out: W, fd: i32) -> TermOut<W> {
        #[cfg(unix)]
        let crlf = term::control_tty::crlf(fd);
        #[cfg(not(unix))]
        let crlf = {
            let _ = fd;
            false
        };
        TermOut { out, crlf }
    }
}

impl<W: Write> Write for TermOut<W> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if !self.crlf {
            return self.out.write(data);
        }
        let mut translated = Vec::with_capacity(data.len() + 16);
        add_crs(data, false, &mut translated);
        self.out.write_all(&translated)?;
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// The terminal `fd` is, opened again, non-blocking; None if it is not one or cannot be.
#[cfg(unix)]
fn reopen_terminal(fd: std::os::fd::RawFd) -> Option<std::fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    let mut name = [0u8; 1024];
    // SAFETY: ttyname_r writes at most the length given, NUL included
    if unsafe { libc::isatty(fd) != 1 || libc::ttyname_r(fd, name.as_mut_ptr().cast(), name.len()) != 0 } {
        return None;
    }
    let path = std::ffi::CStr::from_bytes_until_nul(&name).ok()?;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(std::ffi::OsStr::from_bytes(path.to_bytes()))
        .ok()?;
    // the same terminal, not one that has taken its name
    // SAFETY: fstat fills the structs
    let same = unsafe {
        let (mut a, mut b): (libc::stat, libc::stat) = (std::mem::zeroed(), std::mem::zeroed());
        libc::fstat(fd, &mut a) == 0 && libc::fstat(file.as_raw_fd(), &mut b) == 0 && a.st_rdev == b.st_rdev
    };
    same.then_some(file)
}

/// Windows: stdout is written to the end (there is no tmux to follow, and no telling how
/// much a console or pipe has taken); the server holds the panes by what is not written.
#[cfg(not(unix))]
struct ControlStdout {
    text: ControlText,
}

#[cfg(not(unix))]
impl ControlStdout {
    fn new() -> ControlStdout {
        ControlStdout { text: ControlText::new() }
    }

    /// (a write waits to its end)
    fn can_write(&self) -> bool {
        true
    }

    fn write(&mut self, data: &[u8], _state: impl FnMut(u8)) -> usize {
        let mut stdout = std::io::stdout().lock();
        // a stdout that is gone takes nothing more: what is left is dropped as it comes,
        // so the client can still leave
        let _ = stdout.write_all(&self.text.bytes(data)).and_then(|_| stdout.flush());
        data.len()
    }
}

/// `data` as text a Windows console takes: what is not UTF-8 becomes U+FFFD, and a
/// character cut off at the end waits in `tail` for the rest.
#[cfg(any(windows, test))]
fn console_text(tail: &mut Vec<u8>, data: &[u8]) -> String {
    tail.extend_from_slice(data);
    let mut out = String::with_capacity(tail.len());
    let mut rest = 0;
    let mut chunks = tail.utf8_chunks().peekable();
    while let Some(c) = chunks.next() {
        out.push_str(c.valid());
        if c.invalid().is_empty() {
        } else if chunks.peek().is_none() && std::str::from_utf8(c.invalid()).is_err_and(|e| e.error_len().is_none()) {
            rest = c.invalid().len();
        } else {
            out.push(char::REPLACEMENT_CHARACTER);
        }
    }
    tail.drain(..tail.len() - rest);
    out
}

/// What a control client writes to stdout: the server's bytes as they are (pane output
/// need not be UTF-8), except to a Windows console, where Rust's stdout fails on bytes
/// that are not.
struct ControlText {
    #[cfg(windows)]
    console: Option<Vec<u8>>,
}

impl ControlText {
    fn new() -> ControlText {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Console::{GetConsoleMode, GetStdHandle, STD_OUTPUT_HANDLE};
            let mut mode = 0;
            // SAFETY: a query of this process's own standard output handle.
            let console = unsafe { GetConsoleMode(GetStdHandle(STD_OUTPUT_HANDLE), &mut mode) } != 0;
            ControlText { console: console.then(Vec::new) }
        }
        #[cfg(not(windows))]
        ControlText {}
    }

    fn bytes<'a>(&mut self, data: &'a [u8]) -> std::borrow::Cow<'a, [u8]> {
        #[cfg(windows)]
        if let Some(tail) = &mut self.console {
            return console_text(tail, data).into_bytes().into();
        }
        data.into()
    }
}

#[derive(Default)]
struct ControlQueue {
    /// Frames to write, whether each is S_OUTPUT (counted by C_ACK), and how much of it
    /// is written.
    frames: std::collections::VecDeque<(Vec<u8>, bool, usize)>,
    /// Bytes queued or being written.
    bytes: usize,
    /// S_OUTPUT payload bytes written to stdout or dropped (C_ACK).
    done: u64,
    /// The thread is writing what it took from `frames`.
    busy: bool,
}

/// Control mode with a server that knows CAP_CONTROL_ACK: the connection is read on,
/// whatever stdout takes, and a thread writes the output to stdout. tmux's server
/// writes to the client's stdout itself and keeps what it cannot write yet; here the
/// client keeps it and tells the server how much it has written, so the server can
/// apply tmux's rules (control_check_age) to it.
struct ControlOut {
    queue: Mutex<ControlQueue>,
    changed: std::sync::Condvar,
}

impl ControlOut {
    /// Starts the thread that writes to stdout; `done` S_OUTPUT bytes were written
    /// before, as they were read. It acknowledges with `post`.
    fn start(done: u64, post: impl Fn(u8, &[u8]) -> bool + Send + 'static) -> Arc<ControlOut> {
        let out = Arc::new(ControlOut { queue: Mutex::new(ControlQueue { done, ..Default::default() }), changed: std::sync::Condvar::new() });
        let writer = out.clone();
        post(C_ACK, &done.to_le_bytes());
        thread::spawn(move || {
            // tmux's write buffer (control.c's write_event), and for each part of it,
            // in order, its length and whether it is S_OUTPUT
            let mut buf = Vec::new();
            let mut parts: std::collections::VecDeque<(usize, bool)> = Default::default();
            let mut stdout = ControlStdout::new();
            // S_OUTPUT bytes written and not yet acknowledged, and bytes written since
            // the last acknowledgement
            let (mut counted, mut unacked) = (0, 0);
            // stdout has refused output and taken some again, and what is queued has not
            // all been written since: a reader that is behind
            let mut behind = false;
            loop {
                if buf.is_empty() {
                    let mut q = writer.queue.lock().unwrap();
                    while q.frames.is_empty() {
                        q = writer.changed.wait(q).unwrap();
                    }
                    q.busy = true;
                }
                let n = stdout.write(&buf, |state| {
                    behind |= state == STDOUT_WRITING;
                    post(C_STDOUT, &[state]);
                });
                buf.drain(..n);
                // control_write_callback, after a write: filled from what is queued now.
                // What comes later is moved in only once stdout takes more, so an empty
                // buffer stays empty while it takes nothing. tmux has little pending
                // then unless its reader is behind (a block is one read of at most 4095
                // bytes, written before the next), but a chunk from a pane's reader here
                // is several of those: so a client that is not behind is filled only
                // while stdout still takes more
                if buf.len() <= CONTROL_BUFFER_LOW && (behind || stdout.can_write()) {
                    let mut q = writer.queue.lock().unwrap();
                    while buf.len() < CONTROL_WRITE_BATCH {
                        let Some((frame, output, start)) = q.frames.front_mut() else { break };
                        let take = (frame.len() - *start).min(CONTROL_WRITE_BATCH - buf.len());
                        buf.extend_from_slice(&frame[*start..*start + take]);
                        parts.push_back((take, *output));
                        *start += take;
                        if *start == frame.len() {
                            q.frames.pop_front();
                        }
                    }
                    behind &= !buf.is_empty();
                }
                // (what is written comes first in `parts`)
                let mut left = n;
                while left > 0 {
                    let Some((len, output)) = parts.front_mut() else { break };
                    let take = left.min(*len);
                    if *output {
                        counted += take as u64;
                    }
                    *len -= take;
                    left -= take;
                    if *len == 0 {
                        parts.pop_front();
                    }
                }
                unacked += n;
                // acknowledged once a buffer's worth has gone, and before waiting
                if unacked >= CONTROL_WRITE_BATCH || buf.is_empty() || (unacked > 0 && !stdout.can_write()) {
                    let done = {
                        let mut q = writer.queue.lock().unwrap();
                        q.done += std::mem::take(&mut counted);
                        q.bytes -= std::mem::take(&mut unacked);
                        q.busy = !buf.is_empty();
                        writer.changed.notify_all();
                        q.done
                    };
                    post(C_ACK, &done.to_le_bytes());
                }
            }
        });
        out
    }

    /// Queues a frame's payload (`output`: S_OUTPUT), waiting while the queue is full.
    fn push(&self, data: Vec<u8>, output: bool) {
        let mut q = self.queue.lock().unwrap();
        while q.bytes > 0 && q.bytes + data.len() > CONTROL_QUEUE_LIMIT {
            q = self.changed.wait(q).unwrap();
        }
        q.bytes += data.len();
        q.frames.push_back((data, output, 0));
        self.changed.notify_all();
    }

    /// S_DISCARD: drops what is queued (what is being written is still written).
    fn discard(&self) {
        let mut q = self.queue.lock().unwrap();
        let q = &mut *q;
        for (frame, output, start) in q.frames.drain(..) {
            if output {
                q.done += (frame.len() - start) as u64;
            }
            q.bytes -= frame.len() - start;
        }
        self.changed.notify_all();
    }

    /// Waits until everything queued has been written.
    fn drain(&self) {
        let mut q = self.queue.lock().unwrap();
        while !q.frames.is_empty() || q.busy {
            q = self.changed.wait(q).unwrap();
        }
    }
}

pub struct Global {
    pub config: Option<String>,
    pub no_start: bool,
    /// -C (1) / -CC (2): control mode
    pub control: u8,
    /// -T: extra terminal features ("RGB,sync,...")
    pub features: String,
    /// -u: the terminal is UTF-8 whatever the locale says
    pub utf8: bool,
}

fn spawn_server(config: Option<&str>) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    // Preserve source-file's ~/ form. A relative path stays as given (errors and
    // #{config_files} show it so); the server reads it relative to our cwd.
    let config = config.map(|path| {
        if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
            crate::server::procinfo::home_dir().map(|home| std::path::PathBuf::from(home).join(rest).to_string_lossy().into_owned()).unwrap_or_else(|| path.into())
        } else { path.to_string() }
    });
    let config = config.as_deref();
    let exe = std::env::current_exe()?;
    // the configuration's spawns start in the client's directory (cfg_client's cwd)
    let cwd = std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let make = || {
        let mut c = Command::new(&exe);
        c.arg("__server").arg("-c").arg(&cwd);
        if let Some(f) = config {
            c.arg(f);
        }
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).env_remove("PWSH_TMUX").env_remove("PWSH_TMUX_PANE").env_remove(OUTPUT_COPY);
        // Don't pin the client's cwd for the server's lifetime.
        let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        if let Some(h) = std::env::var_os(home) {
            c.current_dir(h);
        }
        c
    };
    #[cfg(windows)]
    {
        let _ = make;
        win_spawn_detached(&exe, config, &cwd)
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let mut c = make();
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        c.spawn().map(drop)
    }
}

/// One argument quoted for CommandLineToArgvW: backslashes are doubled before a quote
/// and at the end (a cwd of `C:\\` must not escape the closing quote).
#[cfg_attr(not(windows), allow(dead_code))]
fn win_quote(s: &str) -> String {
    let mut out = String::from("\"");
    let mut slashes = 0;
    for ch in s.chars() {
        match ch {
            '\\' => {
                slashes += 1;
                continue;
            }
            '"' => out.push_str(&"\\".repeat(slashes * 2 + 1)),
            _ => out.push_str(&"\\".repeat(slashes)),
        }
        slashes = 0;
        out.push(ch);
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

/// Starts the server with CreateProcessW directly: std's Command always enables handle
/// inheritance, which leaks whatever inheritable handles the client got from its parent
/// (e.g. sshd's session pipes, keeping `ssh host pwsh-tmux new -d` from ever returning).
#[cfg(windows)]
fn win_spawn_detached(exe: &std::path::Path, config: Option<&str>, cwd: &str) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_UNICODE_ENVIRONMENT, DETACHED_PROCESS, PROCESS_INFORMATION, STARTUPINFOW,
    };
    let quote = win_quote;
    let mut cmdline = format!("{} __server -c {}", quote(&exe.to_string_lossy()), quote(cwd));
    if let Some(f) = config {
        cmdline.push(' ');
        cmdline.push_str(&quote(f));
    }
    let mut cmdline: Vec<u16> = cmdline.encode_utf16().chain(std::iter::once(0)).collect();
    // environment block without our nesting markers
    let mut env: Vec<u16> = Vec::new();
    for (k, v) in std::env::vars_os() {
        if k == "PWSH_TMUX" || k == "PWSH_TMUX_PANE" || k == OUTPUT_COPY {
            continue;
        }
        env.extend(k.encode_wide());
        env.push('=' as u16);
        env.extend(v.encode_wide());
        env.push(0);
    }
    env.push(0);
    let home: Option<Vec<u16>> = std::env::var_os("USERPROFILE").map(|h| h.encode_wide().chain(std::iter::once(0)).collect());
    let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_UNICODE_ENVIRONMENT;
    // Breaking away from the job keeps the server alive when e.g. an SSH
    // session's job object is closed; not every job allows it.
    for flags in [base | CREATE_BREAKAWAY_FROM_JOB, base] {
        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            CreateProcessW(
                std::ptr::null(),
                cmdline.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0, // bInheritHandles = FALSE
                flags,
                env.as_ptr().cast(),
                home.as_ref().map_or(std::ptr::null(), |h| h.as_ptr()),
                &si,
                &mut pi,
            )
        };
        if ok != 0 {
            unsafe {
                CloseHandle(pi.hProcess);
                CloseHandle(pi.hThread);
            }
            return Ok(());
        }
    }
    Err(std::io::Error::last_os_error())
}

fn connect(autostart: bool, config: Option<&str>) -> Result<Stream, String> {
    match ipc::connect() {
        Ok(s) => return Ok(s),
        // client_main: a refused connection is "no server running"; tmux leaves the socket
        // when its server exits but this server removes it, so a missing one is the same
        Err(e) if !autostart && matches!(e.kind(), std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound) => {
            return Err(format!("no server running on {}", ipc::describe()))
        }
        Err(e) if !autostart => return Err(format!("error connecting to {} ({})", ipc::describe(), crate::server::strerror(&e))),
        Err(_) => {}
    }
    spawn_server(config).map_err(|e| format!("failed to start server: {e}"))?;
    // Try at once, then every 1-2 ms while the server loads its config: it listens a
    // few ms after it starts, and a longer wait (this used to back off to 50 ms) is
    // added to every command that starts a server. A failed attempt costs a socket and
    // a connect. By time: a connect attempt can wait for a busy Windows pipe.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut delay = Duration::from_millis(1);
    loop {
        if let Ok(s) = ipc::connect() {
            return Ok(s);
        }
        if std::time::Instant::now() >= deadline {
            return Err("server did not start".into());
        }
        thread::sleep(delay);
        delay = (delay * 2).min(Duration::from_millis(2));
    }
}

/// After kill-server: waits (bounded) until the server has closed the connection, which
/// on Windows it does by exiting.
fn wait_closed(stream: &Arc<Stream>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let stream = stream.clone();
    thread::spawn(move || {
        while read_frame(&mut &*stream).is_ok() {}
        let _ = tx.send(());
    });
    let _ = rx.recv_timeout(Duration::from_secs(10));
}

/// An S_EXIT payload: the message, then (after a NUL) the exit status, which is 0
/// when it is missing (client_dispatch_exit_message).
fn split_exit(p: &[u8]) -> (&[u8], i32) {
    match p.iter().rposition(|b| *b == 0) {
        Some(i) => (&p[..i], std::str::from_utf8(&p[i + 1..]).ok().and_then(|c| c.parse().ok()).unwrap_or(0)),
        None => (p, 0),
    }
}

/// How the attached client takes its terminal and gives it back (tty_start_tty and
/// tty_stop_tty), from S_ATTACHED.
#[derive(Debug, PartialEq, Eq)]
struct Screen {
    /// clear-on-attach: the alternate screen, else the normal one
    alternate: bool,
    smcup: Vec<u8>,
    rmcup: Vec<u8>,
    clear: Vec<u8>,
    /// The server gave the terminal's own sequences (CAP_ATTACH_CLEAR), so the clear is
    /// written as tmux writes it on the alternate screen: after smcup when the client
    /// comes back from a suspend or shell, and before rmcup.
    own: bool,
    /// The terminal's E3 (clear the scrollback), which server_lock_client writes after smcup
    /// and clear; none when the server did not give it (S_SCREEN).
    e3: Vec<u8>,
}

impl Default for Screen {
    fn default() -> Self {
        Screen { alternate: true, smcup: USUAL_SMCUP.into(), rmcup: USUAL_RMCUP.into(), clear: USUAL_CLEAR.into(), own: false, e3: Vec::new() }
    }
}

impl Screen {
    /// An S_ATTACHED payload: "\0smcup\0rmcup\0clear" or "no-clear\0clear" from a server
    /// that knows CAP_ATTACH_CLEAR, written as they are (an empty one is none: vt100 has
    /// no smcup); from an older one "no-clear", "\0smcup\0rmcup", or anything else, with
    /// the usual sequences for what it does not give.
    fn from_attached(payload: &[u8]) -> Screen {
        let mut s = Screen::default();
        if let Some(rest) = payload.strip_prefix(b"no-clear") {
            s.alternate = false;
            if let Some(clear) = rest.strip_prefix(b"\0") {
                (s.clear, s.own) = (clear.to_vec(), true);
            }
            return s;
        }
        let Some(rest) = payload.strip_prefix(b"\0") else { return s };
        match rest.splitn(3, |b| *b == 0).collect::<Vec<_>>()[..] {
            [smcup, rmcup, clear] => {
                (s.smcup, s.rmcup, s.clear, s.own) = (smcup.to_vec(), rmcup.to_vec(), clear.to_vec(), true);
            }
            [smcup, rmcup] if !smcup.is_empty() && !rmcup.is_empty() => (s.smcup, s.rmcup) = (smcup.to_vec(), rmcup.to_vec()),
            _ => {}
        }
        s
    }

    /// S_SCREEN: "on" or "off", then the terminal's smcup, rmcup, clear and E3, as they are.
    /// What tmux does when it starts and stops the tty follows clear-on-attach as it is then.
    fn from_screen(payload: &[u8]) -> Option<Screen> {
        let parts: Vec<&[u8]> = payload.split(|b| *b == 0).collect();
        let [mode, smcup, rmcup, clear, e3] = parts[..] else { return None };
        let alternate = match mode { b"on" => true, b"off" => false, _ => return None };
        Some(Screen { alternate, smcup: smcup.to_vec(), rmcup: rmcup.to_vec(), clear: clear.to_vec(), own: true, e3: e3.to_vec() })
    }

    /// server_lock_client after tty_stop_tty: smcup, clear and E3, whatever clear-on-attach
    /// says, so the lock command runs on the alternate screen (server-fn.c:211-214).
    fn lock(&self, out: &mut impl Write) {
        for s in [&self.smcup, &self.clear, &self.e3] {
            let _ = out.write_all(s);
        }
        let _ = out.flush();
    }

    /// tty_start_tty with clear-on-attach on: smcup, then clear (tty.c:357-359).
    fn start(&self, out: &mut impl Write) {
        let _ = out.write_all(&self.smcup);
        let _ = out.write_all(&self.clear);
    }

    /// tty_start_tty again after a suspend or a shell: the alternate screen (and the
    /// terminal's clear) when clear-on-attach is on.
    fn resume(&self, out: &mut impl Write) {
        if self.alternate {
            let _ = out.write_all(&self.smcup);
            if self.own {
                let _ = out.write_all(&self.clear);
            }
        }
    }

    /// tty_stop_tty: sgr0, cnorm, rmkx, clear (when clear-on-attach is on, tty.c:487-488),
    /// the modes off, then rmcup, or clear when clear-on-attach is off (tty.c:512-515),
    /// and mode 2031 off.
    fn stop(&self, out: &mut impl Write) {
        let _ = out.write_all(b"\x1b[0m\x1b[?25h\x1b[?1l\x1b>");
        if self.alternate && self.own {
            let _ = out.write_all(&self.clear);
        }
        let _ = out.write_all(b"\x1b[?2004l\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1004l\x1b[>4m");
        let _ = out.write_all(if self.alternate { &self.rmcup } else { &self.clear });
        let _ = out.write_all(b"\x1b[?2031l");
        let _ = out.flush();
    }
}

/// tty_stop_tty: the terminal's modes come back and the screen is left as it was. tmux
/// restores the termios first (tty.c:479), which does not change what the sequences
/// do. A Windows console turns VT processing off with its old mode, so there the
/// sequences go first; written after it, conhost would print them as text.
fn leave_terminal(raw: &mut Option<term::RawMode>, screen: &Screen, out: &mut impl Write) {
    if cfg!(windows) {
        screen.stop(out);
        drop(raw.take());
    } else {
        drop(raw.take());
        screen.stop(out);
    }
}

/// The line a client prints as it leaves the terminal. With clear-on-attach off it stays
/// on the alternate screen, where Windows Terminal can keep the newline mode the client
/// had set (DISABLE_NEWLINE_AUTO_RETURN) for a moment: the carriage return is written
/// there, so the next line starts at the left as on Unix.
fn exit_line(text: &str) {
    if cfg!(windows) {
        print!("{text}\r\n");
        let _ = std::io::stdout().flush();
    } else {
        println!("{text}");
    }
}

/// control_wait_exit: waits for an empty line or the end of the input. `ends` hears of
/// them from the thread that reads the input; without one the input is read here. An
/// empty line read before this was called went to the server, as tmux's server reads
/// a control client's input until it exits.
fn control_wait_exit(ends: Option<std::sync::mpsc::Receiver<()>>) {
    match ends {
        Some(ends) => {
            while ends.try_recv().is_ok() {}
            let _ = ends.recv();
        }
        None => {
            use std::io::BufRead;
            let _ = std::io::stdin().lock().lines().find(|l| l.as_ref().is_ok_and(String::is_empty) || l.is_err());
        }
    }
}

fn is_tty() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// A native Windows console supports VT even when a launcher inherited TERM=dumb.
/// Preserve explicit terminal names and non-console clients (including Unix).
/// CLIENT_UTF8: -u, running inside tmux, or a UTF-8 locale (LC_ALL, then LC_CTYPE, then LANG).
/// Windows consoles are driven in UTF-8.
fn client_utf8(flag: bool) -> bool {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let inside = std::env::var_os("TMUX").is_some() || var("PWSH_TMUX").is_some();
    let locale = var("LC_ALL").or_else(|| var("LC_CTYPE")).or_else(|| var("LANG")).unwrap_or_default().to_ascii_uppercase();
    flag || cfg!(windows) || inside || locale.contains("UTF-8") || locale.contains("UTF8")
}

fn terminal_name(term: String, windows_console: bool) -> String {
    if windows_console && term == "dumb" { String::new() } else { term }
}

fn prepare_stdin_buffers(args: &mut [String], input: &mut impl Read) -> std::io::Result<()> {
    let mut start = 0;
    for index in 0..args.len() {
        // command boundaries as split_commands finds them: ";" alone, or "x;" (not "x\;")
        let separate = args[index] == ";";
        let suffixed = !separate && args[index].ends_with(';') && !args[index].ends_with("\\;");
        if !separate && !suffixed && index + 1 != args.len() { continue; }
        let end = if separate { index } else { index + 1 };
        if end > start + 1 && matches!(args[start].as_str(), "load-buffer" | "loadb") {
            let last = end - 1;
            let path = if suffixed { &args[last][..args[last].len() - 1] } else { &args[last] };
            if path == "-" {
                let mut data = Vec::new();
                input.take(MAX_STDIN_BUFFER as u64 + 1).read_to_end(&mut data)?;
                if data.len() > MAX_STDIN_BUFFER { return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "stdin buffer exceeds command frame limit")); }
                let separator = if suffixed { ";" } else { "" };
                args[last] = encode_stdin_buffer(&data) + separator;
            }
        }
        // source-file - or /dev/stdin: file_read asks the command-line client for the
        // file, so it is this client's stdin (its name goes after a \x01)
        if end > start + 1 && matches!(args[start].as_str(), "source-file" | "source") {
            let mut options = true;
            let mut i = start + 1;
            while i < end {
                let suffix = if i + 1 == end && suffixed { ";" } else { "" };
                let word = args[i][..args[i].len() - suffix.len()].to_string();
                if options && word == "--" {
                    options = false;
                } else if options && word.len() > 1 && word.starts_with('-') {
                    // -t takes a value (the rest of the word or the next one)
                    if word.ends_with('t') && !word[1..word.len() - 1].contains('t') {
                        i += 1;
                    }
                } else {
                    options = false;
                    if word == "-" || word == "/dev/stdin" {
                        let mut data = Vec::new();
                        input.take(MAX_STDIN_BUFFER as u64 + 1).read_to_end(&mut data)?;
                        if data.len() > MAX_STDIN_BUFFER { return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "stdin buffer exceeds command frame limit")); }
                        args[i] = format!("{}\x01{word}{suffix}", encode_stdin_buffer(&data));
                    }
                }
                i += 1;
            }
        }
        start = index + 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_text_keeps_a_split_character_for_the_next_write() {
        let mut tail = Vec::new();
        let han = "한".as_bytes();
        assert_eq!(super::console_text(&mut tail, &[b'a', han[0], han[1]]), "a");
        assert_eq!(super::console_text(&mut tail, &[han[2], b'b', 0xff, b'c']), "한b\u{fffd}c");
        assert_eq!(super::console_text(&mut tail, &[0xed, b'd']), "\u{fffd}d");
        assert!(tail.is_empty());
    }

    #[test]
    fn crlf_keeps_count_wherever_a_write_is_cut() {
        let data: &[u8] = b"\n\nab\ncd\r\n\n\n\nefg\n";
        let mut expect = Vec::new();
        add_crs(data, false, &mut expect);
        // `offered`: how much of what is left each call is given (the buffer is refilled
        // between writes); `room`: what each write takes, then everything
        let run = |offered: usize, room: &[usize]| {
            let mut crlf = Crlf::default();
            let (mut got, mut done, mut calls) = (Vec::new(), 0, 0);
            while done < data.len() {
                let limit = room.get(calls).copied().unwrap_or(usize::MAX);
                calls += 1;
                let end = data.len().min(done + offered);
                let taken = crlf
                    .write(&data[done..end], |d| {
                        let n = d.len().min(limit);
                        got.extend_from_slice(&d[..n]);
                        Ok(n)
                    })
                    .unwrap();
                done += taken;
                // only a '\n' can be half written, and it is the next to be given
                assert!(!crlf.owed || (data[done] == b'\n' && got.ends_with(b"\r")), "{offered} {room:?}");
                // a write that would block leaves what is owed as it is
                let owed = crlf.owed;
                if done < data.len() {
                    assert!(crlf.write(&data[done..], |_| Err(std::io::ErrorKind::WouldBlock.into())).is_err());
                    assert_eq!(crlf.owed, owed);
                }
            }
            assert_eq!(done, data.len());
            assert_eq!(got, expect, "{offered} {room:?}");
        };
        for offered in 1..=data.len() {
            for first in 0..=expect.len() {
                run(offered, &[first]);
                for second in 0..4 {
                    run(offered, &[first, second, 0, 1, 1]);
                }
            }
            for each in 1..5 {
                run(offered, &[each; 64]);
            }
        }
    }

    #[test]
    fn term_out_adds_the_carriage_returns_only_when_asked() {
        for (crlf, expect) in [(true, &b"a\r\nb\r\n"[..]), (false, b"a\nb\n")] {
            let mut out = TermOut { out: Vec::new(), crlf };
            out.write_all(b"a\nb\n").unwrap();
            assert_eq!(out.out, expect);
        }
    }

    #[test]
    fn win_quote_survives_command_line_parsing() {
        assert_eq!(win_quote(r"C:\Users\a b"), r#""C:\Users\a b""#);
        assert_eq!(win_quote(r"C:\"), r#""C:\\""#);
        assert_eq!(win_quote(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(win_quote(""), r#""""#);
    }

    #[test]
    fn screen_follows_clear_on_attach_at_detach_and_lock_enters_alternate_screen() {
        let written = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut out = Vec::new();
            f(&mut out);
            String::from_utf8(out).unwrap()
        };
        // attached with clear-on-attach on, then set off: tty_stop_tty (tty.c:512-515) clears
        // and leaves the alternate screen alone
        let on = Screen::from_attached(b"\0S\0R\0C");
        let off = Screen::from_screen(b"off\0S\0R\0C\0E").unwrap();
        assert!(written(&|o| on.stop(o)).ends_with("R\x1b[?2031l"));
        assert!(written(&|o| off.stop(o)).ends_with("C\x1b[?2031l") && !written(&|o| off.stop(o)).contains('R'));
        // attached with it off, then on: smcup and rmcup are the terminal's own
        let on = Screen::from_screen(b"on\0S\0R\0C\0E").unwrap();
        assert_eq!(written(&|o| on.resume(o)), "SC");
        assert!(written(&|o| on.stop(o)).contains("C\x1b[?2004l") && written(&|o| on.stop(o)).ends_with("R\x1b[?2031l"));
        assert_eq!(Screen::from_screen(b"on\0S\0R\0C"), None);
        assert_eq!(Screen::from_screen(b"maybe\0S\0R\0C\0E"), None);
        // server_lock_client (server-fn.c:211-214): smcup, clear and E3 whatever the option says
        assert_eq!(written(&|o| off.lock(o)), "SCE");
        assert_eq!(written(&|o| on.lock(o)), "SCE");
    }

    #[test]
    fn attached_payload_gives_terminfo_sequences() {
        let screen = |alternate: bool, smcup: &str, rmcup: &str, clear: &str, own: bool| Screen { alternate, smcup: smcup.into(), rmcup: rmcup.into(), clear: clear.into(), own, e3: Vec::new() };
        let usual = Screen::default();
        assert_eq!(usual, screen(true, "\x1b[?1049h", "\x1b[?1049l", "\x1b[H\x1b[2J", false));
        // from an older server, or to a terminal without terminfo: the usual ones
        assert_eq!(Screen::from_attached(b""), usual);
        assert_eq!(Screen::from_attached(b"no-clear"), Screen { alternate: false, ..Screen::default() });
        assert_eq!(Screen::from_attached(b"\0a\0b"), screen(true, "a", "b", "\x1b[H\x1b[2J", false));
        assert_eq!(Screen::from_attached(b"\0a\0"), usual);
        // the terminal's own, as they are: vt100 has no smcup or rmcup
        assert_eq!(Screen::from_attached(b"\0a\0b\0\x1b[H\x1b[J"), screen(true, "a", "b", "\x1b[H\x1b[J", true));
        assert_eq!(Screen::from_attached(b"\0\0\0\x1b[H\x1b[J"), screen(true, "", "", "\x1b[H\x1b[J", true));
        assert_eq!(Screen::from_attached(b"\0a\0b\0"), screen(true, "a", "b", "", true));
        assert_eq!(Screen::from_attached(b"no-clear\0\x1b[H\x1b[J"), screen(false, "\x1b[?1049h", "\x1b[?1049l", "\x1b[H\x1b[J", true));

        let written = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut out = Vec::new();
            f(&mut out);
            String::from_utf8(out).unwrap()
        };
        // tty_start_tty and tty_stop_tty for vt100: no smcup or rmcup, clears on both
        let vt100 = Screen::from_attached(b"\0\0\0\x1b[H\x1b[J");
        assert_eq!(written(&|o| vt100.start(o)), "\x1b[H\x1b[J");
        assert_eq!(written(&|o| vt100.resume(o)), "\x1b[H\x1b[J");
        let stop = written(&|o| vt100.stop(o));
        assert!(stop.starts_with("\x1b[0m\x1b[?25h\x1b[?1l\x1b>\x1b[H\x1b[J\x1b[?2004l") && stop.ends_with("\x1b[>4m\x1b[?2031l"), "{stop:?}");
        // the usual ones keep what the client always wrote
        assert_eq!(written(&|o| usual.start(o)), "\x1b[?1049h\x1b[H\x1b[2J");
        assert_eq!(written(&|o| usual.resume(o)), "\x1b[?1049h");
        assert_eq!(
            written(&|o| usual.stop(o)),
            "\x1b[0m\x1b[?25h\x1b[?1l\x1b>\x1b[?2004l\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1004l\x1b[>4m\x1b[?1049l\x1b[?2031l"
        );
        let off = Screen::from_attached(b"no-clear\0\x1b[H\x1b[J");
        assert_eq!(written(&|o| off.resume(o)), "");
        assert!(written(&|o| off.stop(o)).ends_with("\x1b[>4m\x1b[H\x1b[J\x1b[?2031l"));
    }

    #[test]
    fn buffered_reader_keeps_frames_and_sees_whole_output_frames() {
        let mut wire = frame(S_OUTPUT, b"one");
        wire.extend(frame(S_OUTPUT, b"two"));
        wire.extend(frame(S_REPLY, b"x"));
        wire.extend(frame(S_OUTPUT, b""));
        // a tiny buffer, so frames straddle reads
        let mut reader = BufReader::with_capacity(4, &wire[..]);
        let mut frames = Vec::new();
        while let Ok(f) = read_frame(&mut reader) {
            frames.push(f);
        }
        assert_eq!(frames, [(S_OUTPUT, b"one".to_vec()), (S_OUTPUT, b"two".to_vec()), (S_REPLY, b"x".to_vec()), (S_OUTPUT, Vec::new())]);

        assert!(output_frame_buffered(&frame(S_OUTPUT, b"abc")));
        assert!(output_frame_buffered(&frame(S_OUTPUT, b"")));
        let whole = frame(S_OUTPUT, b"abc");
        assert!(!output_frame_buffered(&whole[..whole.len() - 1]));
        assert!(!output_frame_buffered(&whole[..4]));
        assert!(!output_frame_buffered(&frame(S_REPLY, b"abc")));
        assert!(!output_frame_buffered(&[]));
    }

    #[test]
    fn exit_payload_carries_the_status_after_the_message() {
        assert_eq!(split_exit(b"[server exited]\x001"), (&b"[server exited]"[..], 1));
        assert_eq!(split_exit(b"[exited]\x000"), (&b"[exited]"[..], 0));
        assert_eq!(split_exit(b"\x003"), (&b""[..], 3));
        // from a server that sends the message alone
        assert_eq!(split_exit(b"[detached]"), (&b"[detached]"[..], 0));
    }

    #[test]
    fn native_windows_console_does_not_inherit_dumb_color_capabilities() {
        assert_eq!(terminal_name("dumb".into(), true), "");
        assert_eq!(terminal_name("xterm-256color".into(), true), "xterm-256color");
        assert_eq!(terminal_name("dumb".into(), false), "dumb");
        assert_eq!(terminal_name(String::new(), true), "");
    }

    #[test]
    fn stdin_data_stays_in_one_argument_in_compound_commands() {
        let data = b"buffer\0;\0set-option\0-g\0@injected\0yes\xff\\;";
        let mut argv = ["loadb", "-", ";", "display-message", "-p", "done"].map(String::from);
        prepare_stdin_buffers(&mut argv, &mut &data[..]).unwrap();
        let commands = crate::cmdparse::split_commands(&decode_args(&encode_args(&argv)));
        assert_eq!(commands.len(), 2);
        assert_eq!(decode_stdin_buffer(&commands[0][1]).unwrap(), data);
        assert_eq!(commands[1], ["display-message", "-p", "done"]);
    }

    #[test]
    fn stdin_loading_recognizes_command_boundaries_and_limits() {
        let mut argv = ["run-shell", "load-buffer", "-"].map(String::from);
        let mut input = std::io::Cursor::new(b"not consumed");
        prepare_stdin_buffers(&mut argv, &mut input).unwrap();
        assert_eq!(input.position(), 0);
        let mut argv = ["load-buffer", "-;", "load-buffer", "-"].map(String::from);
        prepare_stdin_buffers(&mut argv, &mut &b"data"[..]).unwrap();
        let commands = crate::cmdparse::split_commands(&argv);
        assert_eq!(decode_stdin_buffer(&commands[0][1]).unwrap(), b"data");
        assert!(decode_stdin_buffer(&commands[1][1]).unwrap().is_empty());
        let mut argv = ["load-buffer", "-"].map(String::from);
        assert!(prepare_stdin_buffers(&mut argv, &mut std::io::repeat(b'x')).is_err());
    }
}

pub fn main(mut args: Vec<String>, g: Global) -> i32 {
    let default_command = args.is_empty();
    let cmds = crate::cmdparse::split_commands(&args);
    // client_main: the server starts for a command list with any CMD_STARTSERVER command,
    // named however the parser resolves it (attach, a, new-s, ...)
    let starts = cmds.iter().any(|c| c.first().is_some_and(|n| crate::server::starts_server(n)));
    if let Err(error) = prepare_stdin_buffers(&mut args, &mut std::io::stdin().lock()) {
        eprintln!("cannot load buffer from stdin: {error}");
        return 1;
    }
    let command_payload = encode_args(&args);
    if command_payload.len() > MAX_CLIENT_FRAME {
        eprintln!("command frame too large (stdin data must fit after base64 encoding)");
        return 1;
    }
    let stream = match connect((starts || default_command) && !g.no_start, g.config.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            // tmux prints nothing and fails for e.g. has-session with no server
            eprintln!("{e}");
            return 1;
        }
    };
    let (cols, rows) = term::size();
    let mut ident = vec![
        cols.to_string(),
        rows.to_string(),
        if is_tty() { "1".into() } else { "0".into() },
        std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        terminal_name(std::env::var("TERM").unwrap_or_default(), cfg!(windows) && is_tty()),
        std::process::id().to_string(),
        std::env::var("PWSH_TMUX_PANE").ok().filter(|_| std::env::var_os("PWSH_TMUX").is_some()).unwrap_or_default(),
        g.control.to_string(),
        g.features.clone(),
        if client_utf8(g.utf8) { "1".into() } else { "0".into() },
        format!("{IDENTIFY_CAPS}{CAP_EXIT_STATUS},{CAP_ATTACH_CLEAR},{CAP_CONTROL_ACK}"),
    ];
    ident.extend(std::env::vars().map(|(k, v)| format!("{k}={v}")));
    let stream = Arc::new(stream);
    // client_signal: SIGHUP and SIGTERM end the client, however they came ignored (set
    // up after the server is started, which keeps what it inherited). Shutting the
    // connection ends the read below, which then leaves as tmux does; the server
    // detaches the client as it goes (tmux: MSG_EXITING). Declared after `stream`, so
    // dropped before it.
    #[cfg(unix)]
    let hangup = {
        let Stream::UdSocket(socket) = &*stream;
        term::on_hangup(socket.inner())
    };
    // a command client waiting in an extension command does not leave with tmux's 0
    #[cfg(unix)]
    if g.control == 0 && crate::ext::client_waits(&cmds) {
        hangup.exit_with_signal();
    }
    let write_lock = Arc::new(Mutex::new(()));
    let post = {
        let stream = stream.clone();
        let lock = write_lock.clone();
        move |kind: u8, payload: &[u8]| -> bool {
            let _g = lock.lock().unwrap();
            write_frame(&mut &*stream, kind, payload).is_ok()
        }
    };
    // client_main: -CC sets the terminal up once the server is there
    #[cfg(unix)]
    if g.control == 2 {
        if let Err(e) = term::control_tty::enter() {
            eprintln!("tcgetattr failed: {}", crate::server::strerror(&e));
            return 1;
        }
    }
    // A failed write is not yet a lost server: a server that refused the connection
    // (access, too many clients) writes its reply and closes it, maybe before these
    // writes. The loop below reads that reply, or prints "server exited unexpectedly" if
    // there is none.
    let _ = post(C_IDENTIFY, &encode_args(&ident)) && post(C_COMMAND, &command_payload);

    let mut raw: Option<term::RawMode> = None;
    // the server has attached this terminal client (client_attached: MSG_READY)
    #[cfg(unix)]
    let mut attached = false;
    let mut server_exiting = false;
    let mut control_started = false;
    // what the control client's input thread says: an empty line or the end of input
    let mut input_ends: Option<std::sync::mpsc::Receiver<()>> = None;
    // smcup, rmcup and clear: what the server found in the terminal's terminfo entry
    // (S_ATTACHED), else the usual ones. xterm's push and pop the window title as well.
    let mut screen = Screen::default();
    // Set while a lock command or a suspended shell owns the terminal.
    let paused = Arc::new(term::Pause::new());
    let mut size_watch: Option<term::SizeWatch> = None;
    let mut out = TermOut::new(std::io::stdout(), 1);
    // a copy of the terminal output for the tests: on Windows ConPTY re-renders what the
    // client writes and keeps some sequences (OSC 52 queries) from the terminal
    let mut output_copy = std::env::var_os(OUTPUT_COPY).and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
    // Only this loop reads the stream until it returns (wait_closed then only waits
    // for the end, so frames left in this buffer do not matter).
    let mut reader = BufReader::with_capacity(READ_BUFFER, &*stream);
    // S_OUTPUT payload bytes written to the terminal (C_ACK)
    let mut output_done: u64 = 0;
    // control mode with a server that knows CAP_CONTROL_ACK: stdout is written from a
    // queue
    let mut control_out: Option<Arc<ControlOut>> = None;
    // (control mode without that queue)
    let mut control_text = (g.control > 0).then(ControlText::new);
    loop {
        let frame = read_frame(&mut reader);
        match frame {
            Ok((S_OUTPUT, p)) if control_out.is_some() => {
                if let Some(f) = output_copy.as_mut() {
                    let _ = f.write_all(&p);
                }
                control_out.as_ref().unwrap().push(p, true);
            }
            Ok((S_STDOUT, p)) if control_out.is_some() => control_out.as_ref().unwrap().push(p, false),
            Ok((S_DISCARD, _)) => {
                if let Some(c) = &control_out {
                    c.discard();
                }
            }
            Ok((S_OUTPUT, p)) => {
                #[cfg(any(windows, test))]
                term::note_focus_mode(&p);
                let _ = match &mut control_text {
                    Some(t) => out.write_all(&t.bytes(&p)),
                    None => out.write_all(&p),
                };
                output_done += p.len() as u64;
                // A run of output frames that has already arrived reaches the terminal
                // in one flush, and is acknowledged once the terminal has taken it.
                if !output_frame_buffered(reader.buffer()) {
                    let _ = out.flush();
                    if g.control == 0 {
                        post(C_ACK, &output_done.to_le_bytes());
                    }
                }
                if let Some(f) = output_copy.as_mut() {
                    let _ = f.write_all(&p);
                }
            }
            Ok((S_STDOUT, p)) => {
                let _ = out.write_all(&p);
                let _ = out.flush();
            }
            Ok((S_REPLY, p)) => {
                if let Some(c) = &control_out {
                    c.drain();
                }
                let (code, text) = decode_reply(&p);
                if raw.is_some() {
                    if code != 0 {
                        // attach failed after we went raw
                        leave_terminal(&mut raw, &screen, &mut out);
                        eprintln!("{text}");
                        return 1;
                    }
                    continue;
                }
                // bytes of arguments that were not UTF-8 are printed as they were
                if code == 0 {
                    let _ = out.write_all(&crate::rawarg::to_bytes(&text));
                } else if !text.is_empty() {
                    // a bare exit status (new-pane -W) prints nothing
                    let nl = if text.ends_with('\n') { "" } else { "\n" };
                    let _ = TermOut::new(std::io::stderr(), 2).write_all(&crate::rawarg::to_bytes(&format!("{text}{nl}")));
                }
                let _ = out.flush();
                if server_exiting {
                    wait_closed(&stream);
                }
                return code as i32;
            }
            Ok((S_SHUTDOWN, _)) => server_exiting = true,
            Ok((S_ATTACHED, payload)) if g.control > 0 => {
                if !control_started {
                    control_started = true;
                    if g.control == 2 {
                        // -CC: the whole session is wrapped in a DCS for the terminal (iTerm2)
                        let _ = out.write_all(b"\x1bP1000p");
                        let _ = out.flush();
                    }
                    if payload == CAP_CONTROL_ACK.as_bytes() {
                        let _ = out.flush();
                        control_out = Some(ControlOut::start(output_done, post.clone()));
                    }
                    let line_post = post.clone();
                    let (ends, ended) = std::sync::mpsc::channel();
                    input_ends = Some(ended);
                    thread::spawn(move || {
                        use std::io::BufRead;
                        for line in std::io::stdin().lock().lines() {
                            let Ok(line) = line else { break };
                            if line.is_empty() {
                                let _ = ends.send(());
                            }
                            // (read on once the server has gone: the client may be
                            // waiting for an empty line to leave)
                            line_post(C_CONTROL_LINE, line.as_bytes());
                        }
                        // EOF on stdin detaches, like an empty line (and drops `ends`)
                        line_post(C_CONTROL_LINE, b"");
                    });
                }
            }
            Ok((S_ATTACHED, payload)) => {
                #[cfg(unix)]
                {
                    attached = true;
                    hangup.set_attached();
                }
                screen = Screen::from_attached(&payload);
                if raw.is_none() {
                    match term::RawMode::enter() {
                        Ok(r) => raw = Some(r),
                        Err(e) => {
                            eprintln!("can't use terminal: {e}");
                            return 1;
                        }
                    }
                    // the server sends the theme and colour queries (VT100-like terminals only)
                    if screen.alternate { screen.start(&mut out); }
                    else {
                        // Scroll the previous terminal contents into scrollback (tmux scrolls
                        // sy + 1 lines with indn, which the terminal caps at its height).
                        let _ = out.write_all(format!("\x1b[{};1H{}\x1b[H", rows, "\r\n".repeat(rows as usize)).as_bytes());
                    }
                    let _ = out.flush();
                    // before the size is read, so no later change goes unseen
                    let watch = term::SizeWatch::install();
                    size_watch = Some(watch);
                    // tmux's client answers MSG_READY with MSG_RESIZE (client-resized)
                    let (c, r) = term::size();
                    post(C_RESIZE, &encode_size(c, r));
                    let input_post = post.clone();
                    let input_paused = paused.clone();
                    let resize_paused = paused.clone();
                    thread::spawn(move || {
                        let paused = input_paused;
                        let mut input = term::Input::default();
                        loop {
                            if paused.is_set() {
                                paused.wait();
                                continue;
                            }
                            match input.wait(&paused) {
                                Ok(false) => continue,
                                Ok(true) => {}
                                // terminal gone: exit like tmux on SIGHUP (the server detaches us)
                                Err(_) => std::process::exit(1),
                            }
                            match input.read() {
                                Ok(data) if !data.is_empty() && input_post(C_INPUT, &data) => {}
                                Ok(data) if data.is_empty() => std::process::exit(1),
                                _ => break,
                            }
                        }
                    });
                    let resize_post = post.clone();
                    thread::spawn(move || {
                        let mut last = (cols, rows);
                        loop {
                            watch.wait(resize_paused.is_set());
                            let now = term::size();
                            if now != last {
                                last = now;
                                if !resize_post(C_RESIZE, &encode_size(now.0, now.1)) {
                                    break;
                                }
                            }
                        }
                    });
                }
            }
            Ok((S_EXIT, p)) if g.control > 0 => {
                // the %exit line is the last output: written whenever stdout takes it, as
                // tmux's client prints it (a stdout that never drains keeps it here)
                if let Some(c) = &control_out {
                    c.drain();
                }
                let (msg, code) = split_exit(&p);
                if msg == CONTROL_WAIT_EXIT.as_bytes() {
                    // client_main: after %exit, control_wait_exit (the server is going)
                    let _ = out.flush();
                    control_wait_exit(input_ends.take());
                }
                if g.control == 2 {
                    let _ = out.write_all(b"\x1b\\");
                }
                let _ = out.flush();
                std::process::exit(code);
            }
            Ok((S_EXEC, p)) => {
                // detach-client -E: the shell command replaces the client
                leave_terminal(&mut raw, &screen, &mut out);
                let p = String::from_utf8_lossy(&p).into_owned();
                let (cmd, shell) = p.split_once('\0').unwrap_or((p.as_str(), ""));
                let shell = if shell.is_empty() { crate::server::procinfo::default_shell() } else { shell.to_string() };
                let run = crate::server::procinfo::via_shell(&shell, cmd);
                let mut c = run.command();
                #[cfg(unix)]
                {
                    use std::os::unix::process::CommandExt;
                    // client_main: before the exec of a -CC client
                    term::control_tty::restore(libc::TCSAFLUSH);
                    let e = c.exec();
                    eprintln!("{}: {e}", run.argv[0]);
                    std::process::exit(1);
                }
                #[cfg(not(unix))]
                std::process::exit(c.status().ok().and_then(|s| s.code()).unwrap_or(1));
            }
            Ok((S_EXIT, p)) => {
                leave_terminal(&mut raw, &screen, &mut out);
                let (msg, code) = split_exit(&p);
                exit_line(&String::from_utf8_lossy(msg));
                // The input thread is blocked in a terminal read; exit without joining it.
                std::process::exit(code);
            }
            Ok((S_SCREEN, p)) if g.control == 0 => {
                if let Some(s) = Screen::from_screen(&p) { screen = s; }
            }
            Ok((S_SUSPEND, _)) => {
                paused.set(true);
                leave_terminal(&mut raw, &screen, &mut out);
                #[cfg(unix)]
                unsafe {
                    hangup.set_suspended(true);
                    libc::raise(libc::SIGTSTP);
                    hangup.set_suspended(false);
                }
                raw = term::RawMode::enter().ok();
                screen.resume(&mut out);
                let _ = out.flush();
                let (c, r) = term::size();
                post(C_RESIZE, &encode_size(c, r));
                paused.set(false);
                // SIGWINCH went to the shell while we were stopped: the resize thread looks
                // again, so it knows the size sent above
                if let Some(watch) = size_watch {
                    watch.nudge();
                }
                post(C_RESUMED, b"");
            }
            Ok((S_SHELL, p)) => {
                paused.set(true);
                // the command may take the terminal's foreground, which keeps SIGWINCH from
                // us: the resize thread looks every 100 ms until it is done
                if let Some(watch) = size_watch {
                    watch.nudge();
                }
                // give the reader a moment to leave its wait
                thread::sleep(Duration::from_millis(150));
                leave_terminal(&mut raw, &screen, &mut out);
                // a console that turned VT processing off with leave_terminal would print them
                if cfg!(unix) { screen.lock(&mut out); }
                let cmd = String::from_utf8_lossy(&p).into_owned();
                let _ = crate::server::procinfo::shell_command(&cmd).status();
                raw = term::RawMode::enter().ok();
                screen.resume(&mut out);
                let _ = out.flush();
                paused.set(false);
                if let Some(watch) = size_watch {
                    watch.nudge();
                }
                post(C_RESUMED, b"");
            }
            Ok(_) => {}
            #[cfg(unix)]
            Err(_) if hangup.ending().is_some() => {
                // client_signal, then client_main: an attached client leaves with
                // "[lost tty]" (SIGHUP) or "[terminated]" (SIGTERM, with no reason while
                // it is suspended), and 1; any other just ends (a control client with
                // its %exit), with 0 (128 + the signal for a command client waiting in
                // an extension command). Should this not get done, the signal's alarm
                // ends the client with the same status.
                if attached {
                    leave_terminal(&mut raw, &screen, &mut out);
                    match hangup.ending() {
                        Some(term::Ending::LostTty) => { let _ = writeln!(out, "[lost tty]"); }
                        Some(term::Ending::Terminated) => { let _ = writeln!(out, "[terminated]"); }
                        _ => {}
                    }
                    let _ = out.flush();
                    std::process::exit(hangup.status());
                }
                if g.control > 0 {
                    // tmux's server drops what it holds for a client that goes
                    if let Some(c) = &control_out {
                        c.discard();
                        c.drain();
                    }
                    let _ = out.write_all(b"%exit\n");
                    if g.control == 2 {
                        let _ = out.write_all(b"\x1b\\");
                    }
                    let _ = out.flush();
                }
                std::process::exit(hangup.status());
            }
            Err(_) => {
                // CLIENT_EXIT_LOST_SERVER: the connection ended with no exit message
                if raw.is_some() {
                    leave_terminal(&mut raw, &screen, &mut out);
                    exit_line("[server exited unexpectedly]");
                } else if g.control > 0 {
                    // what the server sent before it went
                    if let Some(c) = &control_out {
                        c.drain();
                    }
                    let _ = out.write_all(b"%exit server exited unexpectedly\n");
                    if g.control == 2 {
                        let _ = out.write_all(b"\x1b\\");
                    }
                    let _ = out.flush();
                } else {
                    eprintln!("server exited unexpectedly");
                }
                std::process::exit(1);
            }
        }
    }
}
