//! Pane output flow control.
//!
//! A pane's reader keeps at most [`CREDITS`] chunks queued but not yet handled by the main
//! loop. Reading ahead without a limit fills the shared event queue, and client input
//! then waits behind a queue of output. A reader waiting for a credit holds the chunk it
//! has read, as a reader blocked on a full queue would, and the main loop sees that (and
//! output waiting in a Unix terminal for the reader) in the [`Backlog`]: a burst of
//! output is still rendered once per burst.
//!
//! On Unix one thread ([`Readers`]) polls every pane's terminal, as tmux's event loop
//! does, and reads each until it has no more for now or a read is short: a terminal that gives a few hundred
//! bytes a read (macOS gives at most 1 KiB) does not cost a thread wake-up for each. It
//! also stops reading while [`BUDGET`] bytes of all panes are queued, so that commands do
//! not wait behind more the more panes write. On
//! Windows each pane has a reader thread ([`read_pane`]); both follow the rules here.
//!
//! A pane's exit is reported after the output it wrote before exiting has been handled
//! (tmux's window_pane_destroy_ready), so its last output is always on the screen.

use super::{Event, PaneId};
use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(unix)]
use std::sync::mpsc;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Chunks (up to 64 KiB each) a pane may have queued to the main loop.
const CREDITS: usize = 4;

/// How long [`Flow::settle`] waits for a paused pane's output on Windows, where it cannot
/// tell whether the terminal holds any.
const PAUSED_WAIT_WINDOWS: Duration = Duration::from_secs(5);

/// How long [`Flow::settle`] waits for a pane's output once its process has exited.
#[derive(Clone, Copy)]
struct Timing {
    /// The reader must have waited in a read, with nothing pending, for this long.
    quiet: Duration,
    /// Give up when nothing has been read or handled for this long...
    stall: Duration,
    /// ...or after this long in all (a background process may keep writing).
    cap: Duration,
}

const TIMING: Timing = Timing {
    // Unix sees the bytes the kernel holds (FIONREAD): this only has to cover a reader
    // that has just returned from its read. ConPTY's pipe cannot be peeked (see
    // Pending), and conhost renders the last output a little after the program exits.
    quiet: Duration::from_millis(if cfg!(windows) { 50 } else { 2 }),
    stall: Duration::from_millis(200),
    cap: Duration::from_secs(1),
};

#[derive(Default)]
struct State {
    /// Chunks read and not yet handled by the main loop, the one the reader holds included.
    in_flight: usize,
    /// The reader waits for output: in a poll with nothing to read (Unix), or in a read
    /// or about to start one.
    reading: bool,
    /// Counts the reader's reads that returned.
    reads: u64,
    /// A read returned end of file or an error.
    eof: bool,
    /// The pane is gone: the reader discards what it reads.
    closed: bool,
    /// The reader does not read: control clients cannot take more of the pane's output
    /// (tmux's EV_READ off, server_client_check_pane_buffer), so the program writing to
    /// the terminal blocks when its buffer is full.
    paused: bool,
    /// Threads waiting for a change: a change wakes them (only then, as a wake-up is a
    /// system call and there is one per chunk otherwise).
    waiting: usize,
    /// The Unix reader thread has left the pane out of its poll (paused, or a chunk
    /// waits for a credit): the next change wakes it.
    #[cfg(unix)]
    parked: bool,
}

/// What a pane's reader, its child waiter and the main loop share.
#[derive(Default)]
pub struct Flow {
    state: Mutex<State>,
    changed: Condvar,
    /// The write end of the wake pipe of the [`Readers`] that reads this pane.
    #[cfg(unix)]
    wake: std::sync::OnceLock<Arc<std::fs::File>>,
}

impl Flow {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update(&self, f: impl FnOnce(&mut State)) {
        let mut s = self.lock();
        f(&mut s);
        if s.waiting > 0 {
            self.changed.notify_all();
        }
        #[cfg(unix)]
        if std::mem::take(&mut s.parked)
            && let Some(w) = self.wake.get()
        {
            wake(w);
        }
    }

