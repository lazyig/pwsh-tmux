//! The echo of typed input ends the main loop's output-coalescing burst early.
//!
//! The main loop handles the events that follow the one it woke for, for up to [`BURST`]
//! while pane readers hold more output (see `next_in_burst`), and then renders once. tmux
//! 3.8 has no such burst: window.c reads one chunk per pane per loop and server_loop
//! redraws every iteration. The burst saves renders while output streams, but it also
//! holds back the echo of a key by up to [`BURST`]. So when a pane that typed input was
//! written to sends output (its echo, most likely), the burst ends there and the echo is
//! drawn at once. At most one burst ends at once in [`EARLY_GAP`]: an echo that comes
//! sooner ends its burst when the gap is up, so a stream of keys and echoes in a busy pane
//! cannot make every event a render.
//!
//! A render deferred for a client whose output has not drained (block.rs) does not show
//! the echo: the Drained event that lets that client render next ends its burst too.

use super::PaneId;
use std::time::{Duration, Instant};

/// How long the main loop gathers output into one render.
pub const BURST: Duration = Duration::from_millis(4);
/// The shortest time between two bursts that an echo ends at once.
const EARLY_GAP: Duration = Duration::from_millis(1);
/// Panes waited on at most (a key goes to every pane of a window with
/// synchronize-panes); input to more is drawn when its burst ends.
const MAX_WAITING: usize = 64;

#[derive(Debug, Default)]
pub struct Echo {
    /// Panes typed input was written to whose output has not been read since.
    waiting: Vec<PaneId>,
    /// The echo of typed input was read (or a client drained, see `deferred`) in this turn.
    arrived: bool,
    /// The burst of this turn has been ended or shortened for it already.
    taken: bool,
    /// An echo was read and a client's render may have been deferred since: until the
    /// client renders, its Drained ends a burst like an echo.
    deferred: bool,
    /// When a burst last ended at once for an echo.
    last_early: Option<Instant>,
}

impl Echo {
    /// Typed input was written to `pane`.
    pub fn typed(&mut self, pane: PaneId) {
        if !self.waiting.contains(&pane) && self.waiting.len() < MAX_WAITING {
            self.waiting.push(pane);
        }
    }

    /// Output of `pane` was read: the echo of typed input, if some was written to it.
    pub fn output(&mut self, pane: PaneId) {
        if let Some(i) = self.waiting.iter().position(|p| *p == pane) {
            self.waiting.swap_remove(i);
            self.arrived = true;
            self.deferred = true;
        }
    }

    /// `pane` has gone.
    pub fn forget(&mut self, pane: PaneId) {
        self.waiting.retain(|p| *p != pane);
    }

    /// A client's output drained (Event::Drained): a render deferred for it can go now.
    pub fn drained(&mut self) {
        if self.deferred {
            self.arrived = true;
        }
    }

    /// The main loop starts a turn (and its burst).
    pub fn start_turn(&mut self) {
        self.arrived = false;
        self.taken = false;
    }

    /// When the burst of this turn ends for an echo: `None` when none arrived (or this
    /// burst was ended for one already), `now` to end it at once, else the time it may.
    pub fn burst_end(&mut self, now: Instant) -> Option<Instant> {
        if !self.arrived || self.taken {
            return None;
        }
        self.taken = true;
        match self.last_early.map(|t| t + EARLY_GAP).filter(|allowed| now < *allowed) {
            Some(allowed) => Some(allowed),
            None => {
                self.last_early = Some(now);
                Some(now)
            }
        }
    }

    /// The main loop rendered; `any_deferred` tells whether a client's render is still
    /// deferred (asked only while an echo may be waiting for one).
    pub fn rendered(&mut self, any_deferred: impl FnOnce() -> bool) {
        if self.deferred {
            self.deferred = any_deferred();
        }
    }

    #[cfg(test)]
    pub fn waiting(&self) -> &[PaneId] {
        &self.waiting
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_echo_ends_the_burst_once_per_gap() {
        let mut e = Echo::default();
        let t0 = Instant::now();
        e.start_turn();
        // output of a pane no input went to is no echo
        e.output(1);
        assert_eq!(e.burst_end(t0), None);
        e.typed(1);
        e.typed(1);
        assert_eq!(e.waiting(), [1]);
        e.output(1);
        assert!(e.waiting().is_empty());
        assert_eq!(e.burst_end(t0), Some(t0), "the first echo ends the burst at once");
        assert_eq!(e.burst_end(t0), None, "once per burst");
        // the next turn, before the gap is up: its burst ends when it is
        e.start_turn();
        assert_eq!(e.burst_end(t0), None, "nothing arrived in this turn");
        e.typed(1);
        e.output(1);
        let soon = t0 + EARLY_GAP / 2;
        assert_eq!(e.burst_end(soon), Some(t0 + EARLY_GAP));
        // after it, at once again
        e.start_turn();
        e.typed(1);
        e.output(1);
        let later = t0 + EARLY_GAP;
        assert_eq!(e.burst_end(later), Some(later));
    }

    #[test]
    fn a_deferred_render_ends_the_burst_its_drain_starts() {
        let mut e = Echo::default();
        let t0 = Instant::now();
        // a drain with no echo waiting does nothing
        e.start_turn();
        e.drained();
        assert_eq!(e.burst_end(t0), None);
        e.typed(2);
        e.output(2);
        assert_eq!(e.burst_end(t0), Some(t0));
        // a client's render was deferred: its drain ends the burst it starts
        e.rendered(|| true);
        let t1 = t0 + EARLY_GAP;
        e.start_turn();
        e.drained();
        assert_eq!(e.burst_end(t1), Some(t1));
        // rendered with nothing deferred: drains are ordinary again (and the question is
        // not asked once nothing waits)
        e.rendered(|| false);
        e.rendered(|| unreachable!());
        e.start_turn();
        e.drained();
        assert_eq!(e.burst_end(t1 + EARLY_GAP), None);
    }

    #[test]
    fn waiting_panes_are_bounded_and_forgotten() {
        let mut e = Echo::default();
        for p in 0..MAX_WAITING as PaneId + 10 {
            e.typed(p);
        }
        assert_eq!(e.waiting().len(), MAX_WAITING);
        e.forget(3);
        assert!(!e.waiting().contains(&3));
        assert_eq!(e.waiting().len(), MAX_WAITING - 1);
        e.start_turn();
        e.output(3);
        assert_eq!(e.burst_end(Instant::now()), None, "a forgotten pane's output is no echo");
    }
}
