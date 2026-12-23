//! What is written to a pane's terminal (tmux's bufferevent_write on wp->event): typed
//! keys, pastes and the replies to the program's queries, in order, without the main loop
//! ever waiting for a program that does not read.
//!
//! On Unix the terminal is non-blocking ([`super::flow::open`]): what it takes at once is
//! written by the caller, and only what it does not take starts the pane's writer thread,
//! which every later write then goes through. A ConPTY write blocks, so on Windows the
//! thread is there from the start.

use std::io::Write;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

enum State {
    /// No writer thread: the caller writes.
    #[cfg(unix)]
    Direct(Box<dyn Write + Send>, std::os::fd::RawFd),
    /// The writer thread's queue.
    Queued(Sender<Vec<u8>>),
    /// The terminal cannot be written.
    #[cfg(unix)]
    Closed,
}

/// A pane's input, shared with pipe-pane -I.
#[derive(Clone)]
pub struct PaneInput(Arc<Mutex<State>>);

impl PaneInput {
    /// `fd` is the pane's terminal master (Unix), open as long as `writer` is.
    #[cfg(unix)]
    pub fn new(writer: Box<dyn Write + Send>, fd: std::os::fd::RawFd) -> Self {
        PaneInput(Arc::new(Mutex::new(State::Direct(writer, fd))))
    }

    #[cfg(windows)]
    pub fn new(writer: Box<dyn Write + Send>) -> Self {
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let mut writer = writer;
        std::thread::spawn(move || {
            for data in rx {
                if writer.write_all(&data).and_then(|_| writer.flush()).is_err() {
                    break;
                }
            }
        });
        tx.into()
    }

    /// Writes `data` after everything sent before. False once the terminal cannot be
    /// written.
    pub fn send(&self, data: Vec<u8>) -> bool {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *state {
            State::Queued(tx) => tx.send(data).is_ok(),
            #[cfg(unix)]
            State::Closed => false,
            #[cfg(unix)]
            State::Direct(writer, fd) => {
                let fd = *fd;
                let done = match write_some(writer, &data) {
                    Some(done) => done,
                    None => {
                        *state = State::Closed;
                        return false;
                    }
                };
                if done < data.len() {
                    let State::Direct(writer, _) = std::mem::replace(&mut *state, State::Closed) else { unreachable!() };
                    let (tx, rx) = mpsc::channel::<Vec<u8>>();
                    let _ = tx.send(data[done..].to_vec());
                    if std::thread::Builder::new().name("pane-write".into()).spawn(move || write_queue(writer, fd, rx)).is_err() {
                        return false;
                    }
                    *state = State::Queued(tx);
                }
                true
            }
        }
    }
}

impl From<Sender<Vec<u8>>> for PaneInput {
    fn from(tx: Sender<Vec<u8>>) -> Self {
        PaneInput(Arc::new(Mutex::new(State::Queued(tx))))
    }
}

/// Writes what the terminal takes now: the bytes written, or None on an error.
#[cfg(unix)]
fn write_some(writer: &mut dyn Write, data: &[u8]) -> Option<usize> {
    let mut done = 0;
    while done < data.len() {
        match writer.write(&data[done..]) {
            Ok(0) => return None,
            Ok(n) => done += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(_) => return None,
        }
    }
    Some(done)
}

/// The Unix writer thread: waits for the terminal to take more.
#[cfg(unix)]
fn write_queue(mut writer: Box<dyn Write + Send>, fd: std::os::fd::RawFd, rx: mpsc::Receiver<Vec<u8>>) {
    for data in rx {
        let mut done = 0;
        while done < data.len() {
            match write_some(&mut writer, &data[done..]) {
                Some(n) => done += n,
                None => return,
            }
            if done < data.len() {
                let mut p = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
                // SAFETY: one pollfd; fd stays open while the writer lives
                unsafe { libc::poll(&mut p, 1, -1) };
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    #[test]
    fn what_a_program_has_not_read_waits_in_order_without_blocking_the_sender() {
        let (w, mut r) = UnixStream::pair().unwrap();
        w.set_nonblocking(true).unwrap();
        let fd = w.as_raw_fd();
        let input = PaneInput::new(Box::new(w), fd);
        assert!(input.send(b"first".to_vec()));
        assert!(matches!(*input.0.lock().unwrap(), State::Direct(..)), "no thread while it is taken");
        // far more than the socket holds, and more behind it
        let big: Vec<u8> = (0..4 << 20).map(|i| (i % 251) as u8).collect();
        assert!(input.send(big.clone()));
        assert!(matches!(*input.0.lock().unwrap(), State::Queued(..)));
        assert!(input.send(b"last".to_vec()));
        drop(input);
        let mut got = Vec::new();
        r.read_to_end(&mut got).unwrap();
        assert!(got == [b"first".to_vec(), big, b"last".to_vec()].concat());
    }

    #[test]
    fn a_terminal_that_cannot_be_written_refuses_input() {
        let (w, r) = UnixStream::pair().unwrap();
        drop(r);
        w.set_nonblocking(true).unwrap();
        let fd = w.as_raw_fd();
        let input = PaneInput::new(Box::new(w), fd);
        assert!(!input.send(b"x".to_vec()));
        assert!(!input.send(b"y".to_vec()));
    }
}