    fn wait<'a>(&self, mut s: MutexGuard<'a, State>, timeout: Option<Duration>) -> MutexGuard<'a, State> {
        s.waiting += 1;
        let mut s = match timeout {
            None => self.changed.wait(s).unwrap_or_else(|e| e.into_inner()),
            Some(t) => self.changed.wait_timeout(s, t).unwrap_or_else(|e| e.into_inner()).0,
        };
        s.waiting -= 1;
        s
    }

    /// Marks the reader as reading. False once the pane is gone.
    fn begin_read(&self) -> bool {
        let mut s = self.lock();
        s.reading = !s.closed;
        !s.closed
    }

    #[cfg(unix)]
    fn set_reading(&self, reading: bool) {
        self.lock().reading = reading;
    }

    /// Stops or resumes the reader (see `State::paused`). A chunk it has read is still
    /// queued.
    fn set_paused(&self, paused: bool) {
        if self.lock().paused != paused {
            self.update(|s| s.paused = paused);
        }
    }

    fn is_paused(&self) -> bool {
        self.lock().paused
    }

    /// The Unix reader's [`Flow::wait_unpaused`] and [`Flow::wait_credit`]: whether it
    /// may go on (unpaused, or with `credit` a chunk it holds may be queued; always once
    /// the pane is gone). If not, the next change wakes it.
    #[cfg(unix)]
    fn go_on_or_park(&self, credit: bool) -> bool {
        let mut s = self.lock();
        let wait = !s.closed && if credit { s.in_flight > CREDITS } else { s.paused };
        s.parked |= wait;
        !wait
    }

    /// Waits while the reader is paused. False once the pane is gone.
    #[cfg(any(windows, test))]
    fn wait_unpaused(&self) -> bool {
        let mut s = self.lock();
        while s.paused && !s.closed {
            s = self.wait(s, None);
        }
        !s.closed
    }

    /// Waits, holding a chunk just read, until [`CREDITS`] or fewer chunks are queued
    /// before it. False once the pane is gone.
    #[cfg(any(windows, test))]
    fn wait_credit(&self) -> bool {
        let mut s = self.lock();
        while s.in_flight > CREDITS && !s.closed {
            s = self.wait(s, None);
        }
        !s.closed
    }

    /// Records the end of a read (`got`: it returned data). The chunk's credit, which
    /// counts it in flight, unless the read ended the output or the pane has gone.
    fn end_read(self: &Arc<Self>, got: bool) -> Option<Credit> {
        let mut credit = None;
        self.update(|s| {
            s.reading = false;
            s.reads += 1;
            s.eof |= !got;
            if got && !s.closed {
                s.in_flight += 1;
                credit = Some(Credit {
                    flow: self.clone(),
                    #[cfg(unix)]
                    queued: None,
                });
            }
        });
        credit
    }

    fn close(&self) {
        self.update(|s| s.closed = true);
    }

    /// Called once the pane's process has exited: waits until the output read so far has
    /// been handled and nothing more is waiting to be read. It does not wait for end of
    /// file, which never comes from ConPTY, nor on Unix while a background process holds
    /// the terminal.
    pub fn settle(&self, pending: &Pending) {
        self.settle_with(|| pending.any(), TIMING);
    }

    fn settle_with(&self, mut pending: impl FnMut() -> bool, t: Timing) {
        let mut start = Instant::now();
        let mut s = self.lock();
        let mut seen = (s.reads, s.in_flight);
        let mut progress = start;
        // since when (and as of which read) the reader has looked idle
        let mut idle: Option<(Instant, u64)> = None;
        let mut paused_since: Option<Instant> = None;
        loop {
            if s.closed || (s.eof && s.in_flight == 0) {
                return;
            }
            let now = Instant::now();
            if s.paused {
                // The reader is stopped, as tmux's is while control clients cannot take
                // more: what the terminal holds is read once they can (tmux waits for
                // that before it destroys the pane), and the exit follows it. Nothing
                // left to read (Unix knows), or on Windows (which cannot tell) a few
                // seconds, and it goes at once.
                if s.in_flight == 0 && !pending() && cfg!(unix) {
                    return;
                }
                if now.duration_since(*paused_since.get_or_insert(now)) >= PAUSED_WAIT_WINDOWS && cfg!(windows) {
                    return;
                }
                progress = now;
                start = now;
                idle = None;
                s = self.wait(s, Some(Duration::from_millis(20)));
                continue;
            }
            paused_since = None;
            if (s.reads, s.in_flight) != seen {
                seen = (s.reads, s.in_flight);
                progress = now;
            }
            // A read that has just returned is not counted yet: the reader must stay in
            // the same read, with nothing pending, for a while.
            if s.in_flight == 0 && s.reading && !pending() {
                match idle {
                    Some((since, reads)) if reads == s.reads => {
                        if now.duration_since(since) >= t.quiet {
                            return;
                        }
                    }
                    _ => idle = Some((now, s.reads)),
                }
            } else {
                idle = None;
            }
            // (the stall is for a main loop that does not handle what was read. Bytes in the
            // kernel with nothing in flight are for a reader that has not had the cpu to take
            // them: on a loaded machine that took longer than the stall, and the exit passed
            // the output of a program that had printed and gone. Only the cap ends that wait.)
            let reader_starved = s.in_flight == 0 && pending();
            if (now.duration_since(progress) >= t.stall && !reader_starved) || now.duration_since(start) >= t.cap {
                return;
            }
            // woken by the reader and the main loop; the kernel's bytes are polled
            let wait = idle.map_or(t.quiet, |(since, _)| t.quiet.saturating_sub(now.duration_since(since)));
            s = self.wait(s, Some(wait.max(Duration::from_millis(1))));
        }
    }
}

/// A chunk in flight: dropping it, once the main loop has handled the chunk or thrown
/// it away, gives the credit back.
pub struct Credit {
    flow: Arc<Flow>,
    /// The bytes counted against the Unix reader's [`Budget`].
    #[cfg(unix)]
    queued: Option<(Arc<Budget>, usize)>,
}

impl Drop for Credit {
    fn drop(&mut self) {
        self.flow.update(|s| s.in_flight -= 1);
        #[cfg(unix)]
        if let Some((budget, bytes)) = self.queued.take() {
            budget.handled(bytes);
        }
    }
}

/// The pane's side of its flow: when it goes (with the pane), the reader stops waiting
/// for credits and drains its terminal.
pub struct Output(Arc<Flow>);

impl Output {
    pub fn new() -> (Self, Arc<Flow>) {
        let flow = Arc::new(Flow::default());
        (Output(flow.clone()), flow)
    }

    pub fn close(&self) {
        self.0.close();
    }

    /// Stops the reader from reading the terminal, or lets it go on: control clients that
    /// cannot take more of the output (Server::control_throttle).
    pub fn set_paused(&self, paused: bool) {
        self.0.set_paused(paused);
    }

