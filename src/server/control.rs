//! Control mode (`-C` / `-CC`): command replies in %begin/%end blocks, pane output as
//! %output, and notifications from events (control-notify.c), held back while a
//! command's %begin/%end block is open.

use super::events::{Payload, Val};
use super::vars::Target;
use super::*;

const MAX_SUBS_BYTES: usize = 1 << 20;

/// CONTROL_MAXIMUM_AGE: a control client without pause-after whose oldest pane output
/// not yet written is this old is too far behind.
pub const CONTROL_MAXIMUM_AGE: Duration = Duration::from_secs(300);

/// tmux stops reading a pane while the client has CONTROL_BUFFER_LOW (512) bytes or more
/// in its write buffer (server_client_check_pane_buffer, control_pane_offset): that is,
/// while stdout takes nothing and that much of the buffer is left (C_STDOUT says so). A
/// client whose stdout takes what is written has its output on the way to it, which tmux,
/// writing to stdout itself, has not: what is not acknowledged is held to this much, so
/// that what a pane's reader and the client's queue hold stays bounded (with 512 bytes
/// the pane would be read in lockstep with the acknowledgements, about a third less
/// throughput in a debug build). A client that says nothing of its stdout (Windows, an
/// older release) is held by this alone.
pub const CONTROL_THROTTLE: u64 = 64 * 1024;

/// Blocks of one pane queued within this long of the last one share its entry (and
/// its time) in the Backlog.
const BACKLOG_MERGE: Duration = Duration::from_millis(10);

/// The most entries the Backlog keeps for a pane (and, in all, for replies). Past it
/// neighbouring entries are merged: a merged entry takes the older time (the age is
/// overstated by less than the merge window, which doubles until the entries fit) and
/// the later end.
const BACKLOG_ENTRIES: usize = 1024;

/// One pane's output not written yet: where each block ends and when it was queued
/// (control_block's t), oldest first.
#[derive(Debug)]
struct PaneQueue {
    blocks: VecDeque<(u64, Instant)>,
    window: Duration,
}

impl Default for PaneQueue {
    fn default() -> Self {
        PaneQueue { blocks: VecDeque::new(), window: BACKLOG_MERGE }
    }
}

impl PaneQueue {
    /// Merges entries closer in time than a window twice the last one, until at most half of
    /// BACKLOG_ENTRIES are left.
    fn coarsen(&mut self) {
        while self.blocks.len() > BACKLOG_ENTRIES / 2 && self.blocks.len() > 1 {
            self.window *= 2;
            let mut merged: VecDeque<(u64, Instant)> = VecDeque::with_capacity(self.blocks.len());
            for (end, t) in self.blocks.drain(..) {
                match merged.back_mut() {
                    Some((last_end, last_t)) if t.saturating_duration_since(*last_t) < self.window => *last_end = end,
                    _ => merged.push_back((end, t)),
                }
            }
            self.blocks = merged;
        }
    }
}

/// What a control client that queues its output (CAP_CONTROL_ACK) has been sent and has
/// not written to its stdout yet: tmux's control blocks, whose time says how far behind
/// the client is. Only counts are kept; the bytes are in the client. The memory it takes
/// is bounded by BACKLOG_ENTRIES for each pane (and for the replies).
#[derive(Default, Debug)]
pub struct Backlog {
    /// S_OUTPUT payload bytes queued for the client, and how many of them it has written
    /// (C_ACK).
    sent: u64,
    acked: u64,
    /// For each pane, its %output not written yet.
    panes: HashMap<PaneId, PaneQueue>,
    /// Replies and notifications not written yet (tmux's queued_reply_bytes and what is
    /// in the write buffer): where each ends and how many bytes of them were sent up to
    /// there, oldest first; `reply_total` counts all, `reply_done` those written.
    replies: VecDeque<(u64, u64)>,
    reply_total: u64,
    reply_done: u64,
    /// Panes whose output was written only after it had waited as long as the client
    /// allows (control_check_age looks at a block as it is about to be written, and the
    /// client has written these by the time the server hears of it): the next age check
    /// of the pane counts them.
    late: std::collections::HashSet<PaneId>,
    /// Over the reply limit (CLIENT_CONTROL_DISCARD): output is dropped until the
    /// client is told to discard what it holds.
    behind: bool,
}

impl Backlog {
    /// The client has written `done` bytes, as of `now`; a pane's block written after
    /// `limit` had passed since it was queued marks the pane `late`.
    pub fn ack(&mut self, done: u64, now: Instant, limit: Duration) {
        self.acked = self.acked.max(done.min(self.sent));
        let acked = self.acked;
        let late = &mut self.late;
        self.panes.retain(|pane, q| {
            while let Some(&(end, t)) = q.blocks.front() {
                if end > acked {
                    break;
                }
                if now.saturating_duration_since(t) >= limit {
                    late.insert(*pane);
                }
                q.blocks.pop_front();
            }
            !q.blocks.is_empty()
        });
        while let Some(&(end, total)) = self.replies.front() {
            if end > acked {
                break;
            }
            self.reply_done = total;
            self.replies.pop_front();
        }
    }

    /// Bytes sent and not written.
    pub fn unwritten(&self) -> u64 {
        self.sent - self.acked
    }

    /// Reply and notification bytes sent and not written.
    pub fn replies_unwritten(&self) -> u64 {
        self.reply_total - self.reply_done
    }

    /// control_check_reply_buffer: whether a reply of `len` bytes may be sent while no more
    /// than `limit` bytes of replies are unwritten; once it may not, nothing more is
    /// (`behind`). %output is not counted: tmux holds that in the pane's buffer.
    pub fn admit_reply(&mut self, len: usize, limit: u64) -> bool {
        if self.behind || self.replies_unwritten().saturating_add(len as u64) >= limit {
            self.behind = true;
            return false;
        }
        self.sent += len as u64;
        self.reply_total += len as u64;
        match self.replies.back_mut() {
            // nothing was sent between: the same entry
            Some((end, total)) if *end + len as u64 == self.sent => {
                *end = self.sent;
                *total = self.reply_total;
            }
            _ => self.replies.push_back((self.sent, self.reply_total)),
        }
        if self.replies.len() > BACKLOG_ENTRIES {
            // the oldest two: what the first holds counts until the second is written
            self.replies.pop_front();
        }
        true
    }

    /// Whether `len` more bytes of %output keep the bytes not written under `limit`: the
    /// bound on what the client holds, which tmux has not (a pane it reads has no limit,
    /// and neither has the server's buffer for a pane that other clients show).
    pub fn output_room(&self, len: usize, limit: u64) -> bool {
        !self.behind && self.unwritten().saturating_add(len as u64) < limit
    }

    /// %output of `len` bytes is sent.
    pub fn count_output(&mut self, len: usize) {
        self.sent += len as u64;
    }

    pub fn behind(&self) -> bool {
        self.behind
    }

    /// Too far behind by age: nothing more is sent either.
    pub fn behind_now(&mut self) {
        self.behind = true;
    }

    /// The bytes sent last were %output of `pane`, queued at `now`.
    pub fn stamp(&mut self, pane: PaneId, now: Instant) {
        let q = self.panes.entry(pane).or_default();
        match q.blocks.back_mut() {
            Some((end, t)) if now.saturating_duration_since(*t) < q.window => *end = self.sent,
            _ => q.blocks.push_back((self.sent, now)),
        }
        if q.blocks.len() > BACKLOG_ENTRIES {
            q.coarsen();
        }
    }

    /// How long the oldest output of `pane` not written yet has waited.
    pub fn age(&self, pane: PaneId, now: Instant) -> Duration {
        self.panes.get(&pane).and_then(|q| q.blocks.front()).map_or(Duration::ZERO, |(_, t)| now.saturating_duration_since(*t))
    }

    /// How long the oldest output of any pane not written yet has waited.
    pub fn oldest(&self, now: Instant) -> Duration {
        self.panes.values().filter_map(|q| q.blocks.front()).map(|(_, t)| now.saturating_duration_since(*t)).max().unwrap_or(Duration::ZERO)
    }

