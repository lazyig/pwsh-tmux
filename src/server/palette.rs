//! Pane colour palettes (colour.c's struct colour_palette): the pane-colours option under
//! the entries a program set with OSC 4, and tmux's OSC 4 and 104 handlers, including the
//! requests to the client's terminal for entries the pane does not have (input.c).

use super::*;
use crate::cells::{Style, BOLD};
use crate::format;
use vt100::Color;

/// INPUT_REQUEST_TIMEOUT.
pub const REQUEST_TIMEOUT: Duration = Duration::from_millis(500);

type Table = [Option<Color>; 256];

/// A pane's palette. A colour of `Color::Default` is an entry set to the default colour.
#[derive(Clone, Default, PartialEq)]
pub struct Palette {
    /// colour_palette.palette: what OSC 4 set.
    set: Option<Box<Table>>,
    /// colour_palette.default_palette: the pane-colours option.
    pub defaults: Option<Box<Table>>,
}

/// The palette index of a colour (colour_palette_get's argument): ANSI, aixterm and 256
/// colours have one, default and RGB colours none.
fn index(c: Color) -> Option<u8> {
    match c {
        Color::Idx(i) | Color::Palette(i) => Some(i),
        _ => None,
    }
}

impl Palette {
    pub fn is_empty(&self) -> bool {
        self.set.is_none() && self.defaults.is_none()
    }

    /// colour_palette_get.
    pub fn get(&self, i: u8) -> Option<Color> {
        let i = usize::from(i);
        self.set.as_ref().and_then(|t| t[i]).or_else(|| self.defaults.as_ref().and_then(|t| t[i]))
    }

    /// colour_palette_set; true when tmux redraws for it (there is a table to change).
    fn set(&mut self, i: u8, c: Option<Color>) -> bool {
        if c.is_none() && self.set.is_none() {
            return false;
        }
        self.set.get_or_insert_with(|| Box::new([None; 256]))[usize::from(i)] = c;
        true
    }

    /// colour_palette_clear: the OSC 4 entries go, the pane-colours ones stay.
    pub fn clear(&mut self) {
        self.set = None;
    }

    /// The pane-colours elements as default_palette (colour_palette_from_option).
    pub fn table(items: Vec<(String, String)>, colour: impl Fn(&str) -> Color) -> Option<Box<Table>> {
        if items.is_empty() {
            return None;
        }
        let mut t = Box::new([None; 256]);
        for (name, value) in items {
            let key = name.strip_prefix("pane-colours[").and_then(|n| n.strip_suffix(']'));
            // options_array_getv "%u": only the plain numbers 0 to 255
            if let Some(i) = key.and_then(|k| k.parse::<u8>().ok().filter(|i| i.to_string() == k)) {
                t[usize::from(i)] = Some(colour(&value));
            }
        }
        Some(t)
    }

    /// tty_attributes and tty_check_fg/bg/us: a cell's colours through the palette. Bold
    /// takes the bright entry for colours 0 to 7 unless the terminal has Nobr, and leaves
    /// the colour alone when there is none. The foreground and background are looked up
    /// twice, unless dimming made them RGB in between.
    pub fn apply(&self, st: &mut Style, nobr: bool, dimmed: bool) {
        for _ in 0..if dimmed { 1 } else { 2 } {
            let fg = match st.fg {
                Color::Idx(i) if i < 8 && st.attrs & BOLD != 0 && !nobr => Some(i + 8),
                c => index(c),
            };
            if let Some(c) = fg.and_then(|i| self.get(i)) {
                st.fg = c;
            }
            if let Some(c) = index(st.bg).and_then(|i| self.get(i)) {
                st.bg = c;
            }
        }
        if let Some(c) = index(st.us).and_then(|i| self.get(i)) {
            st.us = c;
        }
    }

    /// input_osc_4: `index;colour` pairs, a colour of `?` asking for the entry. Returns
    /// whether to redraw. `ask` is called for a query of an entry the palette lacks.
    pub fn osc_4(&mut self, arg: &[u8], bel: bool, replies: &mut Vec<u8>, mut ask: impl FnMut(u8, usize)) -> bool {
        let mut redraw = false;
        let mut rest = Some(arg);
        while let Some(s) = rest.filter(|s| !s.is_empty()) {
            let (n, after) = strtol(s);
            let Some(after) = after.strip_prefix(b";") else { break };
            let Ok(idx) = u8::try_from(n) else { break };
            let (spec, next) = match after.iter().position(|b| *b == b';') {
                Some(i) => (&after[..i], Some(&after[i + 1..])),
                None => (after, None),
            };
            rest = next;
            if spec == b"?" {
                match self.get(idx) {
                    Some(c) => reply(replies, idx, c, bel),
                    None => ask(idx, replies.len()),
                }
            } else if let Some(c) = std::str::from_utf8(spec).ok().and_then(super::theme::x11) {
                redraw |= self.set(idx, Some(c));
            }
        }
        redraw
    }