    pub fn paused(&self) -> bool {
        self.0.is_paused()
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Counts the panes' readers that hold output read but not yet queued, or (Unix) whose
/// terminal has more for the next read. Output follows soon then: the main loop has
/// handled (or is about to take) the chunks before it, which would otherwise be queued.
#[derive(Clone, Default)]
pub struct Backlog(Arc<AtomicUsize>);

impl Backlog {
    pub fn any(&self) -> bool {
        self.0.load(Ordering::SeqCst) > 0
    }

    fn hold(&self) -> Held {
        self.0.fetch_add(1, Ordering::SeqCst);
        Held(self.clone())
    }
}

struct Held(Backlog);

impl Drop for Held {
    fn drop(&mut self) {
        self.0 .0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Queues a chunk to the main loop. `held` (the backlog) is kept until the next chunk is
/// read only while the terminal has more (`more_now`); the one to keep is returned. None
/// once the main loop has gone.
fn queue(tx: &SyncSender<Event>, ev: Event, mut held: Option<Held>, backlog: &Backlog, more_now: bool) -> Option<Option<Held>> {
    // Let go before it is queued otherwise: the main loop, woken by the chunk, would
    // find it held and wait for the next chunk that is not coming (next_in_burst) until
    // it looked again.
    if !more_now {
        held = None;
    }
    match tx.try_send(ev) {
        Ok(()) => {}
        Err(TrySendError::Full(ev)) => {
            // waiting on a full queue holds the chunk
            held.get_or_insert_with(|| backlog.hold());
            tx.send(ev).ok()?;
        }
        Err(TrySendError::Disconnected(_)) => return None,
    }
    Some(held.filter(|_| more_now))
}

/// A pane's reader thread (Windows): reads the terminal and sends its output to the main
/// loop.
#[cfg(any(windows, test))]
pub fn read_pane(mut reader: Box<dyn Read + Send>, more: Pending, flow: Arc<Flow>, backlog: Backlog, tx: SyncSender<Event>, id: PaneId, generation: u32) {
    let mut buf = vec![0u8; 64 * 1024];
    let mut held = None;
    loop {
        // (let go of what the main loop would wait for, as the reader waits)
        if flow.is_paused() {
            held = None;
        }
        if !flow.wait_unpaused() || !flow.begin_read() {
            break;
        }
        more.wait_output(&flow, &mut held);
        let n = match reader.read(&mut buf) {
            Ok(n) if n > 0 => n,
            _ => {
                flow.end_read(false);
                return;
            }
        };
        let Some(credit) = flow.end_read(true) else { break };
        // until the chunk is queued (a full queue included)
        let h = held.take().unwrap_or_else(|| backlog.hold());
        if !flow.wait_credit() {
            break;
        }
        // (held on after it is queued only while the terminal has more, wait_output)
        let ev = Event::PaneData(id, generation, buf[..n].to_vec(), credit);
        match queue(&tx, ev, Some(h), &backlog, more.any()) {
            Some(h) => held = h,
            None => return,
        }
    }
    drop(held);
    // The pane has gone. Keep reading to the end: a pseudoconsole being closed waits for
    // its output to be read (older Windows), and a Unix process is not left blocked.
    while matches!(reader.read(&mut buf), Ok(n) if n > 0) {}
}

/// The Unix reader of every pane's terminal: one thread, started with the first pane.
/// Dropped with the server; the thread ends once the terminals it reads have closed.
#[cfg(unix)]
#[derive(Default)]
pub struct Readers(Option<(mpsc::Sender<Source>, Arc<Budget>)>);

/// A pane the Unix reader thread reads.
#[cfg(unix)]
struct Source {
    /// Non-blocking.
    file: Arc<std::fs::File>,
    flow: Arc<Flow>,
    backlog: Backlog,
    tx: SyncSender<Event>,
    id: PaneId,
    generation: u32,
    /// A chunk read and not queued: it waits for a credit.
    chunk: Option<(Vec<u8>, Credit)>,
    held: Option<Held>,
}

/// Bytes after which the Unix reader queues what it has read rather than read on: what is
/// queued before the client's input is handled stays short (a read may still return more).
/// macOS terminals return at most about 1 KiB a read, and there commands waited behind
/// larger batches (measured: a command took about 16 ms with 16 KiB batches and a 64 KiB
/// budget, 6 ms with 1 KiB and 4 KiB, with no loss of throughput); on Linux the smaller
/// values cost throughput and gained nothing.
#[cfg(all(unix, not(target_os = "macos")))]
const COALESCE: usize = 16 * 1024;
#[cfg(target_os = "macos")]
const COALESCE: usize = 1024;

/// A read of fewer bytes than this has caught up with a program that is still writing: the
/// reader queues what it has and polls again, rather than read on for what little has come
/// since (a program that writes a line at a time, as `seq` does to a terminal, would cost a
/// read for every line or so).
#[cfg(unix)]
const SHORT_READ: usize = 256;

/// Bytes of all panes queued to the main loop at which the Unix reader stops reading,
/// until half have been handled: what a client's input and commands wait behind does not
/// grow with the number of panes writing, and the output waits in the terminals, which
/// makes the next reads larger. Smaller on macOS (see [`COALESCE`]).
#[cfg(all(unix, not(target_os = "macos")))]
const BUDGET: usize = 64 * 1024;
#[cfg(target_os = "macos")]
const BUDGET: usize = 4 * 1024;

/// What the Unix reader has queued to the main loop and not seen handled.
#[cfg(unix)]
struct Budget {
    queued: AtomicUsize,
    /// The reader waits for `queued` to fall.
    waiting: std::sync::atomic::AtomicBool,
    waker: Arc<std::fs::File>,
}

#[cfg(unix)]
impl Budget {
    fn handled(&self, bytes: usize) {
        let left = self.queued.fetch_sub(bytes, Ordering::SeqCst) - bytes;
        if left <= BUDGET / 2 && self.waiting.swap(false, Ordering::SeqCst) {
            wake(&self.waker);
        }
    }

    /// Whether the reader is to wait (and be woken).
    fn spent(&self) -> bool {
        if self.queued.load(Ordering::SeqCst) < BUDGET {
            return false;
        }
        self.waiting.store(true, Ordering::SeqCst);
        // (handled meanwhile: nothing will wake it)
        self.queued.load(Ordering::SeqCst) > BUDGET / 2
    }
}

#[cfg(unix)]
impl Readers {
    /// Reads a pane's terminal from now on, sending its output to the main loop.
    pub fn add(&mut self, file: Arc<std::fs::File>, flow: Arc<Flow>, backlog: Backlog, tx: SyncSender<Event>, id: PaneId, generation: u32) -> std::io::Result<()> {
        let (add, budget) = match &self.0 {
            Some(r) => r,
            None => {
                let (add, added) = mpsc::channel();
                let (woken, waker) = wake_pipe()?;
                let budget = Arc::new(Budget { queued: AtomicUsize::new(0), waiting: Default::default(), waker: Arc::new(waker) });
                let b = budget.clone();
                std::thread::Builder::new().name("pane-read".into()).spawn(move || read_panes(added, woken, b))?;
                self.0.insert((add, budget))
            }
        };
        let waker = &budget.waker;
        let _ = flow.wake.set(waker.clone());
        let _ = add.send(Source { file, flow, backlog, tx, id, generation, chunk: None, held: None });
        wake(waker);
        Ok(())
    }
}

#[cfg(unix)]
impl Drop for Readers {
    fn drop(&mut self) {
        if let Some((add, budget)) = self.0.take() {
            drop(add);
            wake(&budget.waker);
        }
    }
}

/// A pipe, both ends non-blocking, to end the reader thread's poll.
#[cfg(unix)]
fn wake_pipe() -> std::io::Result<(std::fs::File, std::fs::File)> {
    use std::os::fd::FromRawFd;
    let mut fds = [0; 2];
    // SAFETY: pipe fills two descriptors, owned from here on
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let ends = unsafe { (std::fs::File::from_raw_fd(fds[0]), std::fs::File::from_raw_fd(fds[1])) };
    for fd in fds {
        // SAFETY: just opened. (CLOEXEC: the panes' programs do not get the pipe.)
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        set_nonblocking(fd)?;
    }
    Ok(ends)
}

#[cfg(unix)]
fn set_nonblocking(fd: std::os::fd::RawFd) -> std::io::Result<()> {
    // SAFETY: fcntl on an open descriptor
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Wakes the reader thread. (A full pipe has woken it already.)
#[cfg(unix)]
fn wake(pipe: &std::fs::File) {
    let _ = std::io::Write::write(&mut &*pipe, &[0]);
}

/// The Unix reader thread.
#[cfg(unix)]
fn read_panes(added: mpsc::Receiver<Source>, woken: std::fs::File, budget: Arc<Budget>) {
    use std::os::fd::AsRawFd;
    let mut panes: Vec<Source> = Vec::new();
    // one buffer for all panes
    let mut buf = vec![0u8; 64 * 1024];
    let mut fds: Vec<libc::pollfd> = Vec::new();
    // the pane each of fds[1..] is for
    let mut polled: Vec<usize> = Vec::new();
    let poll_for = |fd: std::os::fd::RawFd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    let mut open = true;
    // where a round of reads begins, so that the budget does not favour the first panes
    let mut turn = 0;
    loop {
        loop {
            match added.try_recv() {
                Ok(p) => panes.push(p),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    open = false;
                    break;
                }
            }
        }
        if !open && panes.is_empty() {
            return;
        }
        fds.clear();
        polled.clear();
        fds.push(poll_for(woken.as_raw_fd()));
        let mut i = 0;
        while i < panes.len() {
            let p = &mut panes[i];
            if p.chunk.is_some() {
                // a chunk waits for a credit
                if !p.flow.go_on_or_park(true) {
                    i += 1;
                    continue;
                }
                if !p.send(&budget) {
                    panes.swap_remove(i);
                    continue;
                }
            }
            // (not paused: let go of what the main loop would wait for otherwise)
            if p.flow.go_on_or_park(false) {
                // a pane that has gone is read to its end all the same: a process is not
                // left blocked
                p.flow.begin_read();
                fds.push(poll_for(p.file.as_raw_fd()));
                polled.push(i);
            } else {
                p.held = None;
            }
            i += 1;
        }
        // (the panes are left in their terminals while too much is queued)
        if budget.spent() {
            fds.truncate(1);
            polled.clear();
        }
        // Output held on is let go when the reader has to wait for its terminal.
        let mut n = 0;
        if polled.iter().any(|&i| panes[i].held.is_some()) {
            // SAFETY: fds.len() pollfds
            n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, 0) };
            if n >= 0 {
                for (f, &i) in fds[1..].iter().zip(&polled) {
                    if f.revents == 0 {
                        panes[i].held = None;
                    }
                }
            }
        }
        if n == 0 {
            // SAFETY: fds.len() pollfds
            n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) };
        }
        if n < 0 {
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                std::thread::sleep(Duration::from_millis(10));
            }
            continue;
        }
        if fds[0].revents != 0 {
            while matches!((&woken).read(&mut buf), Ok(n) if n > 0) {}
        }
        let mut gone: Vec<usize> = Vec::new();
        turn += 1;
        for k in 0..polled.len() {
            let k = (turn + k) % polled.len();
            let i = polled[k];
            if fds[1 + k].revents == 0 {
                continue;
            }
            if budget.queued.load(Ordering::SeqCst) >= BUDGET {
                break;
            }
            if !panes[i].read(&mut buf, &budget) {
                gone.push(i);
            }
        }
        gone.sort_unstable();
        // from the last, as swap_remove moves it
        for i in gone.into_iter().rev() {
            panes.swap_remove(i);
        }
    }
}