    /// Whether `pane`'s output was written late (and clears it).
    pub fn take_late(&mut self, pane: PaneId) -> bool {
        self.late.remove(&pane)
    }

    /// The panes whose output was written late.
    pub fn late(&self) -> Vec<PaneId> {
        self.late.iter().copied().collect()
    }

    /// The panes with output not written yet, the one whose output is oldest first.
    pub fn panes(&self) -> Vec<PaneId> {
        let mut panes: Vec<(Instant, PaneId)> = self.panes.iter().filter_map(|(p, q)| Some((q.blocks.front()?.1, *p))).collect();
        panes.sort();
        panes.into_iter().map(|(_, p)| p).collect()
    }

    /// control_discard_pane: the pane's output no longer counts (paused; its bytes are
    /// still written by the client, but do not age).
    pub fn forget(&mut self, pane: PaneId) {
        self.panes.remove(&pane);
        self.late.remove(&pane);
    }

    /// The client drops what it has not written (S_DISCARD): it all counts as written.
    pub fn discard(&mut self) {
        self.acked = self.sent;
        self.panes.clear();
        self.late.clear();
        self.replies.clear();
        self.reply_done = self.reply_total;
        self.behind = false;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PaneOutput {
    On,
    Off,
    Paused,
}

/// refresh-client -f / -A / -B state of a control client.
#[derive(Default)]
pub struct Flags {
    /// pause-after=N: pause a pane whose output is N seconds behind
    pub pause_after: Option<Duration>,
    pub no_output: bool,
    pub wait_exit: bool,
    pub ignore_size: bool,
    /// no-detach-on-destroy: switch to another session when this one is destroyed
    pub no_detach_on_destroy: bool,
    pub new_layouts: bool,
    /// A waiting command holds this client's queue; later input lines stay ordered.
    pub command_waiting: bool,
    pub command_lines: VecDeque<String>,
    pub command_bytes: usize,
    pub exiting: std::cell::Cell<bool>,
    /// Told to exit (CLIENT_EXIT): the exit is sent once the reply of the running
    /// command is written.
    pub deferred_exit: std::cell::RefCell<Option<String>>,
    /// Lines written after the reply block of the running command (an error reported
    /// once the command has returned, as run-shell -C's from its timer).
    pub after_block: String,
    /// The exit status (c->retval): 1 after such an error.
    pub retval: std::cell::Cell<i32>,
    pub panes: HashMap<PaneId, PaneOutput>,
    /// The panes whose output has come to this client (control_add_pane), each with the
    /// program's generation and the session attached then (control_reset_offsets).
    pub given: HashMap<PaneId, (u32, SessId)>,
    /// name -> (what, format, last value per target)
    pub subs: BTreeMap<String, (String, String, HashMap<String, String>)>,
    /// The client queues its output and acknowledges it (CAP_CONTROL_ACK).
    pub ack: bool,
    /// With `ack`: what it has not written.
    pub backlog: std::cell::RefCell<Backlog>,
}

/// control_append_data: bytes below space and backslash as \ooo, every other byte as it
/// is (a character may be split between two %output lines, and need not be UTF-8).
pub fn escape_output(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut out = Vec::with_capacity(data.len());
    for &b in data {
        if b < b' ' || b == b'\\' {
            let _ = write!(out, "\\{b:03o}");
        } else {
            out.push(b);
        }
    }
    out
}

impl Server {
    pub fn is_control(&self, cid: ClientId) -> bool {
        self.clients.get(&cid).is_some_and(|c| c.control > 0)
    }

    /// Writes what was held for after the running command's reply block.
    pub fn control_after_block(&mut self, cid: ClientId) {
        let Some(text) = self.clients.get_mut(&cid).map(|c| std::mem::take(&mut c.ctl.after_block)).filter(|t| !t.is_empty()) else { return };
        self.control_write(cid, &text);
    }

    /// Sends a protocol line (or several) to a control client.
    pub fn control_write(&self, cid: ClientId, text: &str) {
        if let Some(c) = self.clients.get(&cid) {
            c.send(S_OUTPUT, text.as_bytes());
        }
    }

    /// A line typed by a control client: an empty line detaches, anything else is a command.
    pub fn control_line(&mut self, cid: ClientId, line: &str) {
        let line = line.trim_end_matches(['\r', '\n']);
        // wait-exit: after %exit the client is let go by an empty line, or the end of
        // its input (its client sends an empty line then); other lines are dropped
        // (control_wait_exit)
        if self.clients.get(&cid).is_some_and(|c| c.ctl.exiting.get()) {
            if let Some(c) = self.clients.get(&cid).filter(|_| line.is_empty()) {
                c.send(S_EXIT, &c.control_exit_payload(""));
            }
            return;
        }
        if line.is_empty() {
            self.detach_client(cid, "");
            return;
        }
        let Some(c) = self.clients.get_mut(&cid) else { return };
        if c.ctl.command_waiting {
            c.ctl.command_bytes = c.ctl.command_bytes.saturating_add(line.len() + 1);
            if c.ctl.command_bytes > output::MAX_REPLY {
                c.closed.close();
                return;
            }
            c.ctl.command_lines.push_back(line.to_string());
            return;
        }
        c.control_seq += 1;
        let seq = c.control_seq;
        let pane = self.client_active_pane(cid);
        let ctx = Ctx { client: Some(cid), pane, control_seq: Some(seq), control_line: true, ..Ctx::default() };
        // the whole line is parsed and its commands (and those in its blocks) found and
        // their arguments checked before any of it runs (cmd_parse_build_command)
        match self.parse_string(line) {
            Ok(cmds) => self.run_queue(Queue { cmds: cmds.into(), ctx, soft: 0 }),
            // control_error
            Err(e) => self.control_block(cid, seq, true, "", Some(&format!("parse error: {e}"))),
        }
    }

    /// A command's reply; the flags are 1 for commands the client typed
    /// (CMDQ_STATE_CONTROL), 0 for those from its command line.
    pub fn control_block(&self, cid: ClientId, seq: u64, typed: bool, out: &str, err: Option<&str>) {
        let t = now_secs();
        let flags = typed as u8;
        let mut s = format!("%begin {t} {seq} {flags}\n");
        s.push_str(out);
        if !out.is_empty() && !out.ends_with('\n') {
            s.push('\n');
        }
        match err {
            Some(e) => {
                s.push_str(e.trim_end());
                s.push('\n');
                s.push_str(&format!("%error {t} {seq} {flags}\n"));
            }
            None => s.push_str(&format!("%end {t} {seq} {flags}\n")),
        }
        self.control_write(cid, &s);
    }

    /// %output (or %extended-output with pause-after) for every control client that can
    /// see the pane, honouring per-pane on/off/pause and pausing panes that fall behind.
    pub fn control_output(&mut self, pane: PaneId, data: &[u8]) {
        self.control_output_at(pane, data, Instant::now());
    }

    fn control_output_at(&mut self, pane: PaneId, data: &[u8], now: Instant) {
        // a client told to exit gets no more (CLIENT_EXIT)
        let controls: Vec<ClientId> = self.clients.values().filter(|c| c.control > 0 && c.attached && !c.ctl.no_output && !c.ctl.exiting.get() && c.ctl.deferred_exit.borrow().is_none())
            .map(|c| c.id).collect();
        if controls.is_empty() {
            return;
        }
        let Some(wid) = self.window_of(pane) else { return };
        let Some(generation) = self.panes.get(&pane).map(|p| p.generation) else { return };
        let sessions: Vec<SessId> = self.links_of(wid).into_iter().map(|(s, _)| s).collect();
        let escaped = escape_output(data);
        for cid in controls {
            let c = self.clients.get_mut(&cid).unwrap();
            let Some(sid) = c.session.filter(|s| sessions.contains(s)) else { continue };
            c.ctl.given.insert(pane, (generation, sid));
            match c.ctl.panes.get(&pane).copied().unwrap_or(PaneOutput::On) {
                PaneOutput::Off | PaneOutput::Paused => continue,
                PaneOutput::On => {}
            }
            // control_check_age, before the block is queued
            if self.control_check_age(cid, pane, now) {
                continue;
            }
            let c = self.clients.get_mut(&cid).unwrap();
            let mut line = match c.ctl.pause_after {
                Some(_) => {
                    let lag = if c.ctl.ack { c.ctl.backlog.borrow().age(pane, now) } else { c.lag() };
                    format!("%extended-output %{pane} {} : ", lag.as_millis())
                }
                None => format!("%output %{pane} "),
            }
            .into_bytes();
            line.extend_from_slice(&escaped);
            line.push(b'\n');
            if c.ctl.ack {
                // the bound on what the client holds (tmux has none: it stops reading the
                // pane): a client that pauses has the pane paused, any other is too far
                // behind
                let (behind, room) = {
                    let b = c.ctl.backlog.borrow();
                    (b.behind(), b.output_room(line.len(), CONTROL_MAX_OUTPUT_UNWRITTEN))
                };
                if behind {
                    continue;
                }
                if !room {
                    if c.ctl.pause_after.is_some() {
                        self.control_pause(cid, pane);
                    } else {
                        c.too_far_behind();
                    }
                    continue;
                }
            }
            c.send_pane_output(&line);
            if c.ctl.ack {
                c.ctl.backlog.borrow_mut().stamp(pane, now);
            }
        }
    }

    /// control_pause_pane for a pane that fell behind: %pause, and its output no longer
    /// counts as waiting.
    fn control_pause(&mut self, cid: ClientId, pane: PaneId) {
        let Some(c) = self.clients.get_mut(&cid) else { return };
        c.ctl.panes.insert(pane, PaneOutput::Paused);
        c.ctl.backlog.borrow_mut().forget(pane);
        self.control_notify_write(cid, &format!("%pause %{pane}"));
    }

    /// control_check_age: with pause-after, a pane whose output has waited that long is
    /// paused; without, a client whose output has waited CONTROL_MAXIMUM_AGE is too far
    /// behind. The wait is that of the pane's oldest output the client has not written
    /// (CAP_CONTROL_ACK), or else of the oldest frame the server has not written to it
    /// (a client that writes as it reads, which only pause-after looks at). True when
    /// the pane's output is not to be sent.
    fn control_check_age(&mut self, cid: ClientId, pane: PaneId, now: Instant) -> bool {
        let Some(c) = self.clients.get_mut(&cid) else { return true };
        let age = if c.ctl.ack {
            c.backlog_sync(now);
            let mut b = c.ctl.backlog.borrow_mut();
            if b.take_late(pane) { Duration::MAX } else { b.age(pane, now) }
        } else if c.ctl.pause_after.is_some() {
            c.lag()
        } else {
            return false;
        };
        match c.ctl.pause_after {
            Some(limit) => {
                if age < limit {
                    return false;
                }
                self.control_pause(cid, pane);
            }
            None => {
                if age < CONTROL_MAXIMUM_AGE {
                    return false;
                }
                c.too_far_behind();
            }
        }
        true
    }

    /// C_ACK from a control client that queues its output: tmux looks at the age of a
    /// pane's output as it writes it (control_write_pending), so a client that reads
    /// again after a long stop is too far behind (or its panes paused) even when nothing
    /// new comes.
    pub fn control_acked(&mut self, cid: ClientId) {
        self.control_acked_at(cid, Instant::now());
    }

    fn control_acked_at(&mut self, cid: ClientId, now: Instant) {
        let Some(c) = self.clients.get(&cid).filter(|c| c.ctl.ack && c.attached && !c.ctl.exiting.get() && c.ctl.deferred_exit.borrow().is_none()) else { return };
        c.backlog_sync(now);
        let panes = {
            let b = c.ctl.backlog.borrow();
            // (acknowledgements are frequent: nothing to do while nothing is old enough)
            let late = b.late();
            if late.is_empty() && b.oldest(now) < c.ctl.pause_after.unwrap_or(CONTROL_MAXIMUM_AGE) {
                return;
            }
            let mut panes = late;
            panes.extend(b.panes());
            panes
        };
        for pane in panes {
            self.control_check_age(cid, pane, now);
            if self.clients.get(&cid).is_none_or(|c| c.ctl.deferred_exit.borrow().is_some()) {
                break;
            }
        }
    }

    /// server_client_check_pane_buffer: a pane is not read while every client attached
    /// (a session set) is a control client that cannot take more of its output, so the
    /// program writing to it blocks instead of the output piling up; it is read again
    /// as soon as one can. Run once per main-loop turn, after the events (a C_ACK, a
    /// client that leaves or attaches, refresh-client -A and the pane's output all end
    /// in one).
    pub fn control_throttle(&mut self) {
        let control = self.clients.values().any(|c| c.control > 0 && c.session.is_some());
        if !control && !self.panes.values().any(|p| p.output.paused()) {
            return;
        }
        let ids: Vec<PaneId> = self.panes.keys().copied().collect();
        for id in ids {
            let stop = control && self.control_pane_stopped(id);
            self.panes[&id].output.set_paused(stop);
        }
    }

    /// Whether the pane is not to be read (control_pane_offset for each attached client).
    fn control_pane_stopped(&self, pane: PaneId) -> bool {
        let Some(wid) = self.window_of(pane) else { return false };
        let generation = self.panes.get(&pane).map(|p| p.generation);
        let sessions: Vec<SessId> = self.links_of(wid).into_iter().map(|(s, _)| s).collect();
        let mut attached = false;
        for c in self.clients.values().filter(|c| c.session.is_some()) {
            attached = true;
            // a terminal client takes what it is given; so does a control client that
            // does not show the pane, takes no output (no-output), is leaving, or has the
            // pane paused (its output is dropped)
            let leaving = c.ctl.exiting.get() || c.ctl.deferred_exit.borrow().is_some();
            if c.control == 0 || !c.attached || c.ctl.no_output || leaving || !c.session.is_some_and(|s| sessions.contains(&s)) {
                return false;
            }
            match c.ctl.panes.get(&pane) {
                Some(PaneOutput::Paused) => return false,
                // output off: nothing is wanted, and tmux does not read it either
                Some(PaneOutput::Off) => {}
                // a pane it has been given nothing of is read (tmux has no control_pane
                // for it): a new or quiet pane is not held back before its first output.
                // (tmux keeps the record over respawn-pane; here the new program's is new,
                // so its first output is read too)
                _ => {
                    let given = c.ctl.given.get(&pane).is_some_and(|&(g, s)| Some(g) == generation && c.session == Some(s));
                    if !given || !c.control_full() {
                        return false;
                    }
                }
            }
        }
        attached
    }

    /// refresh-client -A '%pane:on|off|pause|continue'
    pub fn control_pane_action(&mut self, cid: ClientId, spec: &str) -> Result<(), String> {
        let (target, action) = spec.rsplit_once(':').ok_or_else(|| format!("bad pane action: {spec}"))?;
        let pane: PaneId = target.trim_start_matches('%').parse().map_err(|_| format!("bad pane: {target}"))?;
        if !self.panes.contains_key(&pane) {
            return Err(format!("can't find pane: {target}"));
        }
        let c = self.clients.get_mut(&cid).ok_or("no client")?;
        let was = c.ctl.panes.get(&pane).copied().unwrap_or(PaneOutput::On);
        match action {
            "on" => {
                c.ctl.panes.insert(pane, PaneOutput::On);
            }
            "off" => {
                c.ctl.panes.insert(pane, PaneOutput::Off);
            }
            "pause" => {
                c.ctl.panes.insert(pane, PaneOutput::Paused);
                if was != PaneOutput::Paused {
                    self.control_notify_write(cid, &format!("%pause %{pane}"));
                }
            }
            "continue" => {
                if was == PaneOutput::Paused {
                    c.ctl.panes.insert(pane, PaneOutput::On);
                    self.control_notify_write(cid, &format!("%continue %{pane}"));
                }
            }
            other => return Err(format!("unknown pane action: {other}")),
        }
        Ok(())
    }

    /// refresh-client -f / -F: comma-separated client flags (a leading ! clears).
    pub fn control_flags(&mut self, cid: ClientId, list: &str) -> Result<(), String> {
        for flag in list.split(',').map(str::trim).filter(|f| !f.is_empty()) {
            let (on, name) = match flag.strip_prefix('!') {
                Some(n) => (false, n),
                None => (true, flag),
            };
            let c = self.clients.get_mut(&cid).ok_or("no client")?;
            // server_client_set_flags: the control mode flags only apply to control
            // clients and unknown flags are ignored
            let control = c.control > 0;
            match name.split_once('=') {
                Some(("pause-after", v)) if control => {
                    let secs: u64 = v.parse().map_err(|_| format!("bad pause-after: {v}"))?;
                    c.ctl.pause_after = (on && secs > 0).then(|| Duration::from_secs(secs));
                }
                None if name == "pause-after" && control => c.ctl.pause_after = None,
                None if name == "no-output" && control => c.ctl.no_output = on,
                None if name == "wait-exit" && control => c.ctl.wait_exit = on,
                None if name == "new-layouts" && control => c.ctl.new_layouts = on,
                None if name == "read-only" => {
                    if !on && c.is_readonly() { return Err("client is read-only".into()); }
                    c.readonly = on || c.acl_readonly;
                }
                None if name == "ignore-size" => c.ctl.ignore_size = on,
                None if name == "no-detach-on-destroy" => c.ctl.no_detach_on_destroy = on,
                _ => {}
            }
        }
        if let Some(sid) = self.client_session(cid) {
            self.update_session_size(sid);
        }
        Ok(())
    }

    /// refresh-client -B 'name:what:format' (what: "", %id, %*, @id, @*); just 'name' removes.
    pub fn control_subscribe(&mut self, cid: ClientId, spec: &str) -> Result<(), String> {
        let mut parts = spec.splitn(3, ':');
        let name = parts.next().unwrap_or("").to_string();
        if name.is_empty() {
            return Err("subscription needs a name".into());
        }
        let c = self.clients.get_mut(&cid).ok_or("no client")?;
        match (parts.next(), parts.next()) {
            (Some(what), Some(fmt)) => {
                if name.len() > 256 || fmt.len() > 65536 || what.len() > 256 {
                    return Err("subscription too large".into());
                }
                if c.ctl.subs.len() >= 128 && !c.ctl.subs.contains_key(&name) {
                    return Err("too many subscriptions".into());
                }
                let total: usize = c.ctl.subs.iter().map(|(n, (w, f, _))| n.len() + w.len() + f.len()).sum();
                let previous = c.ctl.subs.get(&name).map_or(0, |(w, f, _)| name.len() + w.len() + f.len());
                if total.saturating_sub(previous).saturating_add(name.len() + what.len() + fmt.len()) > MAX_SUBS_BYTES {
                    return Err("subscription memory limit exceeded".into());
                }
                c.ctl.subs.insert(name, (what.to_string(), fmt.to_string(), HashMap::new()));
            }
            _ => {
                c.ctl.subs.remove(&name);
            }
        }
        Ok(())
    }

    /// Sends %subscription-changed for subscriptions whose value changed.
    pub fn control_subscriptions(&mut self) {
        let ids: Vec<ClientId> = self.clients.values().filter(|c| c.control > 0 && c.attached && !c.ctl.subs.is_empty()).map(|c| c.id).collect();
        'clients: for cid in ids {
            let Some(sid) = self.client_session(cid) else { continue };
            let subs: Vec<(String, String, String)> = self.clients[&cid].ctl.subs.iter().map(|(n, (w, f, _))| (n.clone(), w.clone(), f.clone())).collect();
            let s = &self.sessions[&sid];
            let mut out = output::Output::default();
            let mut updates = Vec::new();
            let mut cached_bytes: usize = self.clients[&cid].ctl.subs.values()
                .flat_map(|(_, _, values)| values.iter()).map(|(key, value)| key.len() + value.len()).sum();
            // monitor_timer's order: session subscriptions, then single panes and
            // windows (by name), then every pane, then every window (by winlink,
            // each with the subscriptions in name order)
            let win_target = |idx: u32, wid: WinId| Target { sid: Some(sid), idx: Some(idx), wid: Some(wid), pane: Some(self.windows[&wid].active) };
            // (name, format, key, target, line prefix)
            let mut targets: Vec<(String, String, String, Target, String)> = Vec::new();
            for (name, _, fmt) in subs.iter().filter(|s| s.1.is_empty()) {
                let t = win_target(s.active, s.active_window());
                targets.push((name.clone(), fmt.clone(), String::new(), t, format!("${sid} - - -")));
            }
            for (name, what, fmt) in &subs {
                if what.starts_with('@') && what != "@*" {
                    for (idx, wid) in &s.links {
                        if *what == format!("@{wid}") {
                            targets.push((name.clone(), fmt.clone(), format!("@{wid}"), win_target(*idx, *wid), format!("${sid} @{wid} {idx} -")));
                        }
                    }
                } else if what.starts_with('%') && what != "%*" {
                    for (idx, wid) in &s.links {
                        for p in self.windows[wid].panes() {
                            if *what == format!("%{p}") {
                                let t = Target { pane: Some(p), ..win_target(*idx, *wid) };
                                targets.push((name.clone(), fmt.clone(), format!("%{p}"), t, format!("${sid} @{wid} {idx} %{p}")));
                            }
                        }
                    }
                }
            }
            for (idx, wid) in &s.links {
                for p in self.windows[wid].panes() {
                    for (name, _, fmt) in subs.iter().filter(|s| s.1 == "%*") {
                        let t = Target { pane: Some(p), ..win_target(*idx, *wid) };
                        targets.push((name.clone(), fmt.clone(), format!("%{p}"), t, format!("${sid} @{wid} {idx} %{p}")));
                    }
                }
            }
            for (idx, wid) in &s.links {
                for (name, _, fmt) in subs.iter().filter(|s| s.1 == "@*") {
                    targets.push((name.clone(), fmt.clone(), format!("@{wid}"), win_target(*idx, *wid), format!("${sid} @{wid} {idx} -")));
                }
            }
            {
                for (name, fmt, key, t, prefix) in targets {
                    let value = self.expand(t, Some(cid), &fmt);
                    let last = self.clients[&cid].ctl.subs.get(&name).and_then(|x| x.2.get(&key));
                    if last != Some(&value) {
                        let previous = last.map_or(0, |v| key.len() + v.len());
                        cached_bytes = cached_bytes.saturating_sub(previous).saturating_add(key.len() + value.len());
                        if cached_bytes > MAX_SUBS_BYTES {
                            self.clients[&cid].closed.close();
                            continue 'clients;
                        }
                        out.push_str(&format!("%subscription-changed {name} {prefix} : {value}\n"));
                        if out.overflowed() {
                            self.clients[&cid].closed.close();
                            continue 'clients;
                        }
                        updates.push((name.clone(), key, value));
                    }
                }
            }
            let c = self.clients.get_mut(&cid).unwrap();
            for (name, key, value) in updates {
                if let Some(sub) = c.ctl.subs.get_mut(&name) {
                    sub.2.insert(key, value);
                }
            }
            if !out.is_empty() {
                c.send(S_OUTPUT, out.as_bytes());
            }
        }
    }

    /// Control clients that get notifications (CONTROL_SHOULD_NOTIFY_CLIENT): not
    /// those already exiting. One without a session gets them too (its control_state
    /// starts when it identifies), e.g. %sessions-changed for its own new-session.
    fn notify_clients(&self) -> Vec<(ClientId, Option<SessId>)> {
        self.clients.values().filter(|c| c.control > 0 && c.ident.is_some() && !c.ctl.exiting.get() && c.ctl.deferred_exit.borrow().is_none())
            .map(|c| (c.id, c.session.filter(|s| self.sessions.contains_key(s)))).collect()
    }

    /// control_notify_write: notifications never go inside a %begin/%end block, so
    /// they wait until the reply of the command that caused them is written.
    pub(super) fn control_notify_write(&mut self, cid: ClientId, line: &str) {
        let q = self.ev.ctl_queue.entry(cid).or_default();
        q.push_str(line);
        q.push('\n');
    }

    /// The notifications control clients get for an event (control_build_events).
    pub fn control_event(&mut self, name: &str, p: &Payload) {
        let clients = self.notify_clients();
        if clients.is_empty() {
            return;
        }
        let window = match p.get("window") { Some(Val::Window(w, _)) => Some(*w), _ => None };
        let in_session = |srv: &Self, sid: Option<SessId>, wid: WinId| {
            sid.and_then(|s| srv.sessions.get(&s)).and_then(|s| s.links.iter().find(|(_, w)| **w == wid).map(|(i, _)| *i))
        };
        let mut lines: Vec<(ClientId, String)> = Vec::new();
        match name {
            "pane-mode-changed" => {
                if let Some(v) = p.get("pane") {
                    for (c, _) in &clients {
                        lines.push((*c, format!("%pane-mode-changed {}", v.print())));
                    }
                }
            }
            "window-layout-changed" => {
                // a window losing its last pane goes away soon: nothing to say
                let Some(wid) = window.filter(|w| self.windows.contains_key(w)) else { return };
                for (c, sid) in &clients {
                    let Some(idx) = in_session(self, *sid, wid) else { continue };
                    let t = Target { sid: *sid, idx: Some(idx), wid: Some(wid), pane: Some(self.windows[&wid].active) };
                    let mut extra = HashMap::new();
                    // the unzoomed moment of a zoomed window's resize: its layout at the old
                    // size, in the client's format (new-layouts or not)
                    if let (Some(Val::Int(sx)), Some(Val::Int(sy))) = (p.get("_unzoomed_sx"), p.get("_unzoomed_sy")) {
                        let area = crate::layout::Rect { x: 0, y: 0, w: (*sx).max(1) as u16, h: (*sy).max(1) as u16 };
                        let layout = self.window_layout_at(wid, false, Some(*c), area).unwrap_or_default();
                        let flags = self.expand(t, Some(*c), "#{window_raw_flags}").replace('Z', "");
                        extra.extend([("window_layout".to_string(), layout.clone()), ("window_visible_layout".to_string(), layout), ("window_raw_flags".to_string(), flags)]);
                    }
                    let line = self.expand_extra(t, Some(*c), "%layout-change #{window_id} #{window_layout} #{window_visible_layout} #{window_raw_flags}", extra);
                    lines.push((*c, line));
                }
            }
            "window-pane-changed" => {
                let Some(w) = window.and_then(|w| self.windows.get(&w)) else { return };
                for (c, _) in &clients {
                    lines.push((*c, format!("%window-pane-changed @{} %{}", w.id, w.active)));
                }
            }
            "window-unlinked" | "window-linked" | "window-renamed" => {
                let Some(wid) = window else { return };
                let from = match p.get("session") { Some(Val::Session(s, _)) => Some(*s), _ => None };
                for (c, sid) in &clients {
                    let Some(sid) = sid else { continue };
                    // window-unlinked fires as the link goes: still the client's window then
                    let mine = in_session(self, Some(*sid), wid).is_some() || (name == "window-unlinked" && from == Some(*sid));
                    let pre = if mine { "" } else { "unlinked-" };
                    let line = match name {
                        "window-unlinked" => format!("%{pre}window-close @{wid}"),
                        "window-linked" => format!("%{pre}window-add @{wid}"),
                        _ => match self.windows.get(&wid) {
                            Some(w) => format!("%{pre}window-renamed @{wid} {}", w.name),
                            None => continue,
                        },
                    };
                    lines.push((*c, line));
                }
            }
            "client-session-changed" => {
                let Some(Val::Client(cc, ccname)) = p.get("client") else { return };
                let Some(sid) = self.client_session(*cc) else { return };
                let sname = self.sessions[&sid].name.clone();
                for (c, csid) in &clients {
                    if csid.is_none() {
                        continue;
                    }
                    let line = if c == cc { format!("%session-changed ${sid} {sname}") } else { format!("%client-session-changed {ccname} ${sid} {sname}") };
                    lines.push((*c, line));
                }
            }
            "client-detached" => {
                let Some(Val::Client(_, ccname)) = p.get("client") else { return };
                for (c, _) in &clients {
                    lines.push((*c, format!("%client-detached {ccname}")));
                }
            }
            "session-renamed" => {
                let Some(Val::Session(sid, _)) = p.get("session") else { return };
                let Some(s) = self.sessions.get(sid) else { return };
                for (c, _) in &clients {
                    lines.push((*c, format!("%session-renamed ${sid} {}", s.name)));
                }
            }
            "session-created" | "session-closed" => {
                for (c, _) in &clients {
                    lines.push((*c, "%sessions-changed".into()));
                }
            }
            "session-window-changed" => {
                let Some(Val::Session(sid, _)) = p.get("session") else { return };
                let Some((_, wid)) = self.session_window(*sid) else { return };
                for (c, _) in &clients {
                    lines.push((*c, format!("%session-window-changed ${sid} @{wid}")));
                }
            }
            "paste-buffer-changed" | "paste-buffer-deleted" => {
                let Some(Val::Str(b)) = p.get("paste_buffer") else { return };
                for (c, _) in &clients {
                    lines.push((*c, format!("%{name} {b}")));
                }
            }
            _ => {}
        }
        for (c, line) in lines {
            self.control_notify_write(c, &line);
        }
    }

    /// Writes the notifications held for a control client.
    pub fn control_flush(&mut self, cid: ClientId) {
        if let Some(text) = self.ev.ctl_queue.remove(&cid) {
            if text.overflowed() {
                if let Some(c) = self.clients.get(&cid) {
                    c.closed.close();
                }
                return;
            }
            if self.clients.get(&cid).is_some_and(|c| !c.ctl.exiting.get()) {
                self.control_write(cid, &text);
            }
        }
    }

    /// Writes every held notification (no command block is open between commands),
    /// then lets go of control clients told to exit.
    pub fn control_notify(&mut self) {
        // Continue input queued behind wait-for, run-shell and other async commands.
        loop {
            let next = self.clients.values_mut().find_map(|c| {
                if c.ctl.command_waiting || c.ctl.exiting.get() || c.ctl.deferred_exit.borrow().is_some() || c.closed.is_closed() {
                    return None;
                }
                let line = c.ctl.command_lines.pop_front()?;
                c.ctl.command_bytes = c.ctl.command_bytes.saturating_sub(line.len() + 1);
                Some((c.id, line))
            });
            let Some((cid, line)) = next else { break };
            self.control_line(cid, &line);
        }
        let ids: Vec<ClientId> = self.ev.ctl_queue.keys().copied().collect();
        for cid in ids {
            self.control_flush(cid);
        }
        for c in self.clients.values() {
            c.finish_exit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::Ordering;

    #[test]
    fn backlog_ages_what_is_not_written() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut b = Backlog::default();
        assert_eq!(b.age(1, t0), Duration::ZERO);
        // a reply, then output of %1 and %2
        assert!(b.admit_reply(100, 1000));
        b.count_output(10);
        b.stamp(1, t0);
        b.count_output(10);
        b.stamp(2, t0 + s(1));
        // %1 again, 5 ms later: the same entry
        b.count_output(10);
        b.stamp(1, t0 + Duration::from_millis(5));
        b.count_output(10);
        b.stamp(1, t0 + s(2));
        assert_eq!(b.unwritten(), 140);
        assert_eq!(b.age(1, t0 + s(10)), s(10));
        assert_eq!(b.age(2, t0 + s(10)), s(9));
        assert_eq!(b.oldest(t0 + s(10)), s(10));
        assert_eq!(b.panes(), [1, 2]);
        // written up to the end of %2's block: %1's merged block is still there
        b.ack(120, Instant::now(), Duration::MAX);
        assert_eq!(b.age(1, t0 + s(10)), s(10));
        assert_eq!(b.age(2, t0 + s(10)), Duration::ZERO);
        b.ack(130, Instant::now(), Duration::MAX);
        assert_eq!(b.age(1, t0 + s(10)), s(8));
        // acknowledgements never go back or past what was sent
        b.ack(10, Instant::now(), Duration::MAX);
        b.ack(10_000, Instant::now(), Duration::MAX);
        assert_eq!(b.unwritten(), 0);
        assert!(b.panes().is_empty());
        // paused: the pane's output no longer ages
        b.count_output(10);
        b.stamp(3, t0);
        b.forget(3);
        assert_eq!(b.age(3, t0 + s(500)), Duration::ZERO);
    }

    #[test]
    fn backlog_reply_rule_counts_replies_only_and_drops_until_discarded() {
        let mut b = Backlog::default();
        // %output is not counted: any amount of it leaves room for replies
        b.count_output(5000);
        assert!(b.admit_reply(600, 1000));
        assert!(b.admit_reply(399, 1000));
        assert_eq!(b.replies_unwritten(), 999);
        // control_check_reply_buffer: size + added >= the limit
        assert!(!b.admit_reply(1, 1000));
        assert!(b.behind());
        assert!(!b.output_room(1, u64::MAX));
        // nothing more, even once written
        b.ack(1_000_000, Instant::now(), Duration::MAX);
        assert!(!b.admit_reply(1, 1000));
        b.discard();
        assert!(!b.behind());
        assert_eq!(b.unwritten(), 0);
        assert_eq!(b.replies_unwritten(), 0);
        assert!(b.admit_reply(10, 1000));
        assert_eq!(b.unwritten(), 10);
        let mut b = Backlog::default();
        assert!(b.admit_reply(CONTROL_MAX_UNWRITTEN as usize - 1, CONTROL_MAX_UNWRITTEN));
        assert!(!b.admit_reply(1, CONTROL_MAX_UNWRITTEN));
    }

    #[test]
    fn backlog_replies_are_released_as_they_are_written() {
        let mut b = Backlog::default();
        assert!(b.admit_reply(10, 100));
        b.count_output(50);
        assert!(b.admit_reply(20, 100));
        assert!(b.admit_reply(5, 100));
        assert_eq!(b.replies_unwritten(), 35);
        b.ack(10, Instant::now(), Duration::MAX);
        assert_eq!(b.replies_unwritten(), 25);
        b.ack(60, Instant::now(), Duration::MAX);
        assert_eq!(b.replies_unwritten(), 25);
        b.ack(85, Instant::now(), Duration::MAX);
        assert_eq!(b.replies_unwritten(), 0);
        // %output alone never ends a client by the reply rule
        let mut b = Backlog::default();
        b.count_output(1 << 30);
        assert!(b.admit_reply(10, 100));
        assert!(!b.output_room(1, CONTROL_MAX_OUTPUT_UNWRITTEN));
    }

    #[test]
    fn backlog_bookkeeping_is_bounded() {
        let t0 = Instant::now();
        let mut b = Backlog::default();
        // output of one pane every 20 ms for ten minutes, nothing written: the entries
        // stay under the bound, the oldest keeps its time and none ages by more than
        // what the merge window allows
        for i in 0..30_000u32 {
            b.count_output(10);
            b.stamp(1, t0 + Duration::from_millis(20 * i as u64));
            assert!(b.panes.get(&1).unwrap().blocks.len() <= BACKLOG_ENTRIES);
        }
        let now = t0 + Duration::from_millis(20 * 30_000);
        assert_eq!(b.age(1, now), Duration::from_secs(600));
        // acknowledging part of it: the age is that of the first entry left, which is never
        // younger than the block it starts with and not much older
        b.ack(10 * 15_000, Instant::now(), Duration::MAX);
        let age = b.age(1, now);
        assert!(age >= Duration::from_secs(300) && age <= Duration::from_secs(300) + Duration::from_secs(3), "{age:?}");
        // alternating replies and output: the reply entries are bounded too
        let mut b = Backlog::default();
        for i in 0..10_000u32 {
            assert!(b.admit_reply(5, CONTROL_MAX_UNWRITTEN));
            b.count_output(5);
            b.stamp(1, t0 + Duration::from_secs(i as u64));
            assert!(b.replies.len() <= BACKLOG_ENTRIES + 1);
        }
        assert_eq!(b.replies_unwritten(), 50_000);
    }

    /// A control client (CAP_CONTROL_ACK) attached to session "c"; its frames and its pane.
    fn control_fixture(ack: bool) -> (Server, mpsc::Receiver<Event>, mpsc::Receiver<Vec<u8>>, PaneId) {
        let (mut srv, events) = super::super::security_tests::fixture();
        let (tx, output) = mpsc::channel();
        let c = srv.clients.get_mut(&1).unwrap();
        c.readonly = false;
        c.acl_readonly = false;
        c.tx = tx;
        c.closed = Default::default();
        c.control = 1;
        c.ctl.ack = ack;
        srv.exec(["new-session", "-d", "-s", "c"].map(String::from).to_vec(), &mut Ctx::default()).unwrap();
        let sid = *srv.sessions.keys().next().unwrap();
        srv.attach_client(1, sid);
        let pane = srv.windows[&srv.sessions[&sid].active_window()].active;
        (srv, events, output, pane)
    }

    fn frames(output: &mpsc::Receiver<Vec<u8>>) -> Vec<(u8, String)> {
        output.try_iter().map(|f| (f[0], String::from_utf8_lossy(&f[5..]).into_owned())).collect()
    }

    #[test]
    fn control_client_too_far_behind_by_age() {
        let (mut srv, _events, output, pane) = control_fixture(true);
        // the server says it knows the capability
        assert!(frames(&output).contains(&(S_ATTACHED, CAP_CONTROL_ACK.into())));
        let t0 = Instant::now();
        srv.control_output_at(pane, b"one", t0);
        assert_eq!(frames(&output), [(S_OUTPUT, format!("%output %{pane} one\n"))]);
        let after_one = srv.clients[&1].ctl.backlog.borrow().sent;
        // the client writes nothing: younger than CONTROL_MAXIMUM_AGE, still sent
        srv.control_output_at(pane, b"two", t0 + Duration::from_secs(299));
        assert_eq!(frames(&output).len(), 1);
        // "one" is written a moment before it would be too old; what is left is a second old
        srv.clients[&1].io.output_acked.store(after_one, Ordering::SeqCst);
        srv.clients[&1].backlog_sync(t0 + Duration::from_secs(299));
        srv.control_output_at(pane, b"three", t0 + Duration::from_secs(300));
        assert_eq!(frames(&output).len(), 1);
        // the client stops: "two" has waited 301 s
        srv.control_output_at(pane, b"four", t0 + Duration::from_secs(600));
        assert!(frames(&output).is_empty(), "the block is not queued");
        assert_eq!(srv.clients[&1].ctl.deferred_exit.borrow().as_deref(), Some("too far behind"));
        srv.control_output_at(pane, b"five", t0 + Duration::from_secs(601));
        srv.control_notify();
        // drop what is held, then %exit and the exit status (c->retval)
        assert_eq!(frames(&output), [(S_DISCARD, String::new()), (S_OUTPUT, "%exit too far behind\n".into()), (S_EXIT, "too far behind\x000".into())]);
    }

    #[test]
    fn output_written_after_it_waited_too_long_counts_even_when_nothing_is_left() {
        // the client's stdout stops, then takes everything in one go: the server hears of
        // it when none of the output is left waiting, but it was written late (tmux looks
        // at a block as it writes it)
        let (mut srv, _events, output, pane) = control_fixture(true);
        let t0 = Instant::now();
        srv.control_output_at(pane, b"one", t0);
        srv.control_output_at(pane, b"two", t0 + Duration::from_secs(1));
        frames(&output);
        written(&srv);
        srv.control_acked_at(1, t0 + Duration::from_secs(250));
        srv.control_notify();
        assert!(frames(&output).is_empty());
        assert!(srv.clients[&1].ctl.backlog.borrow().late().is_empty());
        // (the acknowledgement is looked at by a later event than it arrived in)
        srv.control_acked_at(1, t0 + Duration::from_secs(1));
        // again with 300 s gone, for the other kind of client
        let (mut srv, _events, output, pane) = control_fixture(true);
        srv.control_output_at(pane, b"one", t0);
        frames(&output);
        written(&srv);
        srv.control_acked_at(1, t0 + Duration::from_secs(300));
        srv.control_notify();
        assert_eq!(frames(&output).last().unwrap().0, S_EXIT);
        // with pause-after: the pane is paused, nothing is left but it was written late
        let (mut srv, _events, output, pane) = control_fixture(true);
        srv.clients.get_mut(&1).unwrap().ctl.pause_after = Some(Duration::from_secs(2));
        srv.control_output_at(pane, b"one", t0);
        frames(&output);
        written(&srv);
        srv.control_acked_at(1, t0 + Duration::from_secs(4));
        srv.control_notify();
        assert_eq!(frames(&output), [(S_OUTPUT, format!("%pause %{pane}\n"))]);
        assert!(srv.clients[&1].ctl.deferred_exit.borrow().is_none());
        assert_eq!(srv.clients[&1].ctl.panes.get(&pane), Some(&PaneOutput::Paused));
    }

    #[test]
    fn control_client_too_far_behind_when_it_reads_again() {
        let (mut srv, _events, output, pane) = control_fixture(true);
        let t0 = Instant::now();
        srv.control_output_at(pane, b"one", t0);
        srv.control_output_at(pane, b"two", t0 + Duration::from_secs(1));
        frames(&output);
        // C_ACK for "one" after 400 s: "two" has waited too long (control_write_pending)
        let sent = srv.clients[&1].ctl.backlog.borrow().sent;
        srv.clients[&1].io.output_acked.store(sent - 10, Ordering::SeqCst);
        srv.control_acked_at(1, t0 + Duration::from_secs(250));
        srv.control_notify();
        assert!(frames(&output).is_empty());
        srv.control_acked_at(1, t0 + Duration::from_secs(400));
        srv.control_notify();
        assert_eq!(frames(&output).last().unwrap().0, S_EXIT);
    }

    #[test]
    fn control_client_with_pause_after_is_paused_not_ended() {
        let (mut srv, _events, output, pane) = control_fixture(true);
        srv.clients.get_mut(&1).unwrap().ctl.pause_after = Some(Duration::from_secs(5));
        frames(&output);
        let t0 = Instant::now();
        srv.control_output_at(pane, b"one", t0);
        srv.control_output_at(pane, b"two", t0 + Duration::from_secs(2));
        let sent = frames(&output);
        assert_eq!(sent[0], (S_OUTPUT, format!("%extended-output %{pane} 0 : one\n")));
        assert_eq!(sent[1], (S_OUTPUT, format!("%extended-output %{pane} 2000 : two\n")));
        srv.control_output_at(pane, b"three", t0 + Duration::from_secs(5));
        srv.control_notify();
        assert_eq!(frames(&output), [(S_OUTPUT, format!("%pause %{pane}\n"))]);
        assert_eq!(srv.clients[&1].ctl.panes.get(&pane), Some(&PaneOutput::Paused));
        assert!(srv.clients[&1].ctl.deferred_exit.borrow().is_none());
        // well past CONTROL_MAXIMUM_AGE: still not ended
        srv.control_pane_action(1, &format!("%{pane}:continue")).unwrap();
        srv.control_notify();
        srv.control_output_at(pane, b"four", t0 + Duration::from_secs(1000));
        srv.control_notify();
        assert_eq!(frames(&output), [(S_OUTPUT, format!("%continue %{pane}\n")), (S_OUTPUT, format!("%extended-output %{pane} 0 : four\n"))]);
    }

    fn paused(srv: &Server, pane: PaneId) -> bool {
        srv.panes[&pane].output.paused()
    }

    /// Everything sent to the client so far counts as written.
    fn written(srv: &Server) {
        let sent = srv.clients[&1].ctl.backlog.borrow().sent;
        srv.clients[&1].io.output_acked.store(sent, Ordering::SeqCst);
        // (the connection's writer has taken the frames: the 8 MiB queue limit is not this)
        srv.clients[&1].queued_bytes.store(0, Ordering::SeqCst);
    }

    #[test]
    fn a_pane_is_not_read_while_the_control_client_cannot_take_more() {
        let (mut srv, _events, output, pane) = control_fixture(true);
        frames(&output);
        let t0 = Instant::now();
        srv.control_throttle();
        assert!(!paused(&srv, pane));
        // a little: under CONTROL_THROTTLE
        srv.control_output_at(pane, &[b'a'; 10_000], t0);
        srv.control_throttle();
        assert!(!paused(&srv, pane));
        // CONTROL_THROTTLE bytes or more not written: the pane is not read
        srv.control_output_at(pane, &[b'a'; 60_000], t0);
        srv.control_throttle();
        assert!(paused(&srv, pane));
        // C_ACK: what is left is under the limit again
        let sent = srv.clients[&1].ctl.backlog.borrow().sent;
        srv.clients[&1].io.output_acked.store(sent - 10, Ordering::SeqCst);
        srv.control_throttle();
        assert!(!paused(&srv, pane));
        // the client goes: nobody to wait for
        srv.control_output_at(pane, &[b'a'; 70_000], t0);
        srv.control_throttle();
        assert!(paused(&srv, pane));
        srv.clients.remove(&1);
        srv.control_throttle();
        assert!(!paused(&srv, pane));
    }

    #[test]
    fn a_pane_is_held_by_what_stdout_leaves_in_the_write_buffer() {
        let (mut srv, _events, output, pane) = control_fixture(true);
        frames(&output);
        let t0 = Instant::now();
        let stdout = |srv: &Server, state| srv.clients[&1].io.stdout.store(state, Ordering::SeqCst);
        srv.control_output_at(pane, b"one", t0);
        srv.control_throttle();
        assert!(!paused(&srv, pane));
        // stdout takes no more with CONTROL_BUFFER_LOW bytes or more left: held, however
        // little is not written
        stdout(&srv, STDOUT_FULL);
        srv.control_throttle();
        assert!(paused(&srv, pane));
        // with less than that left, tmux reads on: nothing holds the pane, far past
        // CONTROL_THROTTLE
        stdout(&srv, STDOUT_STUCK);
        srv.control_output_at(pane, &[b'a'; 1 << 20], t0);
        srv.control_throttle();
        assert!(!paused(&srv, pane));
        // ...until what the client holds nears the size at which it would be ended
        for _ in 0..16 {
            srv.clients[&1].queued_bytes.store(0, Ordering::SeqCst);
            srv.control_output_at(pane, &[b'a'; 1 << 20], t0);
        }
        srv.control_throttle();
        assert!(paused(&srv, pane));
        assert!(srv.clients[&1].ctl.deferred_exit.borrow().is_none());
        // stdout takes output again: what is on its way decides
        stdout(&srv, STDOUT_WRITING);
        written(&srv);
        srv.control_throttle();
        assert!(!paused(&srv, pane));
    }

    #[test]
    fn a_pane_is_read_when_any_client_can_take_its_output() {
        let (mut srv, _events, output, pane) = control_fixture(true);
        frames(&output);
        srv.control_output_at(pane, &[b'a'; 70_000], Instant::now());
        srv.control_throttle();
        assert!(paused(&srv, pane));
        // a terminal client is attached too (tmux: any client that is not a control client)
        srv.clients.get_mut(&1).unwrap().control = 0;
        srv.control_throttle();
        assert!(!paused(&srv, pane));
        srv.clients.get_mut(&1).unwrap().control = 1;
        srv.control_throttle();
        assert!(paused(&srv, pane));
        // it takes no output (refresh-client -f no-output)
        srv.clients.get_mut(&1).unwrap().ctl.no_output = true;
        srv.control_throttle();
        assert!(!paused(&srv, pane));
        srv.clients.get_mut(&1).unwrap().ctl.no_output = false;
        // the pane is paused for it (%pause): its output is dropped, the pane read
        srv.clients.get_mut(&1).unwrap().ctl.panes.insert(pane, PaneOutput::Paused);
        srv.control_throttle();
        assert!(!paused(&srv, pane));
        // ...but switched off (control_pane_offset: off), tmux does not read it either
        srv.clients.get_mut(&1).unwrap().ctl.panes.insert(pane, PaneOutput::Off);
        srv.control_throttle();
        assert!(paused(&srv, pane));
        srv.clients.get_mut(&1).unwrap().ctl.panes.insert(pane, PaneOutput::On);
        // a client that does not queue its output has no count: it takes what is sent
        srv.clients.get_mut(&1).unwrap().ctl.ack = false;
        srv.control_throttle();
        assert!(!paused(&srv, pane));
        srv.clients.get_mut(&1).unwrap().ctl.ack = true;
        srv.control_throttle();
        assert!(paused(&srv, pane));
        // a client that is leaving is not waited for
        srv.clients[&1].ctl.deferred_exit.borrow_mut().replace("detached".into());
        srv.control_throttle();
        assert!(!paused(&srv, pane));
    }

    #[test]
    fn a_pane_the_control_client_does_not_show_is_not_held() {
        let (mut srv, _events, output, pane) = control_fixture(true);
        frames(&output);
        srv.exec(["new-session", "-d", "-s", "other"].map(String::from).to_vec(), &mut Ctx::default()).unwrap();
        let other = srv.sessions.values().find(|s| s.name == "other").unwrap();
        let other_pane = srv.windows[&other.active_window()].active;
        srv.control_output_at(pane, &[b'a'; 70_000], Instant::now());
        srv.control_throttle();
        assert!(paused(&srv, pane));
        assert!(!paused(&srv, other_pane), "the client shows no output of it");
        // no client attached at all: nothing is held
        srv.clients.get_mut(&1).unwrap().session = None;
        srv.control_throttle();
        assert!(!paused(&srv, pane));
    }

    #[test]
    fn control_output_over_the_hard_limit_pauses_a_pane_with_pause_after_and_ends_any_other() {
        let big = vec![b'a'; 1 << 20];
        // without pause-after: too far behind (tmux would hold it in the pane's buffer; the
        // memory here is bounded)
        let (mut srv, _events, output, pane) = control_fixture(true);
        frames(&output);
        let t0 = Instant::now();
        for _ in 0..40 {
            srv.control_output_at(pane, &big, t0);
            srv.clients[&1].queued_bytes.store(0, Ordering::SeqCst);
        }
        assert_eq!(srv.clients[&1].ctl.deferred_exit.borrow().as_deref(), Some("too far behind"));
        assert!(srv.clients[&1].ctl.backlog.borrow().unwritten() < CONTROL_MAX_OUTPUT_UNWRITTEN);
        // with pause-after: the pane is paused, the client stays
        let (mut srv, _events, output, pane) = control_fixture(true);
        srv.clients.get_mut(&1).unwrap().ctl.pause_after = Some(Duration::from_secs(3600));
        frames(&output);
        for _ in 0..40 {
            srv.control_output_at(pane, &big, t0);
            srv.clients[&1].queued_bytes.store(0, Ordering::SeqCst);
        }
        srv.control_notify();
        assert!(srv.clients[&1].ctl.deferred_exit.borrow().is_none());
        assert_eq!(srv.clients[&1].ctl.panes.get(&pane), Some(&PaneOutput::Paused));
        let f = frames(&output);
        assert_eq!(f.last().unwrap(), &(S_OUTPUT, format!("%pause %{pane}\n")));
        assert!(srv.clients[&1].ctl.backlog.borrow().unwritten() < CONTROL_MAX_OUTPUT_UNWRITTEN);
        // output was never ended by the reply rule, and replies are unaffected by it
        written(&srv);
        srv.control_pane_action(1, &format!("%{pane}:continue")).unwrap();
        srv.control_notify();
        assert!(srv.clients[&1].ctl.deferred_exit.borrow().is_none());
    }

    #[test]
    fn a_slow_reader_of_a_fast_pane_is_never_too_far_behind_by_size() {
        // output the client drains slowly: the pane is held back whenever it has
        // CONTROL_THROTTLE bytes unwritten, so the total sent is far over 64 MiB with no %exit
        let (mut srv, _events, output, pane) = control_fixture(true);
        frames(&output);
        let t0 = Instant::now();
        let chunk = vec![b'a'; 64 * 1024];
        let mut total = 0u64;
        while total < 2 * CONTROL_MAX_UNWRITTEN {
            srv.control_throttle();
            // the pane is read only when it is not held; the client writes what it has
            assert!(!paused(&srv, pane));
            srv.control_output_at(pane, &chunk, t0);
            total += chunk.len() as u64;
            srv.control_throttle();
            assert!(paused(&srv, pane));
            written(&srv);
        }
        assert!(srv.clients[&1].ctl.deferred_exit.borrow().is_none());
    }

    #[test]
    fn control_client_too_far_behind_by_size() {
        let (srv, _events, output, _) = control_fixture(true);
        frames(&output);
        let c = &srv.clients[&1];
        let chunk = vec![b'x'; 1 << 20];
        // (as a writer that keeps up would: the 8 MiB queue limit is not this)
        let written = || c.queued_bytes.store(0, Ordering::SeqCst);
        for _ in 0..63 {
            c.send(S_OUTPUT, &chunk);
            written();
        }
        assert_eq!(output.try_iter().count(), 63);
        // 64 MiB not written: this is dropped, and so is anything after it
        c.send(S_OUTPUT, &chunk);
        c.send(S_OUTPUT, b"%begin\n");
        assert_eq!(output.try_iter().count(), 0);
        c.finish_exit();
        assert_eq!(frames(&output), [(S_DISCARD, String::new()), (S_OUTPUT, "%exit too far behind\n".into()), (S_EXIT, "too far behind\x000".into())]);
    }

    #[test]
    fn control_client_without_the_capability_is_unchanged() {
        let (mut srv, _events, output, pane) = control_fixture(false);
        assert!(!frames(&output).iter().any(|f| f.0 == S_ATTACHED && f.1 == CAP_CONTROL_ACK));
        let t0 = Instant::now();
        srv.control_output_at(pane, b"one", t0);
        srv.control_output_at(pane, b"two", t0 + Duration::from_secs(1000));
        srv.control_notify();
        assert_eq!(frames(&output).len(), 2);
        let chunk = vec![b'x'; 1 << 20];
        for _ in 0..65 {
            srv.clients[&1].send(S_OUTPUT, &chunk);
        }
        // (the 8 MiB queue limit closes it: nothing reads this one's frames)
        assert!(srv.clients[&1].ctl.deferred_exit.borrow().is_none());
    }

    #[test]
    fn output_escaping() {
        assert_eq!(escape_output(b"a\r\nb\\c\x1b[0m"), b"a\\015\\012b\\134c\\033[0m");
        assert_eq!(escape_output("한글".as_bytes()), "한글".as_bytes());
        // a character split between reads and bytes that are not UTF-8 pass unchanged
        assert_eq!(escape_output(b"\xed\x95"), b"\xed\x95");
        assert_eq!(escape_output(b"\x9c\xff\x7f\n"), b"\x9c\xff\x7f\\012");
    }
}
