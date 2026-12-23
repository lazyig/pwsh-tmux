//! Client-side terminal handling: raw VT input/output and size.

use std::io;

pub fn size() -> (u16, u16) {
    #[cfg(unix)]
    {
        // ioctl only: crossterm falls back to running `tput cols` and `tput lines`
        // when there is no terminal, which cost two process spawns per command.
        SIZE_FDS.into_iter().find_map(tty_size).unwrap_or((80, 24))
    }
    #[cfg(windows)]
    match crossterm::terminal::size() {
        Ok((c, r)) if c > 0 && r > 0 => (c, r),
        _ => (80, 24),
    }
}

/// The descriptors `size` asks, in order.
#[cfg(unix)]
const SIZE_FDS: [libc::c_int; 3] = [1, 0, 2];

#[cfg(unix)]
fn tty_size(fd: libc::c_int) -> Option<(u16, u16)> {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    (unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 && ws.ws_row > 0).then_some((ws.ws_col, ws.ws_row))
}

/// Puts the controlling terminal into raw mode with VT input; restores on drop.
pub struct RawMode {
    #[cfg(windows)]
    saved: (u32, u32, u32, u32),
}

#[cfg(windows)]
mod win {
    pub use windows_sys::Win32::Foundation::HANDLE;
    pub use windows_sys::Win32::System::Console::*;
    pub fn stdin() -> HANDLE {
        unsafe { GetStdHandle(STD_INPUT_HANDLE) }
    }
    pub fn stdout() -> HANDLE {
        unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }
    }
}

impl RawMode {
    pub fn enter() -> io::Result<RawMode> {
        #[cfg(unix)]
        {
            crossterm::terminal::enable_raw_mode()?;
            Ok(RawMode {})
        }
        #[cfg(windows)]
        unsafe {
            use win::*;
            let (hin, hout) = (stdin(), stdout());
            let (mut in_mode, mut out_mode) = (0u32, 0u32);
            if GetConsoleMode(hin, &mut in_mode) == 0 || GetConsoleMode(hout, &mut out_mode) == 0 {
                return Err(io::Error::new(io::ErrorKind::Unsupported, "not a console (stdin/stdout redirected?)"));
            }
            let saved = (in_mode, out_mode, GetConsoleCP(), GetConsoleOutputCP());
            let raw_in = (in_mode & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT | ENABLE_MOUSE_INPUT))
                | ENABLE_VIRTUAL_TERMINAL_INPUT;
            if SetConsoleMode(hin, raw_in) == 0 {
                return Err(io::Error::last_os_error());
            }
            let raw_out = out_mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING | ENABLE_PROCESSED_OUTPUT | DISABLE_NEWLINE_AUTO_RETURN;
            if SetConsoleMode(hout, raw_out) == 0 {
                SetConsoleMode(hin, in_mode);
                return Err(io::Error::last_os_error());
            }
            SetConsoleCP(65001);
            SetConsoleOutputCP(65001);
            Ok(RawMode { saved })
        }
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let _ = crossterm::terminal::disable_raw_mode();
        }
        #[cfg(windows)]
        unsafe {
            use win::*;
            let (i, o, icp, ocp) = self.saved;
            SetConsoleMode(stdin(), i);
            SetConsoleMode(stdout(), o);
            SetConsoleCP(icp);
            SetConsoleOutputCP(ocp);
        }
    }
}