#[cfg(unix)]
impl Source {
    /// Reads what the terminal has and queues it, or keeps it to wait for a credit.
    /// False once the pane is finished with.
    fn read(&mut self, buf: &mut [u8], budget: &Arc<Budget>) -> bool {
        self.flow.set_reading(false);
        let (mut n, mut end) = (0, false);
        loop {
            match (&*self.file).read(&mut buf[n..]) {
                Ok(0) => end = true,
                Ok(got) => {
                    n += got;
                    if got >= SHORT_READ && n < COALESCE {
                        continue;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => end = e.kind() != std::io::ErrorKind::WouldBlock,
            }
            break;
        }
        if n == 0 {
            if end {
                self.flow.end_read(false);
            }
            return !end;
        }
        // (an end after output is read again, on the next turn)
        let Some(credit) = self.flow.end_read(true) else { return true };
        self.held.get_or_insert_with(|| self.backlog.hold());
        self.chunk = Some((buf[..n].to_vec(), credit));
        !self.flow.go_on_or_park(true) || self.send(budget)
    }

    /// Queues the chunk kept. False once the main loop has gone.
    fn send(&mut self, budget: &Arc<Budget>) -> bool {
        let Some((data, mut credit)) = self.chunk.take() else { return true };
        // (a pane that has gone: thrown away)
        if self.flow.lock().closed {
            self.held = None;
            return true;
        }
        let more = Pending { fd: Some(self.file.clone()) }.any();
        budget.queued.fetch_add(data.len(), Ordering::SeqCst);
        credit.queued = Some((budget.clone(), data.len()));
        let ev = Event::PaneData(self.id, self.generation, data, credit);
        match queue(&self.tx, ev, self.held.take(), &self.backlog, more) {
            Some(h) => self.held = h,
            None => return false,
        }
        true
    }
}

/// Opens a pane's terminal for reading: the reader thread's end and the child waiter's
/// [`Pending`]. On Unix both use one duplicate of the master, as many descriptors as a
/// plain reader, and the terminal is made non-blocking (the writer too, which shares it;
/// tmux's is, spawn_pane).
#[cfg(unix)]
pub fn open(master: &dyn portable_pty::MasterPty) -> Result<(Arc<std::fs::File>, Pending), String> {
    use std::os::fd::BorrowedFd;
    let fd = master.as_raw_fd().ok_or("no descriptor for the terminal")?;
    // SAFETY: the master is open for the duration of this call; the message is
    // portable-pty's (try_clone_reader)
    let dup = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned().map_err(|_| format!("dup of fd {fd} failed"))?;
    set_nonblocking(fd).map_err(|e| e.to_string())?;
    let file = Arc::new(std::fs::File::from(dup));
    Ok((file.clone(), Pending { fd: Some(file) }))
}

#[cfg(windows)]
pub fn open(master: &dyn portable_pty::MasterPty) -> Result<(Box<dyn Read + Send>, Pending), String> {
    let reader = master.try_clone_reader().map_err(|e| e.to_string())?;
    // PeekNamedPipe on ConPTY's output pipe would wait for the reader's pending
    // synchronous read (they share a file object), and portable-pty does not expose the
    // handle: Flow::settle goes by the reader alone.
    Ok((reader, Pending {}))
}

#[cfg(all(unix, test))]
struct PtyReader(Arc<std::fs::File>);

#[cfg(all(unix, test))]
impl Read for PtyReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        (&*self.0).read(buf)
    }
}