    /// input_osc_104: reset the listed entries, or (with none listed, where the caller
    /// also resets the foreground and background) all of them. Returns whether to redraw.
    pub fn osc_104(&mut self, arg: &[u8]) -> bool {
        if arg.is_empty() {
            self.clear();
            return true;
        }
        let mut redraw = false;
        let mut s = arg;
        while !s.is_empty() {
            let (n, after) = strtol(s);
            if !matches!(after.first(), None | Some(b';')) {
                break;
            }
            let Ok(idx) = u8::try_from(n) else { break };
            redraw |= self.set(idx, None);
            s = after.strip_prefix(b";").unwrap_or(after);
        }
        redraw
    }
}

/// strtol in base 10: the number (0 with none, and then nothing is consumed) and the rest.
fn strtol(s: &[u8]) -> (i64, &[u8]) {
    let mut i = s.iter().take_while(|b| matches!(b, b' ' | 9..=13)).count();
    let negative = s.get(i) == Some(&b'-');
    i += usize::from(matches!(s.get(i), Some(b'+' | b'-')));
    let digits = s[i..].iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return (0, s);
    }
    let n = s[i..i + digits].iter().fold(0i64, |n, b| n.saturating_mul(10).saturating_add(i64::from(b - b'0')));
    (if negative { -n } else { n }, &s[i + digits..])
}

/// input_osc_colour_reply for OSC 4: nothing for a colour with no RGB value.
fn reply(replies: &mut Vec<u8>, idx: u8, c: Color, bel: bool) {
    if let Some((r, g, b)) = features::colour_force_rgb(c) {
        let end = if bel { "\x07" } else { "\x1b\\" };
        replies.extend(format!("\x1b]4;{idx};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}{end}").bytes());
    }
}

/// An OSC 4 query the pane could not answer: its entry, terminator, and where in the
/// pane's replies it was made.
#[derive(Clone, Copy)]
pub struct Asked {
    pub idx: u8,
    pub bel: bool,
    pub at: usize,
}

/// input_request: a palette query waiting for a client's terminal, or a reply made after
/// one, held so the program gets its replies in order.
pub struct PaneRequest {
    pub at: Instant,
    pub kind: RequestKind,
}

pub enum RequestKind {
    Palette { client: ClientId, idx: u8, bel: bool },
    Queue(Vec<u8>),
}

impl Server {
    /// The pane-colours of a pane (of a popup, the global window options'), from the first
    /// level that has the option. A theme colour is the drawing client's, and with no
    /// client it has no RGB value.
    pub(super) fn pane_colour_defaults(&self, pane: PaneId, cid: Option<ClientId>) -> Option<Box<Table>> {
        const NAME: &str = "pane-colours";
        let window = self.window_of(pane).and_then(|w| self.windows.get(&w));
        let levels = [self.panes.get(&pane).map(|p| &p.options), window.map(|w| &w.options)];
        let options = levels.into_iter().flatten().find(|o| o.has(NAME)).unwrap_or(&self.opts_window);
        Palette::table(options.array_items(NAME), |value| {
            if !value.starts_with("theme") {
                return format::parse_color(value).unwrap_or_default();
            }
            let Some(cid) = cid else { return Color::Default };
            let ctx = vars::VarCtx { srv: self, t: self.target_for_pane(pane), client: Some(cid), extra: HashMap::new() };
            format::parse_style_with(&format!("fg={value}"), Style::default(), Some(&ctx)).map_or(Color::Default, |s| s.style.fg)
        })
    }

    /// The palette a pane's cells are drawn through for a client; None when it has none.
    pub(super) fn draw_pane_palette(&self, pane: PaneId, cid: ClientId) -> Option<Palette> {
        let mut palette = self.panes.get(&pane)?.parser.callbacks().palette.clone();
        palette.defaults = self.pane_colour_defaults(pane, Some(cid));
        (!palette.is_empty()).then_some(palette)
    }