/// Set while the terminal was last asked for focus reports (Enfcs): a console makes focus
/// records on every focus change, but tmux's terminal is silent after Dsfcs.
#[cfg(any(windows, test))]
pub static FOCUS_REPORTS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Notes the last focus reporting mode set in output written to the terminal.
#[cfg(any(windows, test))]
pub fn note_focus_mode(out: &[u8]) {
    let last = |pat: &[u8]| out.windows(pat.len()).rposition(|w| w == pat);
    let (on, off) = (last(b"\x1b[?1004h"), last(b"\x1b[?1004l"));
    if on.is_some() || off.is_some() {
        FOCUS_REPORTS.store(on > off, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A self-pipe: a nonblocking, close-on-exec pipe whose reading end a thread waits on.
#[cfg(unix)]
struct Pipe {
    r: libc::c_int,
    w: libc::c_int,
}

#[cfg(unix)]
impl Pipe {
    fn new() -> Option<Pipe> {
        let mut fds = [0; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return None;
        }
        for fd in fds {
            unsafe {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                libc::fcntl(fd, libc::F_SETFL, libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK);
            }
        }
        Some(Pipe { r: fds[0], w: fds[1] })
    }

    /// Async-signal-safe; a full pipe already has a wakeup pending.
    fn notify(&self) {
        unsafe { libc::write(self.w, b"x".as_ptr().cast(), 1) };
    }

    fn drain(&self) {
        let mut buf = [0u8; 64];
        while unsafe { libc::read(self.r, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
    }

    /// Blocks until the pipe has been written to (or a signal interrupts the wait, or
    /// `timeout_ms` passes unless it is -1), then empties it.
    fn wait(&self, timeout_ms: libc::c_int) {
        let mut fds = libc::pollfd { fd: self.r, events: libc::POLLIN, revents: 0 };
        unsafe { libc::poll(&mut fds, 1, timeout_ms) };
        self.drain();
    }
}

#[cfg(unix)]
impl Drop for Pipe {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.r);
            libc::close(self.w);
        }
    }
}

/// Set while a lock command or a suspended shell owns the terminal, so the input thread
/// leaves stdin alone. On Unix changing it wakes the thread at once through a pipe the
/// thread waits on beside stdin; on Windows (or without the pipe) the thread looks at it
/// between waits of at most 100 ms.
pub struct Pause {
    paused: std::sync::atomic::AtomicBool,
    #[cfg(unix)]
    wake: Option<Pipe>,
}

impl Pause {
    pub fn new() -> Pause {
        Pause {
            paused: std::sync::atomic::AtomicBool::new(false),
            #[cfg(unix)]
            wake: Pipe::new(),
        }
    }

    pub fn set(&self, paused: bool) {
        self.paused.store(paused, std::sync::atomic::Ordering::SeqCst);
        #[cfg(unix)]
        if let Some(wake) = &self.wake {
            wake.notify();
        }
    }

    pub fn is_set(&self) -> bool {
        self.paused.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Waits for the next `set` while paused; the caller looks at the flag again.
    pub fn wait(&self) {
        #[cfg(unix)]
        if let Some(wake) = &self.wake {
            wake.wait(-1);
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[cfg(unix)]
static WINCH: std::sync::OnceLock<Option<Pipe>> = std::sync::OnceLock::new();
#[cfg(unix)]
static WINCH_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// This thread's errno, which the signal handler keeps for the code it interrupted.
#[cfg(unix)]
fn errno_location() -> *mut libc::c_int {
    #[cfg(any(target_os = "linux", target_os = "redox", target_os = "dragonfly"))]
    return unsafe { libc::__errno_location() };
    #[cfg(any(target_os = "android", target_os = "netbsd", target_os = "openbsd"))]
    return unsafe { libc::__errno() };
    #[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
    return unsafe { libc::__error() };
    #[cfg(any(target_os = "solaris", target_os = "illumos"))]
    return unsafe { libc::___errno() };
    #[allow(unreachable_code)]
    std::ptr::null_mut()
}

/// From a signal handler: runs `f`, keeping errno for the code the handler interrupted.
#[cfg(unix)]
fn keeping_errno(f: impl FnOnce()) {
    let errno = errno_location();
    let saved = if errno.is_null() { 0 } else { unsafe { *errno } };
    f();
    if !errno.is_null() {
        unsafe { *errno = saved };
    }
}

#[cfg(unix)]
extern "C" fn on_winch(_: libc::c_int) {
    let fd = WINCH_FD.load(std::sync::atomic::Ordering::Relaxed);
    if fd >= 0 {
        keeping_errno(|| unsafe {
            libc::write(fd, b"x".as_ptr().cast(), 1);
        });
    }
}

/// The signal that ends the client (`Ending`'s values; 0 until one comes).
#[cfg(unix)]
static ENDED_BY: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// Set while the client is stopped for suspend-client (client_suspended).
#[cfg(unix)]
static SUSPENDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Set once the server has attached the client to its terminal (client_attached).
#[cfg(unix)]
static ATTACHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Set for a command client that a signal ends with 128 + the signal instead of 0 (see
/// `Hangup::exit_with_signal`).
#[cfg(unix)]
static SIGNAL_STATUS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The connection the signals shut down, while a `Hangup` holds it (else -1).
#[cfg(unix)]
static HUP_SOCKET: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// Why a signal ends the client (tmux client_signal): the exit reason it prints, if any.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// SIGHUP: "lost tty".
    LostTty = 1,
    /// SIGTERM: "terminated".
    Terminated = 2,
    /// SIGTERM while suspended: no reason, though the exit status is 1 all the same.
    TerminatedSuspended = 3,
}

/// How long the client has to leave once a signal has ended it, before `on_alarm` ends
/// it at once.
#[cfg(unix)]
const ENDING_GRACE_SECS: libc::c_uint = 1;

/// The exit status of a client a signal ended (client_signal sets client_exitval): 1 for
/// an attached client, else 0, or 128 + the signal for one marked by
/// `Hangup::exit_with_signal`. Async-signal-safe.
#[cfg(unix)]
fn ending_status() -> i32 {
    use std::sync::atomic::Ordering;
    if ATTACHED.load(Ordering::SeqCst) {
        1
    } else if SIGNAL_STATUS.load(Ordering::SeqCst) {
        128 + if ENDED_BY.load(Ordering::SeqCst) == Ending::LostTty as i32 { libc::SIGHUP } else { libc::SIGTERM }
    } else {
        0
    }
}

#[cfg(unix)]
extern "C" fn on_end(sig: libc::c_int) {
    use std::sync::atomic::Ordering;
    let ending = if sig == libc::SIGHUP {
        Ending::LostTty
    } else if SUSPENDED.load(Ordering::SeqCst) {
        Ending::TerminatedSuspended
    } else {
        Ending::Terminated
    };
    let before = ENDED_BY.swap(ending as i32, Ordering::SeqCst);
    let fd = HUP_SOCKET.load(Ordering::SeqCst);
    keeping_errno(|| unsafe {
        if fd >= 0 {
            libc::shutdown(fd, libc::SHUT_RDWR);
        }
        // The shut connection ends the client once its main thread reads it. A client
        // blocked writing to a terminal that has stopped reading never gets there: the
        // alarm ends it a second later all the same (once, from the first signal).
        if before == 0 {
            libc::alarm(ENDING_GRACE_SECS);
        }
    });
}

/// The terminal of a -CC client (client_main's "Set up control mode", client.c:346-365):
/// set up once, and put back however the client leaves.
///
/// One deliberate difference from tmux: ONLCR is left off, and the client writes "\r\n"
/// for each '\n' itself (`crlf`). tmux's server writes to the terminal with blocking
/// kernel translation; here a non-blocking write can stop inside a line end, and the BSD
/// and macOS tty then reports the '\n' as not written with its '\r' already queued, so
/// that writing it again gave "\r\r\n".
#[cfg(unix)]
pub mod control_tty {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;

    /// The termios of stdin's terminal as it was (tmux's saved_tio).
    static SAVED: OnceLock<libc::termios> = OnceLock::new();
    /// Whether stdout and stderr are the terminal set up, so what is written to them
    /// needs its '\r' from the client.
    static CRLF: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

    /// Whether what is written to `fd` needs "\r\n" for '\n' from the client.
    pub fn crlf(fd: libc::c_int) -> bool {
        CRLF.get((fd - 1) as usize).is_some_and(|b| b.load(Ordering::SeqCst))
    }

    /// tcsetattr as tmux's client calls it, which ignores SIGTTOU (proc_set_signals).
    fn set_attr(when: libc::c_int, tio: &libc::termios) -> bool {
        // SAFETY: async-signal-safe calls on a filled struct
        unsafe {
            let old = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
            let ok = libc::tcsetattr(libc::STDIN_FILENO, when, tio) == 0;
            libc::signal(libc::SIGTTOU, old);
            ok
        }
    }

    /// Whether `fd` is the terminal stdin is (by its device, or, opened as /dev/tty, as
    /// the controlling terminal).
    fn is_stdin(fd: libc::c_int) -> bool {
        // SAFETY: fstat fills the structs
        unsafe {
            let (mut a, mut b): (libc::stat, libc::stat) = (std::mem::zeroed(), std::mem::zeroed());
            if libc::isatty(fd) != 1 || libc::fstat(libc::STDIN_FILENO, &mut a) != 0 || libc::fstat(fd, &mut b) != 0 {
                return false;
            }
            let session = libc::tcgetsid(libc::STDIN_FILENO);
            a.st_rdev == b.st_rdev || (session != -1 && session == libc::tcgetsid(fd))
        }
    }

    extern "C" fn nothing(_: libc::c_int) {}

    extern "C" fn at_exit() {
        restore(libc::TCSAFLUSH);
    }

    /// Sets the terminal up; fails where stdin is none. It is put back at exit (whatever
    /// calls exit), by `restore` before an exec and by the alarm that ends a stuck client.
    pub fn enter() -> std::io::Result<()> {
        // SAFETY: tcgetattr fills the struct; the rest work on it and on a copy
        let (saved, tio) = unsafe {
            let mut saved: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut saved) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let mut tio = saved;
            libc::cfmakeraw(&mut tio);
            tio.c_iflag = libc::ICRNL | libc::IXANY;
            tio.c_oflag = libc::OPOST; // tmux: OPOST|ONLCR (see above)
            #[cfg(any(target_vendor = "apple", target_os = "freebsd", target_os = "dragonfly", target_os = "netbsd", target_os = "openbsd"))]
            {
                tio.c_lflag = libc::NOKERNINFO;
            }
            tio.c_cflag = libc::CREAD | libc::CS8 | libc::HUPCL;
            tio.c_cc[libc::VMIN] = 1;
            tio.c_cc[libc::VTIME] = 0;
            libc::cfsetispeed(&mut tio, libc::cfgetispeed(&saved));
            libc::cfsetospeed(&mut tio, libc::cfgetospeed(&saved));
            (saved, tio)
        };
        let _ = SAVED.set(saved);
        // SAFETY: handlers that do nothing, and a function for exit
        unsafe {
            // tmux's client ignores these for a control client (client_signal,
            // proc_set_signals), so they do not end it with the terminal left as it is
            // set here. A handler, unlike SIG_IGN, is reset by exec.
            for sig in [libc::SIGINT, libc::SIGQUIT, libc::SIGUSR1, libc::SIGUSR2] {
                let mut sa: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(sig, std::ptr::null(), &mut sa) == 0 && sa.sa_sigaction == libc::SIG_DFL {
                    sa.sa_sigaction = nothing as extern "C" fn(libc::c_int) as libc::sighandler_t;
                    sa.sa_flags = libc::SA_RESTART;
                    libc::sigaction(sig, &sa, std::ptr::null_mut());
                }
            }
            libc::atexit(at_exit);
        }
        if set_attr(libc::TCSANOW, &tio) {
            for (i, flag) in CRLF.iter().enumerate() {
                flag.store(is_stdin(i as libc::c_int + 1), Ordering::SeqCst);
            }
        }
        Ok(())
    }

    /// Puts the terminal back, if it was set up. tmux sets stdout's, which is the same
    /// terminal unless stdout is redirected (tmux then leaves stdin's as it set it).
    /// Async-signal-safe.
    pub fn restore(when: libc::c_int) {
        if let Some(saved) = SAVED.get() {
            set_attr(when, saved);
        }
    }
}

/// SIGALRM after a signal ended the client and it has not left: it exits with the status
/// it would have left with, printing nothing (its output may be what is stuck).
#[cfg(unix)]
extern "C" fn on_alarm(_: libc::c_int) {
    // (not TCSAFLUSH, which could wait for the output that is stuck)
    control_tty::restore(libc::TCSANOW);
    unsafe { libc::_exit(ending_status()) };
}

/// Catches SIGHUP and SIGTERM, whatever the client inherited for them (SIGHUP is
/// ignored under nohup or by some launchers): tmux's client always sets its own
/// handlers (proc_set_signals) and leaves when either comes (client_signal). The handler
/// notes the signal and shuts the connection `socket` down (shutdown is
/// async-signal-safe), which ends a read of it: a read it interrupts is restarted
/// (SA_RESTART) and finds the end. It needs no thread or pipe, whose setup would cost
/// every command client time. It also sets an alarm, whose handler exits a client that
/// has not left a second later. The handlers are reset by exec, so commands the client
/// runs get the signals' defaults as tmux's do. The returned `Hangup` must be dropped
/// before `socket` closes; after that a signal is only noted (and the alarm set).
#[cfg(unix)]
pub fn on_hangup(socket: &impl std::os::unix::io::AsRawFd) -> Hangup {
    HUP_SOCKET.store(socket.as_raw_fd(), std::sync::atomic::Ordering::SeqCst);
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut sa.sa_mask);
        // first, so no signal sets the alarm before it is caught
        sa.sa_sigaction = on_alarm as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::sigaction(libc::SIGALRM, &sa, std::ptr::null_mut());
        sa.sa_sigaction = on_end as extern "C" fn(libc::c_int) as libc::sighandler_t;
        if libc::sigaction(libc::SIGHUP, &sa, std::ptr::null_mut()) != 0 {
            HUP_SOCKET.store(-1, std::sync::atomic::Ordering::SeqCst);
        }
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
    }
    Hangup(())
}

/// See `on_hangup`.
#[cfg(unix)]
pub struct Hangup(());

#[cfg(unix)]
impl Hangup {
    /// The signal that has come (and shut the connection down), if one has.
    pub fn ending(&self) -> Option<Ending> {
        match ENDED_BY.load(std::sync::atomic::Ordering::SeqCst) {
            1 => Some(Ending::LostTty),
            2 => Some(Ending::Terminated),
            3 => Some(Ending::TerminatedSuspended),
            _ => None,
        }
    }

    /// Marks the client stopped for suspend-client, or running again.
    pub fn set_suspended(&self, suspended: bool) {
        SUSPENDED.store(suspended, std::sync::atomic::Ordering::SeqCst);
    }

    /// Marks the client attached to its terminal (MSG_READY).
    pub fn set_attached(&self) {
        ATTACHED.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Makes the client, unless it is attached, exit with 128 + the signal (143 for
    /// SIGTERM, 129 for SIGHUP) where tmux's exits with 0: for a command that waits in
    /// an extension (see `ext::client_waits`).
    pub fn exit_with_signal(&self) {
        SIGNAL_STATUS.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The exit status of the client the signal ended (see `ending`).
    pub fn status(&self) -> i32 {
        ending_status()
    }
}

#[cfg(unix)]
impl Drop for Hangup {
    fn drop(&mut self) {
        HUP_SOCKET.store(-1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Whether the kernel sends us SIGWINCH for the terminal `size` reads: it goes only to
/// the foreground process group of a controlling terminal (not, say, under `setsid`).
#[cfg(unix)]
fn winch_reaches_us() -> bool {
    SIZE_FDS
        .into_iter()
        .find(|&fd| tty_size(fd).is_some())
        .is_some_and(|fd| unsafe { libc::tcgetpgrp(fd) == libc::getpgrp() })
}

/// Sets `on_winch` for SIGWINCH and SIGCONT (after a stop the size may have changed
/// while another process group had the terminal). Not when either signal came ignored
/// or blocked: changing that would show in the commands the client runs, so the thread
/// keeps polling then.
#[cfg(unix)]
fn catch_winch() -> bool {
    unsafe {
        let mut mask: libc::sigset_t = std::mem::zeroed();
        if libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut mask) != 0 {
            return false;
        }
        let mut old: [libc::sigaction; 2] = std::mem::zeroed();
        for (i, sig) in [libc::SIGWINCH, libc::SIGCONT].into_iter().enumerate() {
            if libc::sigismember(&mask, sig) != 0
                || libc::sigaction(sig, std::ptr::null(), &mut old[i]) != 0
                || old[i].sa_sigaction == libc::SIG_IGN
            {
                return false;
            }
        }
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_winch as extern "C" fn(libc::c_int) as libc::sighandler_t;
        sa.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut sa.sa_mask);
        if libc::sigaction(libc::SIGWINCH, &sa, std::ptr::null_mut()) != 0 {
            return false;
        }
        if libc::sigaction(libc::SIGCONT, &sa, std::ptr::null_mut()) != 0 {
            libc::sigaction(libc::SIGWINCH, &old[0], std::ptr::null_mut());
            return false;
        }
        true
    }
}

/// Wakes the resize thread when the terminal may have changed size. On Unix that is
/// SIGWINCH (and SIGCONT), which a handler (SA_RESTART, so other threads' blocking calls
/// carry on) passes on through a pipe; the handler is reset by exec and the signal mask
/// is left alone, so commands the client runs get the signals as before. On Windows,
/// when the handler can't be set up, while SIGWINCH doesn't reach us, and while a command
/// owns the terminal (one that takes its foreground keeps SIGWINCH from us), the thread
/// looks every 100 ms.
#[derive(Clone, Copy)]
pub struct SizeWatch {
    #[cfg(unix)]
    pipe: Option<&'static Pipe>,
}

impl SizeWatch {
    /// Sets up the watch; the first `wait` returns at once, so the size is compared
    /// straight away like the polling's first look.
    pub fn install() -> SizeWatch {
        #[cfg(unix)]
        {
            let pipe = WINCH
                .get_or_init(|| {
                    let pipe = Pipe::new()?;
                    WINCH_FD.store(pipe.w, std::sync::atomic::Ordering::Relaxed);
                    if !catch_winch() {
                        WINCH_FD.store(-1, std::sync::atomic::Ordering::Relaxed);
                        return None;
                    }
                    Some(pipe)
                })
                .as_ref();
            let watch = SizeWatch { pipe };
            watch.nudge();
            watch
        }
        #[cfg(windows)]
        SizeWatch {}
    }

    /// Makes the next `wait` return.
    pub fn nudge(&self) {
        #[cfg(unix)]
        if let Some(pipe) = self.pipe {
            pipe.notify();
        }
    }

    /// Waits for a possible size change; `poll` (a command owns the terminal) limits the
    /// wait to 100 ms.
    #[cfg_attr(windows, allow(unused_variables))]
    pub fn wait(&self, poll: bool) {
        #[cfg(unix)]
        if let Some(pipe) = self.pipe {
            pipe.wait(if poll || !winch_reaches_us() { 100 } else { -1 });
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Blocking reader of raw input bytes (UTF-8 / VT sequences).
#[derive(Default)]
pub struct Input {
    #[cfg(windows)]
    high_surrogate: Option<u16>,
    /// Focus reports made from console focus records, returned by the next read.
    #[cfg(windows)]
    pending: Vec<u8>,
}

impl Input {
    /// Waits for typed input; Ok(false) when `pause` changed (or on a timeout), Err when the
    /// terminal is gone. Lets the reader thread stay out of `read` while a lock command or
    /// suspended shell owns the terminal. On Unix with the pause pipe there is no timeout;
    /// otherwise the wait is at most 100 ms.
    #[cfg_attr(windows, allow(unused_variables))]
    pub fn wait(&mut self, pause: &Pause) -> io::Result<bool> {
        #[cfg(unix)]
        {
            let wake = pause.wake.as_ref();
            let mut fds = [
                libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: wake.map_or(-1, |w| w.r), events: libc::POLLIN, revents: 0 },
            ];
            let timeout = if wake.is_some() { -1 } else { 100 };
            match unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) } {
                // the caller looks at the pause again before reading
                n if n > 0 && fds[1].revents != 0 => {
                    if let Some(w) = wake {
                        w.drain();
                    }
                    Ok(false)
                }
                // POLLHUP/POLLERR also count as ready: the following read reports them
                n if n > 0 => Ok(true),
                0 => Ok(false),
                _ => {
                    let e = io::Error::last_os_error();
                    if e.kind() == io::ErrorKind::Interrupted { Ok(false) } else { Err(e) }
                }
            }
        }
        #[cfg(windows)]
        unsafe {
            if !self.pending.is_empty() {
                return Ok(true);
            }
            use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
            use windows_sys::Win32::System::Threading::WaitForSingleObject;
            match WaitForSingleObject(win::stdin(), 100) {
                0 => {}
                WAIT_TIMEOUT => return Ok(false),
                // the console went away (terminal closed)
                _ => return Err(io::Error::last_os_error()),
            }
            // Drop non-key records (resize, menu) so a later read can't block on them. A
            // console that does not pass the terminal's focus reports on as VT input (conhost
            // makes FOCUS_EVENT records of them) gets them back as CSI I / CSI O, but only
            // while focus reports are asked for: a console makes the records regardless.
            loop {
                let mut rec: win::INPUT_RECORD = std::mem::zeroed();
                let mut n = 0u32;
                if win::PeekConsoleInputW(win::stdin(), &mut rec, 1, &mut n) == 0 {
                    return Err(io::Error::last_os_error());
                }
                if n == 0 {
                    return Ok(false);
                }
                if rec.EventType as u32 == win::KEY_EVENT as u32 && rec.Event.KeyEvent.bKeyDown != 0 {
                    return Ok(true);
                }
                if win::ReadConsoleInputW(win::stdin(), &mut rec, 1, &mut n) == 0 {
                    return Err(io::Error::last_os_error());
                }
                if n == 1 && rec.EventType as u32 == win::FOCUS_EVENT as u32 && FOCUS_REPORTS.load(std::sync::atomic::Ordering::SeqCst) {
                    self.pending.extend_from_slice(if rec.Event.FocusEvent.bSetFocus != 0 { b"\x1b[I" } else { b"\x1b[O" });
                    return Ok(true);
                }
            }
        }
    }

    /// Returns an empty vec on EOF.
    pub fn read(&mut self) -> io::Result<Vec<u8>> {
        #[cfg(unix)]
        {
            let mut buf = vec![0u8; 8192];
            loop {
                let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
                if n >= 0 {
                    buf.truncate(n as usize);
                    return Ok(buf);
                }
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }
        #[cfg(windows)]
        {
            if !self.pending.is_empty() {
                return Ok(std::mem::take(&mut self.pending));
            }
            // Raw ReadConsoleW rather than std's stdin, which treats ^Z as EOF and
            // ReadFile, which mangles non-ASCII input on older consoles.
            let mut wbuf = [0u16; 4096];
            loop {
                let mut n = 0u32;
                let ok = unsafe {
                    win::ReadConsoleW(win::stdin(), wbuf.as_mut_ptr().cast(), wbuf.len() as u32, &mut n, std::ptr::null())
                };
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                let mut units: Vec<u16> = self.high_surrogate.take().into_iter().collect();
                units.extend_from_slice(&wbuf[..n as usize]);
                if let Some(&last) = units.last() {
                    if (0xD800..0xDC00).contains(&last) {
                        self.high_surrogate = units.pop();
                    }
                }
                if units.is_empty() {
                    continue;
                }
                return Ok(String::from_utf16_lossy(&units).into_bytes());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn focus_mode_follows_the_last_enfcs_or_dsfcs() {
        note_focus_mode(b"\x1b[?1004l\x1b[2J\x1b[?1004h");
        assert!(FOCUS_REPORTS.load(Ordering::SeqCst));
        // output without either keeps the mode
        note_focus_mode(b"\x1b[Hhello");
        assert!(FOCUS_REPORTS.load(Ordering::SeqCst));
        note_focus_mode(b"\x1b[?1004h\x1b[?1004l");
        assert!(!FOCUS_REPORTS.load(Ordering::SeqCst));
    }

    #[test]
    fn pause_wakes_a_waiting_reader() {
        let pause = std::sync::Arc::new(Pause::new());
        pause.set(true);
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = pause.clone();
        std::thread::spawn(move || {
            while waiter.is_set() {
                waiter.wait();
            }
            tx.send(()).unwrap();
        });
        std::thread::sleep(std::time::Duration::from_millis(20));
        pause.set(false);
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn size_watch_wakes_on_sigwinch() {
        let watch = SizeWatch::install();
        assert!(watch.pipe.is_some());
        // the first wait returns at once; the pipe is waited on directly, as the tests
        // may run without a controlling terminal (where `wait` polls)
        let pipe = watch.pipe.unwrap();
        pipe.wait(-1);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            pipe.wait(-1);
            tx.send(()).unwrap();
        });
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(rx.try_recv().is_err());
        // only this thread takes the signal
        unsafe { *errno_location() = libc::EAGAIN };
        unsafe { libc::pthread_kill(libc::pthread_self(), libc::SIGWINCH) };
        assert_eq!(unsafe { *errno_location() }, libc::EAGAIN);
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    }
}