/// Whether bytes are waiting in a pane's terminal, for [`Flow::settle`] and the reader.
#[derive(Clone)]
pub struct Pending {
    /// The reader's pty master, for poll and FIONREAD.
    #[cfg(unix)]
    fd: Option<Arc<std::fs::File>>,
}

impl Pending {
    /// Before a read: returns once the terminal has output (or has closed). The reader
    /// counts as waiting for output, for [`Flow::settle`], only while it has none to
    /// read: so a read that took the last bytes is never mistaken for an idle reader. A
    /// `held` chunk is let go when the reader has to wait.
    #[cfg(any(windows, test))]
    fn wait_output(&self, flow: &Flow, held: &mut Option<Held>) {
        #[cfg(unix)]
        if let Some(fd) = &self.fd {
            let ready = match poll_in(fd, 0) {
                Some(false) => {
                    *held = None;
                    poll_in(fd, -1)
                }
                ready => ready,
            };
            if ready.is_some() {
                flow.set_reading(false);
                return;
            }
        }
        // the read waits, and counts as waiting for output
        let _ = flow;
        *held = None;
    }

    fn any(&self) -> bool {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let Some(fd) = &self.fd else { return false };
            let mut n: libc::c_int = 0;
            // SAFETY: FIONREAD writes one int
            unsafe { libc::ioctl(fd.as_raw_fd(), libc::FIONREAD, &mut n) == 0 && n > 0 }
        }
        #[cfg(windows)]
        {
            false
        }
    }
}