    /// Send a pane the replies its output asked for, asking a terminal for the palette
    /// entries it lacks (input_add_request); replies after such a query wait for it.
    pub(super) fn pane_replies(&mut self, pane: PaneId, mut replies: Vec<u8>, asked: Vec<Asked>) {
        let mut done = 0;
        for a in asked {
            let rest = replies.split_off(a.at - done);
            self.queue_reply(pane, std::mem::replace(&mut replies, rest));
            done = a.at;
            self.ask_palette(pane, a.idx, a.bel);
        }
        self.queue_reply(pane, replies);
    }

    /// input_reply with add set.
    fn queue_reply(&mut self, pane: PaneId, reply: Vec<u8>) {
        if reply.is_empty() {
            return;
        }
        let Some(p) = self.panes.get_mut(&pane) else { return };
        if p.track.requests.is_empty() {
            p.send(reply);
        } else {
            p.track.requests.push(PaneRequest { at: Instant::now(), kind: RequestKind::Queue(reply) });
        }
    }

    /// Ask the most recently active client showing the pane's window for a palette entry.
    fn ask_palette(&mut self, pane: PaneId, idx: u8, bel: bool) {
        let client = self.request_client(pane);
        let (Some(client), Some(p)) = (client, self.panes.get_mut(&pane)) else { return };
        p.track.requests.push(PaneRequest { at: Instant::now(), kind: RequestKind::Palette { client, idx, bel } });
        if let Some(c) = self.clients.get_mut(&client) {
            c.send_tty(format!("\x1b]4;{idx};?\x1b\\").as_bytes());
        }
    }

    /// tty_keys_palette and input_request_reply: a terminal's OSC 4 reply answers the
    /// oldest query for that entry sent to it, dropping the older ones for others.
    pub(super) fn palette_reply(&mut self, cid: ClientId, raw: &[u8]) {
        let Some(body) = raw.strip_prefix(b"\x1b]4;").and_then(|s| s.strip_suffix(b"\x07").or_else(|| s.strip_suffix(b"\x1b\\"))) else { return };
        let (n, after) = strtol(body);
        let (Ok(idx), Some(spec)) = (u8::try_from(n), after.strip_prefix(b";")) else { return };
        let Some(colour) = std::str::from_utf8(spec).ok().and_then(super::theme::x11) else { return };
        let mut waiting: Vec<(Instant, PaneId, usize, u8)> = self.panes.iter()
            .flat_map(|(id, p)| p.track.requests.iter().enumerate().filter_map(|(i, r)| match r.kind {
                RequestKind::Palette { client, idx, .. } if client == cid => Some((r.at, *id, i, idx)),
                _ => None,
            }))
            .collect();
        waiting.sort_by_key(|w| (w.0, w.1, w.2));
        let older = waiting.iter().take_while(|w| w.3 != idx).count();
        let Some(&(_, pane, at, _)) = waiting.get(older) else { return };
        // later positions first, so the earlier ones stay where they are
        let mut dropped: Vec<(PaneId, usize)> = waiting[..older].iter().map(|w| (w.1, w.2)).collect();
        dropped.sort_unstable();
        let mut at = at;
        for &(id, i) in dropped.iter().rev() {
            if let Some(p) = self.panes.get_mut(&id) {
                p.track.requests.remove(i);
                at -= usize::from(id == pane && i < at);
            }
        }
        let Some(p) = self.panes.get_mut(&pane) else { return };
        let mut out = Vec::new();
        let mut taken = 0;
        for (i, r) in p.track.requests.iter().enumerate() {
            match &r.kind {
                RequestKind::Queue(data) => out.extend_from_slice(data),
                RequestKind::Palette { bel, .. } if i == at => reply(&mut out, idx, colour, *bel),
                RequestKind::Palette { .. } if i > at => break,
                RequestKind::Palette { .. } => {}
            }
            taken = i + 1;
        }
        p.track.requests.drain(..taken);
        p.send(out);
    }

    /// input_request_timer_callback: give up on old queries and send what waited.
    pub(super) fn request_timers(&mut self, now: Instant) {
        for p in self.panes.values_mut().filter(|p| !p.track.requests.is_empty()) {
            let mut out = Vec::new();
            p.track.requests.retain(|r| {
                let keep = now.saturating_duration_since(r.at) < REQUEST_TIMEOUT;
                if let (false, RequestKind::Queue(data)) = (keep, &r.kind) {
                    out.extend_from_slice(data);
                }
                keep
            });
            p.send(out);
        }
    }

    pub(super) fn request_deadline(&self) -> Option<Instant> {
        self.panes.values().filter_map(|p| p.track.requests.first()).map(|r| r.at + REQUEST_TIMEOUT).min()
    }
}