/// Whether the terminal has output to read (or has closed), waiting up to `timeout`
/// milliseconds (-1: no limit). None if it cannot be polled: the read is left to wait
/// (and to report any error).
#[cfg(all(unix, test))]
fn poll_in(fd: &std::fs::File, timeout: libc::c_int) -> Option<bool> {
    use std::os::fd::AsRawFd;
    let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    loop {
        // SAFETY: one pollfd
        match unsafe { libc::poll(&mut p, 1, timeout) } {
            0 => return Some(false),
            n if n > 0 => return (p.revents & libc::POLLNVAL == 0).then_some(true),
            _ if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted => return None,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    // the quiet time is long against the tests' own sleeps, for a loaded machine
    const SLOW: Timing = Timing { quiet: Duration::from_millis(600), stall: Duration::from_secs(5), cap: Duration::from_secs(10) };

    /// Reads `CREDITS` chunks the main loop has not handled yet, then a fifth.
    fn queue_four_and_read_a_fifth(flow: &Arc<Flow>) -> (Vec<Credit>, Credit) {
        let credits: Vec<_> = (0..CREDITS).map(|_| {
            assert!(flow.begin_read());
            let c = flow.end_read(true).unwrap();
            assert!(flow.wait_credit());
            c
        }).collect();
        assert!(flow.begin_read(), "the reader reads on with four chunks queued");
        (credits, flow.end_read(true).unwrap())
    }

    #[test]
    fn a_reader_holds_a_fifth_chunk_until_one_is_handled() {
        let (out, flow) = Output::new();
        let (mut credits, fifth) = queue_four_and_read_a_fifth(&flow);
        let (done_tx, done) = std::sync::mpsc::channel();
        let f = flow.clone();
        thread::spawn(move || done_tx.send(f.wait_credit()).unwrap());
        assert!(done.recv_timeout(Duration::from_millis(100)).is_err(), "a fifth chunk must wait");
        credits.pop(); // the main loop handled one
        assert!(done.recv_timeout(Duration::from_secs(5)).unwrap());
        drop((credits, fifth));
        assert_eq!(flow.lock().in_flight, 0);
        drop(out);
    }

    #[test]
    fn a_reader_stops_waiting_and_drains_once_the_pane_goes() {
        let (out, flow) = Output::new();
        let (credits, fifth) = queue_four_and_read_a_fifth(&flow);
        let (done_tx, done) = std::sync::mpsc::channel();
        let f = flow.clone();
        thread::spawn(move || done_tx.send(f.wait_credit()).unwrap());
        assert!(done.recv_timeout(Duration::from_millis(50)).is_err());
        drop(out);
        assert!(!done.recv_timeout(Duration::from_secs(5)).unwrap(), "no credit once the pane is gone");
        assert!(!flow.begin_read());
        // a read in progress when the pane goes is not sent
        assert!(flow.end_read(true).is_none());
        drop((credits, fifth));
        assert_eq!(flow.lock().in_flight, 0);
    }

    #[test]
    fn the_reader_drains_its_terminal_after_the_pane_goes() {
        let (out, flow) = Output::new();
        let (tx, rx) = std::sync::mpsc::sync_channel(64);
        let data = vec![b'x'; 64 * 1024 * 10];
        let read = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        struct Src(Vec<u8>, usize, Arc<std::sync::atomic::AtomicUsize>);
        impl Read for Src {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = buf.len().min(self.0.len() - self.1).min(64 * 1024);
                buf[..n].copy_from_slice(&self.0[self.1..self.1 + n]);
                self.1 += n;
                self.2.fetch_add(n, Ordering::SeqCst);
                Ok(n)
            }
        }
        let src = Src(data, 0, read.clone());
        let backlog = Backlog::default();
        let b = backlog.clone();
        let none = Pending {
            #[cfg(unix)]
            fd: None,
        };
        let reader = thread::spawn(move || read_pane(Box::new(src), none, flow, b, tx, 1, 0));
        // four chunks reach the queue, then the reader waits holding a fifth
        let mut got = Vec::new();
        for _ in 0..CREDITS {
            got.push(rx.recv_timeout(Duration::from_secs(5)).unwrap());
        }
        thread::sleep(Duration::from_millis(50));
        assert_eq!(read.load(Ordering::SeqCst), (CREDITS + 1) * 64 * 1024);
        assert!(rx.try_recv().is_err());
        assert!(backlog.any(), "the main loop sees the chunk held");
        // handling one lets the held chunk through
        got.pop();
        got.push(rx.recv_timeout(Duration::from_secs(5)).unwrap());
        thread::sleep(Duration::from_millis(50));
        assert_eq!(read.load(Ordering::SeqCst), (CREDITS + 2) * 64 * 1024);
        assert!(backlog.any());
        drop(out);
        reader.join().unwrap();
        assert_eq!(read.load(Ordering::SeqCst), 10 * 64 * 1024, "read to the end");
        assert!(rx.try_recv().is_err(), "nothing sent once the pane is gone");
        assert!(!backlog.any());
        drop(got);
    }

    /// A source of `n` chunks of 64 KiB, counting what is read.
    struct Chunks(usize, Arc<std::sync::atomic::AtomicUsize>);
    impl Read for Chunks {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0 == 0 {
                return Ok(0);
            }
            self.0 -= 1;
            self.1.fetch_add(1, Ordering::SeqCst);
            buf[..64 * 1024].fill(b'x');
            Ok(64 * 1024)
        }
    }

    fn no_pending() -> Pending {
        Pending {
            #[cfg(unix)]
            fd: None,
        }
    }

    #[test]
    fn a_paused_reader_does_not_read_until_it_is_resumed() {
        let (out, flow) = Output::new();
        let (tx, rx) = std::sync::mpsc::sync_channel(64);
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let src = Chunks(8, reads.clone());
        let (f, r) = (flow.clone(), no_pending());
        out.set_paused(true);
        assert!(out.paused());
        let reader = thread::spawn(move || read_pane(Box::new(src), r, f, Backlog::default(), tx, 1, 0));
        thread::sleep(Duration::from_millis(150));
        assert_eq!(reads.load(Ordering::SeqCst), 0, "a paused pane is not read");
        assert!(rx.try_recv().is_err());
        out.set_paused(false);
        // all eight chunks come, the main loop handling each (a credit is given back)
        for _ in 0..8 {
            let Ok(Event::PaneData(_, _, data, _credit)) = rx.recv_timeout(Duration::from_secs(5)) else { panic!("no output") };
            assert_eq!(data.len(), 64 * 1024);
        }
        reader.join().unwrap();
        drop(out);
    }

    #[test]
    fn a_reader_paused_after_a_chunk_stops_there_and_ends_with_the_pane() {
        let (out, flow) = Output::new();
        let (tx, rx) = std::sync::mpsc::sync_channel(64);
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let src = Chunks(100, reads.clone());
        let (f, r) = (flow.clone(), no_pending());
        let reader = thread::spawn(move || read_pane(Box::new(src), r, f, Backlog::default(), tx, 1, 0));
        let Ok(Event::PaneData(_, _, _, first)) = rx.recv_timeout(Duration::from_secs(5)) else { panic!("no output") };
        out.set_paused(true);
        drop(first);
        // at most one more chunk was already on its way
        thread::sleep(Duration::from_millis(150));
        let n = reads.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(150));
        assert_eq!(reads.load(Ordering::SeqCst), n);
        assert!(n < 100);
        // the pane goes while paused: the reader drains the terminal and ends
        drop(out);
        reader.join().unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), 100);
    }

    #[cfg(unix)]
    #[test]
    fn settle_of_a_paused_pane_waits_for_the_output_the_terminal_holds() {
        use std::io::Write;
        use std::os::fd::FromRawFd;
        let mut fds = [0; 2];
        // SAFETY: two descriptors
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: just opened, owned here
        let (r, mut w) = unsafe { (std::fs::File::from_raw_fd(fds[0]), std::fs::File::from_raw_fd(fds[1])) };
        let pending = Pending { fd: Some(Arc::new(r)) };
        let (_out, flow) = Output::new();
        // the pane's program has exited, the reader is paused with a read behind it
        w.write_all(b"unread").unwrap();
        flow.set_paused(true);
        let short = Timing { quiet: Duration::from_millis(2), stall: Duration::from_millis(100), cap: Duration::from_millis(300) };
        let (f, p) = (flow.clone(), pending.clone());
        let start = Instant::now();
        let waiter = thread::spawn(move || {
            f.settle_with(|| p.any(), short);
            Instant::now()
        });
        // well past the stall and the cap: still waiting, as tmux waits for the terminal
        thread::sleep(Duration::from_millis(700));
        assert!(!waiter.is_finished(), "settled with output unread");
        // the terminal is read (the pane resumed and its reader took it)
        let mut buf = [0u8; 16];
        assert_eq!(std::io::Read::read(&mut &*pending.fd.clone().unwrap(), &mut buf).unwrap(), 6);
        let settled = waiter.join().unwrap();
        assert!(settled - start >= Duration::from_millis(700) && settled - start < Duration::from_secs(5));
        // and with nothing in the terminal a paused pane settles at once
        let begun = Instant::now();
        flow.settle_with(|| pending.any(), SLOW);
        assert!(begun.elapsed() < Duration::from_secs(2));
    }

    /// A pane of the Unix reader thread on a pipe: the write end, and what it queues.
    #[cfg(unix)]
    fn mux_pane(readers: &mut Readers, backlog: &Backlog, tx: &SyncSender<Event>, id: PaneId) -> (std::fs::File, Output, Arc<Flow>) {
        let (r, w) = wake_pipe().unwrap();
        // (the writer blocks, as a program's write does)
        use std::os::fd::AsRawFd;
        // SAFETY: fcntl on an open descriptor
        unsafe { libc::fcntl(w.as_raw_fd(), libc::F_SETFL, 0) };
        let (out, flow) = Output::new();
        readers.add(Arc::new(r), flow.clone(), backlog.clone(), tx.clone(), id, 0).unwrap();
        (w, out, flow)
    }

    #[cfg(unix)]
    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(5), "{what}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[cfg(unix)]
    fn output(rx: &mpsc::Receiver<Event>) -> (PaneId, Vec<u8>, Credit) {
        let Ok(Event::PaneData(id, _, data, credit)) = rx.recv_timeout(Duration::from_secs(5)) else { panic!("no output") };
        (id, data, credit)
    }

    #[cfg(unix)]
    #[test]
    fn the_unix_reader_holds_a_fifth_chunk_and_goes_on_with_the_other_panes() {
        let (tx, rx) = std::sync::mpsc::sync_channel(64);
        let (mut readers, backlog) = (Readers::default(), Backlog::default());
        let (mut a, _out_a, flow_a) = mux_pane(&mut readers, &backlog, &tx, 1);
        let (mut b, _out_b, _) = mux_pane(&mut readers, &backlog, &tx, 2);
        wait_for("reading", || flow_a.lock().reading);
        let mut credits = Vec::new();
        for n in 1..=CREDITS {
            a.write_all(b"x").unwrap();
            let (id, data, credit) = output(&rx);
            assert_eq!((id, data.as_slice()), (1, &b"x"[..]), "chunk {n}");
            credits.push(credit);
        }
        a.write_all(b"fifth").unwrap();
        wait_for("held", || flow_a.lock().in_flight == CREDITS + 1 && backlog.any());
        a.write_all(b"sixth").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err(), "a fifth chunk must wait");
        b.write_all(b"other").unwrap();
        let (id, data, _other) = output(&rx);
        assert_eq!((id, data.as_slice()), (2, &b"other"[..]));
        credits.pop(); // the main loop handled one
        let (_, data, fifth) = output(&rx);
        assert_eq!(data, b"fifth");
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err(), "a sixth chunk must wait");
        drop((credits, fifth));
        assert_eq!(output(&rx).1, b"sixth");
    }

    #[cfg(unix)]
    #[test]
    fn the_unix_reader_stops_while_too_much_is_queued_for_the_main_loop() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1024);
        let (mut readers, backlog) = (Readers::default(), Backlog::default());
        const PANES: usize = 8;
        let each = 2 * COALESCE;
        let panes: Vec<_> = (0..PANES).map(|id| mux_pane(&mut readers, &backlog, &tx, id as PaneId)).collect();
        let writers: Vec<_> = panes.into_iter().map(|(mut w, out, _)| {
            thread::spawn(move || {
                w.write_all(&vec![b'x'; each]).unwrap();
                (w, out)
            })
        }).collect();
        // nothing handled: what is queued stays near the budget, whatever the panes write
        thread::sleep(Duration::from_millis(200));
        let queued: Vec<_> = rx.try_iter().collect();
        let bytes = |e: &Event| if let Event::PaneData(_, _, data, _) = e { data.len() } else { 0 };
        let mut total: usize = queued.iter().map(bytes).sum();
        // (the chunk that reaches the budget may pass it by one read)
        assert!(total >= BUDGET / 2 && total < BUDGET + 64 * 1024, "{total} bytes queued");
        assert!(total < PANES * each);
        // handled, the reader goes on
        drop(queued);
        while total < PANES * each {
            total += bytes(&rx.recv_timeout(Duration::from_secs(5)).expect("the reader stayed stopped"));
        }
        for w in writers {
            w.join().unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_unix_reader_stops_at_a_paused_pane_and_reads_on_when_it_is_resumed() {
        let (tx, rx) = std::sync::mpsc::sync_channel(64);
        let (mut readers, backlog) = (Readers::default(), Backlog::default());
        let (mut a, out, flow) = mux_pane(&mut readers, &backlog, &tx, 1);
        wait_for("reading", || flow.lock().reading);
        out.set_paused(true);
        // the read the reader was already waiting in takes this, as a thread's did
        a.write_all(b"one").unwrap();
        assert_eq!(output(&rx).1, b"one");
        a.write_all(b"two").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err(), "read while paused");
        assert!(!backlog.any(), "nothing held by a paused reader");
        out.set_paused(false);
        assert_eq!(output(&rx).1, b"two");
    }

    #[cfg(unix)]
    #[test]
    fn the_unix_reader_reads_a_terminal_to_its_end_after_the_pane_goes() {
        let (tx, rx) = std::sync::mpsc::sync_channel(64);
        let (mut readers, backlog) = (Readers::default(), Backlog::default());
        let (mut a, out, flow) = mux_pane(&mut readers, &backlog, &tx, 1);
        drop(out);
        // far more than a pipe holds: it must be read
        a.write_all(&vec![b'x'; 1 << 20]).unwrap();
        drop(a);
        wait_for("dropped", || Arc::strong_count(&flow) == 1);
        assert!(rx.try_recv().is_err() && !backlog.any());
        assert_eq!(flow.lock().in_flight, 0);
    }

    #[cfg(unix)]
    #[test]
    fn the_unix_reader_reports_the_end_after_the_last_output() {
        let (tx, rx) = std::sync::mpsc::sync_channel(64);
        let (mut readers, backlog) = (Readers::default(), Backlog::default());
        let (mut a, _out, flow) = mux_pane(&mut readers, &backlog, &tx, 1);
        a.write_all(b"last").unwrap();
        drop(a);
        let (_, data, credit) = output(&rx);
        assert_eq!(data, b"last");
        wait_for("eof", || flow.lock().eof);
        assert!(!backlog.any());
        drop(credit);
        flow.settle_with(|| false, SLOW);
    }

    #[test]
    fn a_burst_takes_the_output_a_reader_holds_up_to_its_deadline() {
        use super::super::next_in_burst;
        let (tx, rx) = std::sync::mpsc::sync_channel(64);
        let backlog = Backlog::default();
        // nothing queued or held: the burst ends at once
        let start = Instant::now();
        assert!(next_in_burst(&rx, &backlog, start + Duration::from_secs(10)).is_none());
        assert!(start.elapsed() < Duration::from_secs(2));

        // a reader holds a chunk: it is part of the burst
        let (held_tx, held) = std::sync::mpsc::channel();
        let (b, t) = (backlog.clone(), tx.clone());
        let sender = thread::spawn(move || {
            let _held = b.hold();
            held_tx.send(()).unwrap();
            thread::sleep(Duration::from_millis(50));
            t.send(Event::ClientGone(7)).unwrap();
        });
        held.recv().unwrap();
        let got = next_in_burst(&rx, &backlog, Instant::now() + Duration::from_secs(10));
        assert!(matches!(got, Some(Event::ClientGone(7))));
        sender.join().unwrap();
        assert!(!backlog.any());

        // ...but not past the deadline
        let _held = backlog.hold();
        let start = Instant::now();
        assert!(next_in_burst(&rx, &backlog, start + Duration::from_millis(100)).is_none());
        let took = start.elapsed();
        assert!(took >= Duration::from_millis(100) && took < Duration::from_secs(5), "{took:?}");
        drop(tx);
    }

    // A Unix reader polls first: it counts as waiting for output only while it has none.
    #[cfg(unix)]
    #[test]
    fn a_reader_waits_for_output_in_a_poll_and_not_while_it_reads() {
        use std::io::Write;
        use std::os::fd::FromRawFd;
        let mut fds = [0; 2];
        // SAFETY: two descriptors
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: just opened, owned here
        let (r, mut w) = unsafe { (std::fs::File::from_raw_fd(fds[0]), std::fs::File::from_raw_fd(fds[1])) };
        let r = Arc::new(r);
        let (out, flow) = Output::new();
        let (tx, rx) = std::sync::mpsc::sync_channel(64);
        let backlog = Backlog::default();
        let (f, b, more) = (flow.clone(), backlog.clone(), Pending { fd: Some(r.clone()) });
        let reader = thread::spawn(move || read_pane(Box::new(PtyReader(r)), more, f, b, tx, 1, 0));
        let start = Instant::now();
        while !flow.lock().reading {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!backlog.any(), "nothing held while the terminal has nothing");
        w.write_all(b"abc").unwrap();
        let Ok(Event::PaneData(_, _, data, credit)) = rx.recv_timeout(Duration::from_secs(5)) else { panic!("no output") };
        assert_eq!(data, b"abc");
        assert_eq!(flow.lock().in_flight, 1);
        drop(credit);
        drop(w);
        reader.join().unwrap();
        assert!(flow.lock().eof && !backlog.any());
        drop(out);
    }

    #[test]
    fn settle_waits_for_the_main_loop_to_handle_what_was_read() {
        let (_out, flow) = Output::new();
        assert!(flow.begin_read());
        let credit = flow.end_read(true).unwrap();
        assert!(flow.begin_read()); // the reader waits in its next read
        let f = flow.clone();
        let start = Instant::now();
        let waiter = thread::spawn(move || {
            f.settle_with(|| false, Timing { quiet: Duration::from_millis(5), ..SLOW });
            Instant::now()
        });
        thread::sleep(Duration::from_millis(100));
        let handled = Instant::now();
        drop(credit);
        let settled = waiter.join().unwrap();
        assert!(settled >= handled, "settled {:?} before the chunk was handled", handled - start);
        assert!(settled - handled < Duration::from_secs(2));
    }

    #[test]
    fn settle_waits_while_the_kernel_holds_output() {
        let (_out, flow) = Output::new();
        assert!(flow.begin_read());
        let pending = Arc::new(AtomicBool::new(true));
        let (f, p) = (flow.clone(), pending.clone());
        let waiter = thread::spawn(move || {
            f.settle_with(|| p.load(Ordering::SeqCst), Timing { quiet: Duration::from_millis(5), ..SLOW });
            Instant::now()
        });
        thread::sleep(Duration::from_millis(100));
        let drained = Instant::now();
        pending.store(false, Ordering::SeqCst);
        assert!(waiter.join().unwrap() >= drained);
    }

    // The race the quiet time closes: the reader's read has taken the last bytes from the
    // kernel (nothing pending) but the reader has not counted the chunk yet.
    #[test]
    fn settle_does_not_miss_a_read_that_has_returned_but_is_not_counted_yet() {
        let (_out, flow) = Output::new();
        assert!(flow.begin_read());
        let pending = Arc::new(AtomicBool::new(true));
        let (f, p) = (flow.clone(), pending.clone());
        let waiter = thread::spawn(move || {
            f.settle_with(|| p.load(Ordering::SeqCst), SLOW);
            Instant::now()
        });
        thread::sleep(Duration::from_millis(30));
        pending.store(false, Ordering::SeqCst); // the read returned with the last bytes
        thread::sleep(Duration::from_millis(20));
        let credit = flow.end_read(true).unwrap(); // ...and is counted, within the quiet time
        assert!(flow.begin_read());
        thread::sleep(Duration::from_millis(100));
        let handled = Instant::now();
        drop(credit);
        assert!(waiter.join().unwrap() >= handled);
    }

    #[test]
    fn settle_returns_at_end_of_file_or_when_the_pane_goes() {
        // end of file: done once the last chunk is handled, whatever is pending
        let (_out, flow) = Output::new();
        assert!(flow.begin_read());
        let credit = flow.end_read(true).unwrap();
        assert!(flow.begin_read());
        assert!(flow.end_read(false).is_none());
        let f = flow.clone();
        let waiter = thread::spawn(move || {
            f.settle_with(|| true, SLOW);
            Instant::now()
        });
        thread::sleep(Duration::from_millis(50));
        let handled = Instant::now();
        drop(credit);
        let settled = waiter.join().unwrap();
        assert!(settled >= handled && settled - handled < Duration::from_secs(2));

        // the pane has gone (kill-pane, respawn-pane): nothing to wait for
        let (out, flow) = Output::new();
        assert!(flow.begin_read());
        let _never = flow.end_read(true).unwrap();
        let f = flow.clone();
        let waiter = thread::spawn(move || {
            f.settle_with(|| true, SLOW);
            Instant::now()
        });
        thread::sleep(Duration::from_millis(50));
        let gone = Instant::now();
        drop(out);
        let settled = waiter.join().unwrap();
        assert!(settled >= gone && settled - gone < Duration::from_secs(2));
    }

    /// A reader that has not had the cpu to take what the terminal holds is no stalled
    /// main loop: only the cap ends the wait (ai-run -w lost the output of `echo kept` to
    /// the stall on a loaded machine).
    #[cfg(unix)]
    #[test]
    fn settle_waits_past_the_stall_for_bytes_the_reader_has_not_taken() {
        use std::io::Write;
        use std::os::fd::FromRawFd;
        let mut fds = [0; 2];
        // SAFETY: two descriptors
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: just opened, owned here
        let (r, mut w) = unsafe { (std::fs::File::from_raw_fd(fds[0]), std::fs::File::from_raw_fd(fds[1])) };
        let pending = Pending { fd: Some(Arc::new(r)) };
        let (_out, flow) = Output::new();
        w.write_all(b"kept").unwrap();
        let start = Instant::now();
        flow.settle_with(|| pending.any(), Timing { quiet: Duration::from_millis(2), stall: Duration::from_millis(100), cap: Duration::from_millis(600) });
        assert!(start.elapsed() >= Duration::from_millis(550), "gave up after {:?}", start.elapsed());
    }

    #[test]
    fn settle_gives_up_when_nothing_moves_or_output_never_ends() {
        let (_out, flow) = Output::new();
        assert!(flow.begin_read());
        let _stuck = flow.end_read(true).unwrap(); // the main loop never handles it
        let start = Instant::now();
        flow.settle_with(|| true, Timing { quiet: Duration::from_millis(2), stall: Duration::from_millis(100), cap: Duration::from_secs(10) });
        let took = start.elapsed();
        assert!(took >= Duration::from_millis(100) && took < Duration::from_secs(5), "{took:?}");

        // a background process that keeps writing: the cap ends the wait
        let (_out, flow) = Output::new();
        let f = flow.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let writer = thread::spawn(move || {
            while !s.load(Ordering::SeqCst) && f.begin_read() {
                let c = f.end_read(true);
                thread::sleep(Duration::from_millis(1));
                drop(c);
            }
        });
        let start = Instant::now();
        // (no stall: the writer may not get the cpu for a while)
        flow.settle_with(|| true, Timing { quiet: Duration::from_millis(2), stall: Duration::from_secs(3), cap: Duration::from_millis(300) });
        let took = start.elapsed();
        stop.store(true, Ordering::SeqCst);
        writer.join().unwrap();
        assert!(took >= Duration::from_millis(300) && took < Duration::from_secs(5), "{took:?}");
    }
}
