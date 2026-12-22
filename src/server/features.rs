//! Terminal features of a client's outer terminal (tmux `terminal-features` / `-T`):
//! what the renderer may send it.

use std::collections::BTreeMap;
use std::sync::Arc;

/// A client's terminal capabilities: terminfo's with terminal-overrides applied
/// (overrides). Clients whose terminal and overrides give the same capabilities as
/// terminfo share one copy of them; a change makes the client its own. The flag says
/// terminfo describes the terminal (no Windows console is).
#[derive(Clone, Debug, Default)]
pub struct Caps(Arc<BTreeMap<String, String>>, bool);

impl std::ops::Deref for Caps {
    type Target = BTreeMap<String, String>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Caps {
    pub fn insert(&mut self, name: String, value: String) -> Option<String> {
        Arc::make_mut(&mut self.0).insert(name, value)
    }

    #[cfg(test)]
    pub fn remove(&mut self, name: &str) -> Option<String> {
        Arc::make_mut(&mut self.0).remove(name)
    }

    /// The terminal has a terminfo entry: what it lacks is not there (an empty value is
    /// a capability it lacks or terminal-overrides removed), rather than left to the
    /// client's usual sequences.
    pub fn from_terminfo(&self) -> bool {
        self.1
    }

    /// The capabilities of a terminal whose `infocmp -1 -x` output is `text`, without
    /// reading the local terminfo database.
    #[cfg(test)]
    pub fn from_infocmp(text: &str) -> Caps {
        let caps = parse_capabilities(text);
        let known = !caps.is_empty();
        Caps(Arc::new(caps), known)
    }
}

/// tmux's tty_features table, in its order (client_termfeatures lists features this way).
pub const KNOWN: &[&str] = &[
    "256", "appesc", "bpaste", "ccolour", "clipboard", "hyperlinks", "cstyle", "extkeys", "focus", "ignorefkeys", "margins", "mouse", "osc7",
    "overline", "progressbar", "rectfill", "RGB", "sixel", "strikethrough", "sync", "title", "usstyle", "utf8",
];

/// A bit for each of KNOWN, then the terminfo colors stand-ins (not features, never
/// listed) and Setulc and Setulc1 (underline colour, which the usstyle feature also gives).
const fn bit(f: &str) -> u32 {
    1 << match f.as_bytes() {
        b"256" => 0, b"appesc" => 1, b"bpaste" => 2, b"ccolour" => 3, b"clipboard" => 4, b"hyperlinks" => 5,
        b"cstyle" => 6, b"extkeys" => 7, b"focus" => 8, b"ignorefkeys" => 9, b"margins" => 10, b"mouse" => 11,
        b"osc7" => 12, b"overline" => 13, b"progressbar" => 14, b"rectfill" => 15, b"RGB" => 16, b"sixel" => 17,
        b"strikethrough" => 18, b"sync" => 19, b"title" => 20, b"usstyle" => 21, b"utf8" => 22,
        b"t256" => 23, b"16" => 24, b"mono" => 25, b"Setulc" => 26, b"Setulc1" => 27,
        _ => return 0,
    }
}

const COLOURS: u32 = bit("t256") | bit("16") | bit("mono");

/// A client's terminal features: those enabled and those removed with `feature@`
/// (term_features and term_nofeatures), and what the terminal can do with the
/// capabilities it ends up with (`on`, what has() answers).
///
/// tmux decides most things from capabilities, not features: a feature adds its
/// capabilities (tty_apply_features) and terminal-overrides can add or remove any one of
/// them, so Tc@ with the RGB feature still leaves setrgbf and RGB colours. settle works
/// `on` out from the capabilities after tty_term_create; until then a listed feature is on.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Features {
    listed: u32,
    removed: u32,
    on: u32,
    /// The attribute capabilities of a terminal terminfo describes (None: no terminfo, a
    /// Windows console, which takes every attribute as it is).
    attrs: Option<AttrCaps>,
    /// default-terminal is screen or screen-*: tty_set_italics then writes smso, not sitm.
    screen_term: bool,
}

/// What a terminal can do for the text attributes tty_attributes writes (tty.c:2727-2760): the
/// SGR number each capability sets, 0 for a capability the terminal lacks. A capability that
/// is not a plain SGR (CSI, a number and m) counts as the usual number.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct AttrCaps {
    bold: u8,
    dim: u8,
    sitm: u8,
    smso: u8,
    blink: u8,
    rev: u8,
    invis: u8,
    smul: u8,
    /// ncv (no_color_video): the attributes not shown with colours, as attribute bits.
    ncv: u16,
}

/// tty_check_ncv (tmux 3.8a): the attributes the bits of a terminal's ncv leave out.
fn ncv_attrs(n: i64) -> u16 {
    use crate::cells::{ACS, ALL_UNDERLINE, BLINK, BOLD, DIM, HIDDEN, INVERSE, ITALIC};
    [(2, ALL_UNDERLINE), (4, INVERSE), (8, BLINK), (16, DIM), (32, BOLD), (64, HIDDEN), (256, ACS), (32768, ITALIC)]
        .iter().filter(|(bit, _)| n & bit != 0).fold(0, |a, (_, attr)| a | attr)
}

/// The SGR number a capability sets, `usual` when it is some other sequence, 0 when missing.
fn sgr_number(v: &super::terminfo::Value, usual: u8) -> u8 {
    let super::terminfo::Value::Str(s) = v else { return 0 };
    if s.is_empty() { return 0; }
    s.strip_prefix("\x1b[").and_then(|r| r.split('m').next().filter(|_| r.contains('m'))).and_then(|n| n.parse().ok()).unwrap_or(usual)
}

impl Features {
    /// tty_set_italics reads default-terminal each time it writes italics.
    pub fn set_default_terminal(&mut self, name: &str) {
        self.screen_term = name == "screen" || name.starts_with("screen-");
    }

    /// The attributes tty_attributes can write to this terminal (tty.c:2694-2760): bold, dim,
    /// blink, hidden and underline need their capabilities; italics are sitm (unless
    /// default-terminal is screen), else smso, which a terminal with the usual standout shows
    /// as reverse video; reverse is rev, else smso. An attribute without any is not written.
    /// tty_check_ncv (tmux 3.8a): the attributes a terminal does not show together with
    /// colours (terminfo ncv) left out of a cell with a colour.
    pub fn no_colour_attrs(&self, attrs: u16) -> u16 {
        self.attrs.map_or(attrs, |c| attrs & !c.ncv)
    }

    pub fn fit_attrs(&self, attrs: u16) -> u16 {
        use crate::cells::{BLINK, BOLD, DIM, HIDDEN, INVERSE, ITALIC, UNDERLINE};
        let Some(c) = self.attrs else { return attrs };
        let mut out = attrs;
        for (bit, number) in [(BOLD, c.bold), (DIM, c.dim), (BLINK, c.blink), (HIDDEN, c.invis), (UNDERLINE, c.smul)] {
            if number == 0 { out &= !bit; }
        }
        if attrs & ITALIC != 0 && (c.sitm == 0 || self.screen_term) {
            // smso: SGR 3 on a screen terminal's own entry, else the standout, as reverse
            out &= !ITALIC;
            match c.smso {
                0 => {}
                3 => out |= ITALIC,
                _ => out |= INVERSE,
            }
        }
        if attrs & INVERSE != 0 && c.rev == 0 && c.smso == 0 { out &= !INVERSE; }
        out
    }

    /// What the terminal can do: a feature's capabilities are there (or, for 256, utf8,
    /// ignorefkeys and sixel, the feature is listed), or a colors stand-in. Runs for every
    /// style drawn, so a bit test.
    #[inline]
    pub fn has(&self, f: &str) -> bool {
        self.on & bit(f) != 0
    }

    /// Whether `feature` is in the list (term_features, client_termfeatures).
    pub fn listed(&self, f: &str) -> bool {
        self.listed & bit(f) != 0
    }

    pub(super) fn add(&mut self, list: &str) {
        self.parse(list, &[',', ':']);
    }

    /// The terminfo colors stand-ins ("t256", "16", "mono"): not features, so never listed.
    fn set_colours(&mut self, cap: &str) {
        self.on |= bit(cap);
    }

    /// tty_parse_features: a trailing `@` removes a feature and keeps later lists from adding it
    /// back; an unknown name ends the list.
    pub fn parse(&mut self, list: &str, sep: &[char]) {
        self.parse_tracking(list, sep, true);
    }

    /// `track` false is the client's -T (tmux.c, tty_parse_features with no disabled set):
    /// a removal there keeps nothing out.
    fn parse_tracking(&mut self, list: &str, sep: &[char], track: bool) {
        for f in list.split(sep) {
            let (name, remove) = match f.strip_suffix('@') { Some(n) => (n, true), None => (f, false) };
            // pwsh-tmux aliases for RGB and 256
            let name = match name { "Tc" | "24bit" | "truecolor" => "RGB", "256color" => "256", other => other };
            let Some(known) = KNOWN.iter().find(|k| k.eq_ignore_ascii_case(name)) else { break };
            let b = bit(known);
            // what the feature's capabilities give, until settle
            let gives = if b == bit("usstyle") { b | bit("Setulc") | bit("Setulc1") } else { b };
            if remove {
                self.listed &= !b;
                self.on &= !gives;
                if track { self.removed |= b; }
            } else if self.removed & b == 0 {
                self.listed |= b;
                self.on |= gives;
            }
            // TERM_256COLOURS comes with the 256 and RGB features
            self.on = (self.on & !bit("256")) | if self.listed & (bit("256") | bit("RGB")) != 0 { bit("256") } else { 0 };
        }
    }

    /// Tests: a feature out of the list, as if it had never been added.
    #[cfg(test)]
    pub fn remove(&mut self, f: &str) {
        self.listed &= !bit(f);
        self.on &= !bit(f);
    }

    /// tty_term_create and tty_update_features: what the terminal can do with the
    /// capabilities it has once terminfo, terminal-overrides and the listed features are
    /// applied (tty_term_has where tmux writes or tests a capability).
    fn settle(&mut self, term: &str, table: &[String]) {
        use super::terminfo::{code, describe_with, terminfo, Value};
        let mut info = terminfo(term);
        // no terminfo (Windows, or a TERM the database lacks): kmous and smxx for any TERM
        // but dumb, linux and vt1xx, unless terminal-features or -T removed mouse or
        // strikethrough
        if info.is_empty() && !term.is_empty() && term != "dumb" && term != "linux" && !term.starts_with("vt1") {
            for (name, value, f) in [("kmous", "\x1b[M", "mouse"), ("smxx", "\x1b[9m", "strikethrough")] {
                if self.removed & bit(f) == 0 {
                    info.push((name.into(), Value::Str(value.into())));
                }
            }
        }
        let no_terminfo = info.is_empty();
        let codes = describe_with(info, term, table, self);
        let has = |name: &str| code(name).is_some_and(|i| codes[i] != Value::Missing);
        let mut on = (self.on & COLOURS) | (self.listed & (bit("ignorefkeys") | bit("sixel") | bit("utf8")));
        if self.listed & (bit("256") | bit("RGB")) != 0 {
            on |= bit("256");
        }
        for (f, present) in [
            // tty_start_tty, tty_update_features, tty_update_mode
            ("appesc", has("Enesc")), ("bpaste", has("Enbp")), ("extkeys", has("Eneks")), ("focus", has("Enfcs")),
            ("mouse", has("kmous")),
            // tty_force_cursor_colour, tty_update_cursor
            ("ccolour", has("Cs") || has("Cr")), ("cstyle", has("Ss") || has("Se")),
            // tty_set_selection, tty_hyperlink, tty_set_title, tty_set_path, tty_sync_start
            ("clipboard", has("Ms")), ("hyperlinks", has("Hls")), ("title", has("tsl") && has("fsl")),
            ("osc7", has("Swd") && has("fsl")), ("sync", has("Sync")), ("progressbar", has("Spb")),
            // tty_attributes, tty_colours_us
            ("overline", has("Smol")), ("strikethrough", has("smxx")), ("usstyle", has("Smulx")), ("Setulc", has("Setulc")), ("Setulc1", has("Setulc1")),
            // tty_term_apply_overrides: TERM_RGBCOLOURS, TERM_DECSLRM, TERM_DECFRA
            ("RGB", has("setrgbf") && has("setrgbb")), ("margins", has("Cmg") && has("Clmg")), ("rectfill", has("Rect")),
        ] {
            if present {
                on |= bit(f);
            }
        }
        self.attrs = (!no_terminfo).then(|| {
            let at = |name: &str, usual: u8| code(name).map_or(0, |i| sgr_number(&codes[i], usual));
            let ncv = match code("ncv").map(|i| &codes[i]) {
                Some(super::terminfo::Value::Num(n)) => ncv_attrs(*n),
                _ => 0,
            };
            AttrCaps { bold: at("bold", 1), dim: at("dim", 2), sitm: at("sitm", 3), smso: at("smso", 7), blink: at("blink", 5), rev: at("rev", 7), invis: at("invis", 8), smul: at("smul", 4), ncv }
        });
        self.on = on;
    }

    /// tty_keys_device_attributes2 / tty_keys_extended_device_attributes.
    pub fn device_report(&mut self, raw: &[u8]) -> bool {
        let name = if let Some(body) = raw.strip_prefix(b"\x1bP>|").and_then(|s| s.strip_suffix(b"\x1b\\")) {
            let body = String::from_utf8_lossy(body);
            [("iTerm2 ", "iTerm2"), ("tmux ", "tmux"), ("XTerm(", "XTerm"), ("mintty ", "mintty"),
                ("foot(", "foot"), ("WezTerm ", "WezTerm"), ("ghostty ", "ghostty"), ("Rio ", "Rio")]
                .into_iter().find(|(prefix, _)| body.starts_with(prefix)).map(|(_, name)| name)
        } else if let Some(body) = raw.strip_prefix(b"\x1b[>").and_then(|s| s.strip_suffix(b"c")) {
            match body.split(|b| *b == b';').next() {
                Some(b"77") => Some("mintty"), Some(b"84") => Some("tmux"), Some(b"85") => Some("rxvt-unicode"), _ => None,
            }
        } else { return false };
        for list in name.map(default_features).unwrap_or(&[]) {
            self.add(list);
        }
        true
    }

    /// client_colours (format_cb_client_colours): only the RGB and 256 features count as
    /// more than 16 colours; otherwise terminfo colors, which is capped at 16.
    pub fn colours(&self) -> u32 {
        let on = |f: &str| self.on & bit(f) != 0;
        if on("RGB") { 16777216 } else if on("256") { 256 }
        else if on("16") || on("t256") { 16 } else if on("mono") { 2 } else { 8 }
    }

    /// Whether 256-colour cells can be drawn: TERM_256COLOURS or terminfo colors#256
    /// (tty_check_fg/tty_check_bg).
    pub fn render_256(&self) -> bool {
        self.on & (bit("256") | bit("t256")) != 0
    }

    pub fn list(&self) -> String {
        KNOWN.iter().filter(|f| self.listed(f)).copied().collect::<Vec<_>>().join(",")
    }
}

/// tty_default_features: what tmux enables for a terminal it identifies, by its secondary or
/// extended device attributes (device_report) or, before any reply, by TERM_PROGRAM or TERM.
fn default_features(name: &str) -> &'static [&'static str] {
    const BASE: &str = "256,RGB,bpaste,clipboard,mouse,strikethrough,title";
    match name {
        "mintty" => &[BASE, "appesc,ccolour,cstyle,extkeys,margins,overline,usstyle"],
        "tmux" => &[BASE, "ccolour,cstyle,extkeys,focus,overline,usstyle,hyperlinks,progressbar"],
        "rxvt-unicode" => &["256,bpaste,ccolour,cstyle,mouse,title,ignorefkeys"],
        "iTerm2" | "iTerm.app" => &[BASE, "cstyle,extkeys,margins,usstyle,sync,osc7,hyperlinks,progressbar"],
        "foot" => &[BASE, "ccolour,cstyle,extkeys,usstyle,sync,osc7,hyperlinks"],
        "WezTerm" => &[BASE, "ccolour,cstyle,extkeys,focus,hyperlinks,margins,usstyle"],
        "ghostty" => &[BASE, "ccolour,cstyle,extkeys,focus,margins,overline,hyperlinks,osc7,sync,usstyle,progressbar"],
        "Rio" | "rio" => &[BASE, "ccolour,cstyle,focus,overline,hyperlinks,osc7,sync,usstyle,progressbar"],
        "XTerm" => &[BASE, "ccolour,cstyle,extkeys,focus"],
        _ => &[],
    }
}

pub fn fnmatch(pat: &str, s: &str) -> bool {
    fn m(p: &[char], s: &[char]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some('*'), _) => m(&p[1..], s) || (!s.is_empty() && m(p, &s[1..])),
            (Some('?'), Some(_)) => m(&p[1..], &s[1..]),
            (Some(a), Some(b)) if a == b => m(&p[1..], &s[1..]),
            _ => false,
        }
    }
    m(&pat.chars().collect::<Vec<_>>(), &s.chars().collect::<Vec<_>>())
}

/// `term`: the client's TERM (empty for a Windows console client), `colorterm`: its COLORTERM,
/// `table`: terminal-features entries ("pattern:feature:feature"), `extra`: the `-T` list.
/// Without terminfo, the TERM name stands in for its colors capability: "t256" (colors#256,
/// which is not the 256 feature), "16" (16 or 88 colours) or "mono" (none, as dumb and vt100).
#[cfg(test)]
pub fn compute(term: &str, colorterm: &str, table: &[String], extra: &str) -> Features {
    compute_named(term, "", colorterm, table, extra)
}

pub fn compute_named(term: &str, program: &str, colorterm: &str, table: &[String], extra: &str) -> Features {
    // tmux order: -T, terminal-features, COLORTERM, then what the terminal is known to support;
    // a `feature@` removal keeps the later additions out. A removal in -T does not (tmux.c
    // parses it with no disabled set), except without terminfo (a Windows console, which has
    // no TERM, or a TERM the database lacks), where the features below and the kmous and
    // smxx stand-ins (Features::settle) come from pwsh-tmux and -T is the one way to turn
    // them off for a client.
    let mut f = Features::default();
    f.parse_tracking(extra, &[':', ','], super::terminfo::terminfo(term).is_empty());
    for entry in table {
        // the pattern is read like an override (`::` is a colon), the features split at `:`
        let pat = override_tokens(entry).swap_remove(0);
        let rest = entry.get(pat.len() + pat.matches(':').count() + 1..).unwrap_or("");
        if !pat.is_empty() && fnmatch(&pat, term) && !rest.is_empty() {
            f.parse(rest, &[':']);
        }
    }
    // tty_term_create: COLORTERM truecolor/24bit is RGB, any other value with 256 in it is 256
    if colorterm.eq_ignore_ascii_case("truecolor") || colorterm.eq_ignore_ascii_case("24bit") {
        f.add("RGB");
    } else if colorterm.contains("256") {
        f.add("256");
    }
    let vt = term.strip_prefix("vt").is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()));
    if term == "dumb" || (vt && !term.contains("color")) { f.set_colours("mono"); }
    if term.contains("16color") || term.contains("88color") || term == "rxvt-unicode" || term == "xterm" { f.set_colours("16"); }
    if term.is_empty() {
        // Windows console / Windows Terminal: a modern VT implementation
        f.add("RGB,mouse,bpaste,title,ccolour,cstyle,focus,clipboard,strikethrough,sync,usstyle,overline,hyperlinks");
    } else if term != "dumb" {
        // (mouse and strikethrough come from kmous and smxx, bpaste, focus and title with a
        // VT100-like terminal: overrides)
        if term.contains("256col") || term.contains("direct") || term.starts_with("tmux") || term.starts_with("alacritty") || term.starts_with("xterm-kitty") || term.starts_with("foot") || term.starts_with("wezterm") || term.starts_with("xterm-ghostty") {
            f.set_colours("t256");
        }
        if term.contains("direct") {
            f.add("RGB");
        }
    }
    let lower = term.to_ascii_lowercase();
    let name = if lower.contains("wezterm") || program.eq_ignore_ascii_case("wezterm") { "WezTerm" } else if lower.contains("ghostty") { "ghostty" } else { program };
    for list in default_features(name) {
        f.add(list);
    }
    f
}

/// Nearest xterm-256 colour for an RGB value.
pub fn rgb_to_256(r: u8, g: u8, b: u8) -> u8 {
    let cube = |v: u8| -> u8 { if v < 48 { 0 } else if v < 114 { 1 } else { (v - 35) / 40 } };
    let (cr, cg, cb) = (cube(r), cube(g), cube(b));
    let level = |c: u8| -> u8 { if c == 0 { 0 } else { 55 + c * 40 } };
    let cube_idx = 16 + 36 * cr + 6 * cg + cb;
    let cube_dist = dist((r, g, b), (level(cr), level(cg), level(cb)));
    let avg = (r as u32 + g as u32 + b as u32) / 3;
    let gray_i = if avg > 238 { 23 } else { (avg.saturating_sub(3) / 10) as u8 };
    let gv = 8 + 10 * gray_i;
    if dist((r, g, b), (gv, gv, gv)) < cube_dist { 232 + gray_i } else { cube_idx }
}

fn dist(a: (u8, u8, u8), b: (u8, u8, u8)) -> u32 {
    let d = |x: u8, y: u8| (x as i32 - y as i32).pow(2) as u32;
    d(a.0, b.0) + d(a.1, b.1) + d(a.2, b.2)
}

const ANSI16: [(u8, u8, u8); 16] = [
    (0, 0, 0), (128, 0, 0), (0, 128, 0), (128, 128, 0), (0, 0, 128), (128, 0, 128), (0, 128, 128), (192, 192, 192),
    (128, 128, 128), (255, 0, 0), (0, 255, 0), (255, 255, 0), (0, 0, 255), (255, 0, 255), (0, 255, 255), (255, 255, 255),
];

pub(super) fn idx_to_rgb(i: u8) -> (u8, u8, u8) {
    match i {
        0..=15 => ANSI16[i as usize],
        16..=231 => {
            let i = i - 16;
            let l = |c: u8| if c == 0 { 0 } else { 55 + c * 40 };
            (l(i / 36), l((i / 6) % 6), l(i % 6))
        }
        _ => {
            let v = 8 + 10 * (i - 232);
            (v, v, v)
        }
    }
}

/// colour_force_rgb with tmux's colour_256toRGB table; None for the default colour.
pub fn colour_force_rgb(c: vt100::Color) -> Option<(u8, u8, u8)> {
    match c {
        vt100::Color::Rgb(r, g, b) => Some((r, g, b)),
        vt100::Color::Idx(i) | vt100::Color::Palette(i) => Some(idx_to_rgb(i)),
        vt100::Color::Default => None,
    }
}

#[cfg(test)]
pub fn rgb_to_16(r: u8, g: u8, b: u8) -> u8 {
    (0..16u8).min_by_key(|i| dist((r, g, b), ANSI16[*i as usize])).unwrap()
}

/// tmux colour_256to16 table.
pub fn idx_to_16(i: u8) -> u8 {
    const TABLE: [u8; 256] = [
        0,  1,  2,  3,  4,  5,  6,  7,  8,  9, 10, 11, 12, 13, 14, 15,
        0,  4,  4,  4, 12, 12,  2,  6,  4,  4, 12, 12,  2,  2,  6,  4,
		12, 12,  2,  2,  2,  6, 12, 12, 10, 10, 10, 10, 14, 12, 10, 10,
		10, 10, 10, 14,  1,  5,  4,  4, 12, 12,  3,  8,  4,  4, 12, 12,
        2,  2,  6,  4, 12, 12,  2,  2,  2,  6, 12, 12, 10, 10, 10, 10,
		14, 12, 10, 10, 10, 10, 10, 14,  1,  1,  5,  4, 12, 12,  1,  1,
        5,  4, 12, 12,  3,  3,  8,  4, 12, 12,  2,  2,  2,  6, 12, 12,
		10, 10, 10, 10, 14, 12, 10, 10, 10, 10, 10, 14,  1,  1,  1,  5,
		12, 12,  1,  1,  1,  5, 12, 12,  1,  1,  1,  5, 12, 12,  3,  3,
        3,  7, 12, 12, 10, 10, 10, 10, 14, 12, 10, 10, 10, 10, 10, 14,
        9,  9,  9,  9, 13, 12,  9,  9,  9,  9, 13, 12,  9,  9,  9,  9,
		13, 12,  9,  9,  9,  9, 13, 12, 11, 11, 11, 11,  7, 12, 10, 10,
		10, 10, 10, 14,  9,  9,  9,  9,  9, 13,  9,  9,  9,  9,  9, 13,
        9,  9,  9,  9,  9, 13,  9,  9,  9,  9,  9, 13,  9,  9,  9,  9,
        9, 13, 11, 11, 11, 11, 11, 15,  0,  0,  0,  0,  0,  0,  8,  8,
        8,  8,  8,  8,  7,  7,  7,  7,  7,  7, 15, 15, 15, 15, 15, 15
    ];
    TABLE[i as usize]
}

/// Downgrades a colour to what the terminal can show.
pub fn fit_color(c: vt100::Color, f: &Features) -> vt100::Color {
    use vt100::Color::*;
    match c {
        Rgb(r, g, b) if !f.has("RGB") => {
            if f.render_256() {
                Idx(rgb_to_256(r, g, b))
            } else {
                Idx(idx_to_16(rgb_to_256(r, g, b)))
            }
        }
        Palette(i) if !f.render_256() => Idx(idx_to_16(i)),
        Idx(i) if i >= 16 && !f.render_256() => {
            Idx(idx_to_16(i))
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::terminfo::TestEntries;

    /// Entries like the terminfo database's (only what these tests read).
    const CUP: &str = "cup=\\E[%i%p1%d;%p2%dH";
    const XTERM: &[&str] = &["XT", "clear=\\E[H\\E[2J", CUP, "colors#0x100", "kmous=\\E[<", "smxx=\\E[9m", "Ss=\\E[%p1%d q", "Se=\\E[2 q",
        "Cs=\\E]12;%p1%s\\007", "Cr=\\E]112\\007", "Ms=\\E]52;%p1%s;%p2%s\\007"];
    const LINUX: &[&str] = &["clear=\\E[H\\E[J", CUP, "colors#8", "kmous=\\E[M"];
    const SCREEN: &[&str] = &["clear=\\E[H\\E[J", CUP, "colors#8", "kmous=\\E[M"];
    const RXVT: &[&str] = &["clear=\\E[H\\E[2J", CUP, "colors#0x100", "kmous=\\E[M", "tsl=\\E]2;", "fsl=^G"];
    const VT52: &[&str] = &["clear=\\EH\\EJ", "cup=\\EY%p1%' '%+%c%p2%' '%+%c"];

    fn entries() -> TestEntries {
        TestEntries::new(&[("xterm-256color", XTERM), ("tmux-256color", XTERM), ("linux", LINUX), ("screen", SCREEN),
            ("rxvt-unicode-256color", RXVT), ("vt52", VT52), ("dumb", &[])])
    }

    /// tty_attributes (tty.c:2727-2760) writes an attribute only with its capability, and
    /// tty_set_italics writes smso where there is no sitm (or default-terminal is screen):
    /// bold italic is bold then standout (reverse) on linux and vt100.
    #[test]
    fn attributes_follow_the_terminals_capabilities() {
        use crate::cells::{BLINK, BOLD, DIM, HIDDEN, INVERSE, ITALIC, UNDERLINE};
        const ALL: u16 = BOLD | DIM | ITALIC | UNDERLINE | INVERSE | BLINK | HIDDEN;
        let _t = TestEntries::new(&[
            ("linux", &["bold=\\E[1m", "dim=\\E[2m", "blink=\\E[5m", "smul=\\E[4m", "smso=\\E[7m", "rev=\\E[7m", "kmous=\\E[M"]),
            ("vt100", &["bold=\\E[1m10002>", "blink=\\E[5m10002>", "smul=\\E[4m10002>", "smso=\\E[7m10002>", "rev=\\E[7m10002>"]),
            ("xterm-256color", &["bold=\\E[1m", "dim=\\E[2m", "sitm=\\E[3m", "blink=\\E[5m", "smul=\\E[4m", "smso=\\E[7m", "rev=\\E[7m", "invis=\\E[8m"]),
            ("screen", &["bold=\\E[1m", "sitm=\\E[3m", "smso=\\E[3m", "smul=\\E[4m"]),
        ]);
        let fit = |term: &str, screen: bool, attrs: u16| {
            let mut f = settled(term, "", &[], &[], "").0;
            f.set_default_terminal(if screen { "screen-256color" } else { "tmux-256color" });
            f.fit_attrs(attrs)
        };
        // linux: no sitm (italics are standout), no invis
        assert_eq!(fit("linux", false, BOLD | ITALIC), BOLD | INVERSE);
        assert_eq!(fit("linux", false, ALL), BOLD | DIM | UNDERLINE | INVERSE | BLINK);
        // vt100 has no dim either (its padding is stripped from the numbers)
        assert_eq!(fit("vt100", false, ALL), BOLD | UNDERLINE | INVERSE | BLINK);
        // xterm has sitm and invis; screen as default-terminal asks for smso instead
        assert_eq!(fit("xterm-256color", false, ALL), ALL);
        assert_eq!(fit("xterm-256color", true, ITALIC), INVERSE);
        // screen's own smso is italics (SGR 3); it has no rev, so reverse is smso too, and no
        // dim, blink or invis
        assert_eq!(fit("screen", false, ALL), BOLD | ITALIC | UNDERLINE | INVERSE);
        assert_eq!(fit("screen", true, ITALIC), ITALIC);
        // no terminfo (a Windows console): as they are
        let _t = TestEntries::new(&[("linux", &[])]);
        assert_eq!(fit("linux", false, ALL), ALL);
    }

    /// tty_term_create strips $<..> padding from every string capability (tty-term.c:599);
    /// this is vt100's entry as infocmp -1 -x prints it.
    #[test]
    fn terminfo_strings_lose_their_padding() {
        let info = "#\tReconstructed via infocmp from file: /usr/share/terminfo/v/vt100\nvt100|vt100-am|DEC VT100 (w/advanced video),\n\tam,\n\tcols#80,\n\tclear=\\E[H\\E[J$<50>,\n\tcsr=\\E[%i%p1%d;%p2%dr,\n\tcup=\\E[%i%p1%d;%p2%dH$<5>,\n\tel=\\E[K$<3>,\n\trev=\\E[7m$<2>,\n\tsgr0=\\E[m\\017$<2>,\n";
        let caps = parse_capabilities(info);
        assert_eq!(caps.get("clear").map(String::as_str), Some("\x1b[H\x1b[J"));
        assert_eq!(caps.get("cup").map(String::as_str), Some("\x1b[%i%p1%d;%p2%dH"));
        assert_eq!(caps.get("sgr0").map(String::as_str), Some("\x1b[m\x0f"));
        assert_eq!(caps.get("csr").map(String::as_str), Some("\x1b[%i%p1%d;%p2%dr"));
        assert!(!caps.contains_key("smcup") && !caps.contains_key("cols") && !caps.contains_key("am"));
        assert!(!caps.values().any(|v| v.contains("$<")));
        // no csr: kept as removed (can_scroll)
        assert_eq!(parse_capabilities("x|y,\n\tclear=\\E[H\\E[J,\n").get("csr").map(String::as_str), Some(""));
        assert!(parse_capabilities("").is_empty());
    }

    #[test]
    fn computes_features() {
        let table = vec!["xterm*:clipboard:ccolour:cstyle:focus:title".to_string(), "screen*:title".to_string()];
        let x = compute("xterm-256color", "", &table, "");
        // terminfo colors#256 draws 256 colours but is not the 256 feature
        assert!(x.render_256() && !x.has("256") && x.has("clipboard") && !x.has("RGB"));
        assert_eq!((x.colours(), x.list().contains("256")), (16, false));
        assert_eq!(compute("xterm-256color", "rxvt-256color", &table, "").colours(), 256);
        assert_eq!(compute("xterm", "TrueColor", &table, "").colours(), 16777216);
        assert_eq!(compute("screen-256color", "", &table, "256").colours(), 256);
        // terminfo colors: none (vt100) is 2, 8 stays 8, 16 and 88 are 16
        for (term, n) in [("vt100", 2), ("vt220", 2), ("dumb", 2), ("vte-256color", 16), ("linux", 8), ("screen", 8), ("xterm-16color", 16), ("rxvt-unicode", 16), ("xterm-88color", 16)] {
            assert_eq!(compute(term, "", &table, "").colours(), n, "{term}");
        }
        assert!(compute("xterm-256color", "truecolor", &table, "").has("RGB"));
        assert!(!compute("linux", "", &table, "").has("256"));
        assert!(compute("linux", "", &table, "RGB,sync").has("sync"));
        let w = compute("", "", &table, "");
        assert!(w.has("RGB") && w.has("sync"));
        assert!(compute("screen", "", &table, "Tc").has("RGB"));
    }

    fn settled(term: &str, colorterm: &str, features: &[&str], overrides: &[&str], extra: &str) -> (Features, Caps) {
        let mut f = compute(term, colorterm, &features.iter().map(|s| s.to_string()).collect::<Vec<_>>(), extra);
        let caps = overrides_for(term, overrides, &mut f);
        (f, caps)
    }

    /// client_termfeatures as tmux 3.8 lists it (no device attributes reply): the default
    /// terminal-features, then bpaste,focus,title for any VT100-like terminal
    /// (tty-term.c:662-677). kmous and smxx are capabilities, not listed features.
    #[test]
    fn vt100_like_terminals_list_bpaste_focus_title() {
        let _t = entries();
        let table = ["xterm*:clipboard:ccolour:cstyle:focus:title", "screen*:title", "rxvt*:ignorefkeys"];
        let listed = |term: &str, overrides: &[&str], extra: &str| settled(term, "", &table, overrides, extra).0;
        for (term, list) in [
            ("linux", "bpaste,focus,title"), ("tmux-256color", "bpaste,focus,title"), ("screen", "bpaste,focus,title"),
            ("rxvt-unicode-256color", "bpaste,focus,ignorefkeys,title"), ("xterm-256color", "bpaste,ccolour,clipboard,cstyle,focus,title"),
            // vt52's clear is not CSI and it has no XT
            ("vt52", ""),
        ] {
            assert_eq!(listed(term, &[], "").list(), list, "{term}");
        }
        let x = listed("xterm-256color", &[], "");
        assert!(x.has("mouse") && x.has("strikethrough") && x.has("title"));
        // XT is only the VT100-like flag: XT@ leaves xterm's title (clear is still CSI), XT
        // gives a terminal all three
        assert_eq!(listed("xterm-256color", &["xterm*:XT@"], "").list(), "bpaste,ccolour,clipboard,cstyle,focus,title");
        assert_eq!(listed("vt52", &["vt52:XT"], "").list(), "bpaste,focus,title");
        // a terminal-features removal keeps them out; one in -T does not (tmux.c parses -T
        // with no disabled set)
        assert_eq!(settled("xterm-256color", "", &["xterm*:title@"], &[], "").0.list(), "bpaste,focus");
        assert_eq!(listed("linux", &[], "title@").list(), "bpaste,focus,title");
        // an override that removes a capability turns off what needs it, and leaves the
        // feature listed
        let m = listed("xterm-256color", &["xterm*:Ms@:Enbp@:Tc"], "");
        assert_eq!(m.list(), "bpaste,ccolour,clipboard,cstyle,focus,RGB,title");
        assert!(!m.has("clipboard") && !m.has("bpaste") && m.has("RGB"));
        // without terminfo the TERM name decides (theme::vt100_like): clear is CSI but for dumb
        assert_eq!(listed("dumb", &[], "").list(), "");
        assert_eq!(listed("dumb", &["dumb:XT"], "").list(), "bpaste,focus,title");
        assert_eq!(listed("no-such-terminal", &[], "").list(), "bpaste,focus,title");
    }

    /// tty_start_tty and tty_update_mode send the mouse modes when the terminal has kmous,
    /// whatever its features: terminfo linux has it and vt52 does not. Without terminfo
    /// (Windows) the TERM name stands in for kmous and smxx.
    #[test]
    fn mouse_and_strikethrough_follow_kmous_and_smxx() {
        let _t = entries();
        let on = |term: &str, overrides: &[&str], extra: &str| {
            let f = settled(term, "", &[], overrides, extra).0;
            (f.has("mouse"), f.has("strikethrough"))
        };
        assert_eq!(on("linux", &[], ""), (true, false));
        assert_eq!(on("screen", &[], ""), (true, false));
        assert_eq!(on("vt52", &[], ""), (false, false));
        assert_eq!(on("xterm-256color", &[], ""), (true, true));
        // -T removes the listed feature only; terminal-overrides remove the capability
        assert_eq!(on("xterm-256color", &[], "mouse@,strikethrough@"), (true, true));
        assert_eq!(on("xterm-256color", &["xterm*:kmous@:smxx@"], ""), (false, false));
        assert_eq!(on("vt52", &["vt52:kmous=\\E[M"], ""), (true, false));
        assert_eq!(on("vt52", &[], "mouse,strikethrough"), (true, true));
        // no terminfo entry: not for linux, vt1xx or dumb; terminal-features mouse@ removes it
        let _t = TestEntries::new(&[("linux", &[]), ("vt52", &[]), ("vt100", &[]), ("xterm-256color", &[])]);
        assert_eq!(on("linux", &[], ""), (false, false));
        assert_eq!(on("vt100", &[], ""), (false, false));
        assert_eq!(on("dumb", &[], ""), (false, false));
        assert_eq!(on("vt52", &[], ""), (true, true));
        assert_eq!(on("xterm-256color", &[], ""), (true, true));
        assert_eq!(on("xterm-256color", &["xterm*:kmous@"], ""), (false, true));
        let f = settled("xterm-256color", "", &["xterm*:mouse@"], &[], "").0;
        assert!(!f.has("mouse") && f.has("strikethrough"));
        assert_eq!(on("xterm-256color", &[], "mouse@"), (false, true));
    }

    /// tty_term_create: terminal-overrides, the features' capabilities, terminal-overrides
    /// again. Removing one capability removes only that one: what the feature gave and the
    /// override did not remove still works.
    #[test]
    fn an_override_removes_one_capability_not_the_feature() {
        let _t = entries();
        let x = |colorterm: &str, features: &[&str], overrides: &[&str]| settled("xterm-256color", colorterm, features, overrides, "");
        // setrgbf and setrgbb come from the RGB feature, so RGB colours stay (TERM_RGBCOLOURS)
        let (f, _) = x("truecolor", &[], &["xterm*:Tc@"]);
        assert!(f.has("RGB") && f.listed("RGB") && f.colours() == 16777216);
        assert_eq!(x("", &["xterm*:RGB"], &["xterm*:Tc@:RGB@"]).0.colours(), 16777216);
        // without setrgbf there is no RGB colour, but the feature's TERM_256COLOURS stays
        let (f, _) = x("truecolor", &[], &["xterm*:setrgbf@"]);
        assert!(!f.has("RGB") && f.has("256") && f.colours() == 256);
        // Dsbp@ leaves Enbp, Se@ leaves Ss (the default cursor is then Ss 0)
        let (f, caps) = x("", &["xterm*:cstyle"], &["xterm*:Dsbp@:Se@"]);
        assert!(f.has("bpaste") && f.has("cstyle"));
        assert_eq!((cursor_sequence(&caps, 0).as_str(), cursor_sequence(&caps, 5).as_str()), ("\x1b[0 q", "\x1b[5 q"));
        let (f, _) = x("", &["xterm*:cstyle:ccolour"], &["xterm*:Ss@:Cs@"]);
        assert!(f.has("cstyle") && f.has("ccolour"));
        let (f, _) = x("", &["xterm*:cstyle:ccolour"], &["xterm*:Ss@:Se@:Cs@:Cr@:Enbp@"]);
        assert!(!f.has("cstyle") && !f.has("ccolour") && !f.has("bpaste") && f.listed("bpaste"));
        // a capability an override adds works without the feature
        let (f, _) = x("", &[], &["xterm*:Sync=\\E[?2026%?%p1%{1}%-%tl%eh%;:Smol=\\E[53m"]);
        assert!(f.has("sync") && f.has("overline") && !f.listed("sync"));
        // the same without terminfo (Windows)
        let _t = TestEntries::new(&[("xterm-256color", &[])]);
        let (f, _) = x("truecolor", &["xterm*:clipboard"], &["xterm*:Tc@:Ms@"]);
        assert!(f.has("RGB") && !f.has("clipboard"));
    }

    /// A Windows console (no TERM) is given a list of features after -T, so a removal in
    /// -T keeps them out (tmux has no such client). With terminfo, -T is tmux's.
    #[test]
    fn console_features_can_be_removed_with_t() {
        let f = settled("", "", &[], &[], "mouse@,RGB@").0;
        assert!(!f.has("mouse") && !f.has("RGB") && f.has("bpaste") && f.has("strikethrough"));
        assert!(!f.list().split(',').any(|f| f == "mouse" || f == "RGB"));
        let f = settled("", "", &[], &[], "").0;
        assert!(f.has("mouse") && f.has("RGB") && f.colours() == 16777216);
        // a later reply does not bring them back
        let mut f = settled("", "", &[], &[], "mouse@").0;
        assert!(f.device_report(b"\x1bP>|XTerm(400)\x1b\\"));
        update("", &[], &mut f);
        assert!(!f.has("mouse") && f.has("extkeys"));
    }

    /// tty_term_create alone decides TERM_VT100LIKE and the RGB feature from Tc/RGB; a
    /// later reply (tty_update_features) applies the features and the overrides only.
    #[test]
    fn vt100_features_are_added_once() {
        let _t = entries();
        let mut f = compute("vt52", "", &[], "");
        overrides_for("vt52", &[], &mut f);
        assert_eq!(f.list(), "");
        update("vt52", &["vt52:XT:Tc".into()], &mut f);
        assert_eq!(f.list(), "");
        overrides_for("vt52", &["vt52:XT:Tc"], &mut f);
        assert_eq!(f.list(), "bpaste,focus,RGB,title");
    }

    /// tty_apply_features: the title feature's tsl replaces terminfo's (rxvt-unicode has
    /// OSC 2); an override still wins.
    #[test]
    fn feature_capabilities_replace_terminfo() {
        let _t = entries();
        let caps = |term: &str, overrides: &[&str]| settled(term, "", &[], overrides, "title,cstyle").1;
        let c = caps("rxvt-unicode-256color", &[]);
        assert_eq!((c["tsl"].as_str(), c["fsl"].as_str()), ("\x1b]0;", "\x07"));
        assert_eq!(caps("rxvt-unicode-256color", &["rxvt*:tsl=\\E]2;"])["tsl"], "\x1b]2;");
        // not listed, the title is terminfo's (tty_set_title needs only tsl and fsl)
        let (f, c) = settled("rxvt-unicode-256color", "", &[], &["rxvt*:XT@:clear=\\EH\\EJ"], "");
        assert!(f.has("title") && !f.listed("title") && c["tsl"] == "\x1b]2;");
        // nothing to replace without terminfo: the renderer's defaults are the features'
        assert!(caps("no-such-terminal-here", &[]).get("tsl").is_none());
    }

    fn overrides_for(term: &str, table: &[&str], f: &mut Features) -> Caps {
        overrides(term, &table.iter().map(|s| s.to_string()).collect::<Vec<_>>(), f)
    }

    #[test]
    fn colors_override_sets_terminfo_colours_not_the_256_feature() {
        let mut f = compute("screen", "", &[], "");
        overrides("screen", &["screen:colors=256".into()], &mut f);
        assert!(f.render_256() && !f.has("256") && f.colours() == 16);
        overrides("screen", &["screen:colors=8".into()], &mut f);
        assert!(!f.render_256() && f.colours() == 8);
        overrides("screen", &["screen:colors@".into()], &mut f);
        assert_eq!(f.colours(), 2);
        let mut f = compute("xterm-256color", "", &[], "256");
        overrides("xterm-256color", &["xterm*:colors=8".into()], &mut f);
        assert!(f.has("256") && f.colours() == 256);
    }

    /// csr (render.rs scrolls a region with it): terminfo's, gone with `csr@` or a terminfo
    /// entry without it, an override's otherwise.
    #[test]
    fn csr_from_terminfo_and_overrides() {
        let mut f = Features::default();
        let caps = |term: &str, table: &[&str], f: &mut Features| {
            overrides(term, &table.iter().map(|s| s.to_string()).collect::<Vec<_>>(), f).get("csr").cloned()
        };
        // no terminfo (an unknown TERM, Windows): nothing, so the renderer's own
        assert_eq!(caps("no-such-terminal-here", &[], &mut f), None);
        assert_eq!(caps("no-such-terminal-here", &["no-such*:csr@"], &mut f).as_deref(), Some(""));
        assert_eq!(caps("no-such-terminal-here", &["no-such*:csr=\\E[%i%p1%d;%p2%dr"], &mut f).as_deref(), Some("\x1b[%i%p1%d;%p2%dr"));
        // terminfo is not installed everywhere these run
        if terminfo_capabilities("xterm-256color").is_empty() || terminfo_capabilities("vt52").is_empty() {
            return;
        }
        assert_eq!(caps("xterm-256color", &[], &mut f).as_deref(), Some("\x1b[%i%p1%d;%p2%dr"));
        assert_eq!(caps("xterm-256color", &["xterm*:csr@"], &mut f).as_deref(), Some(""));
        assert_eq!(caps("vt52", &[], &mut f).as_deref(), Some(""));
    }

    #[test]
    fn colour_downgrade() {
        assert_eq!(rgb_to_256(255, 0, 0), 196);
        assert_eq!(rgb_to_256(128, 128, 128), 244);
        assert_eq!(rgb_to_16(250, 10, 10), 9);
        let only16 = Features::default();
        assert_eq!(fit_color(vt100::Color::Idx(196), &only16), vt100::Color::Idx(9));
        let mut c256 = Features::default();
        c256.add("256");
        assert_eq!(fit_color(vt100::Color::Rgb(0, 0, 0), &c256), vt100::Color::Idx(16));
    }
}

/// tty_term_create from terminal-overrides on: the capabilities used by our VT renderer
/// (terminfo's, then the overrides, the features' capabilities and the overrides again)
/// and the features that come with them. String capabilities are retained so an explicit
/// Ss/Se is never replaced by cstyle.
///
/// terminfo's capabilities are shared with the other clients of the same terminal and
/// copied only once an override or a feature changes them.
pub fn overrides(term: &str, table: &[String], features: &mut Features) -> Caps {
    capabilities(term, table, features, true)
}

/// tty_update_features, when a terminal's reply adds features: their capabilities, then
/// terminal-overrides again. Whether the terminal is VT100-like, and the RGB feature from
/// Tc or RGB, were decided when it was created.
pub fn update(term: &str, table: &[String], features: &mut Features) -> Caps {
    capabilities(term, table, features, false)
}

fn capabilities(term: &str, table: &[String], features: &mut Features, create: bool) -> Caps {
    let terminfo = terminfo_capabilities(term);
    let known = !terminfo.is_empty();
    let mut caps = Caps(terminfo, known);
    apply_overrides(term, table, features, &mut caps);
    if create {
        // tty-term.c:662-677: a VT100-like terminal (XT, or clear starting with CSI) has these
        if super::theme::vt100_like(term, table) {
            features.add("bpaste,focus,title");
        }
        // tty-term.c:679-683: Tc or RGB without setrgbf and setrgbb is the RGB feature
        use super::terminfo::{code, describe, Value};
        let codes = describe(term, table, &Features::default());
        let at = |name: &str| code(name).map(|i| &codes[i]);
        let has = |name: &str| at(name).is_some_and(|v| *v != Value::Missing);
        if (at("Tc") == Some(&Value::Flag(true)) || has("RGB")) && !(has("setrgbf") && has("setrgbb")) {
            features.add("RGB");
        }
    }
    // tty_apply_features: a feature's capabilities replace terminfo's, except cstyle's
    // (TERM_NOREPLACE). Those terminfo lacks are left to the renderer's defaults, which are
    // the features' own; flags are not kept here.
    for f in KNOWN.iter().filter(|f| **f != "cstyle" && features.listed(f)) {
        for cap in super::terminfo::feature_capabilities(f) {
            let cap = override_tokens(cap).concat();
            let (name, value) = match cap.split_once('=') {
                Some((n, v)) => (n, super::terminfo::unvis(v)),
                None if cap.ends_with('@') => (&cap[..cap.len() - 1], String::new()),
                None => continue,
            };
            if caps.get(name).is_some_and(|v| !v.is_empty() && *v != value) {
                caps.insert(name.to_string(), value);
            }
        }
    }
    apply_overrides(term, table, features, &mut caps);
    features.settle(term, table);
    caps
}

/// tty_term_apply_overrides; `colors` stands for terminfo colours.
fn apply_overrides(term: &str, table: &[String], features: &mut Features, caps: &mut Caps) {
    for entry in table {
        let parts = override_tokens(entry);
        let mut parts = parts.iter().map(String::as_str);
        if !fnmatch(parts.next().unwrap_or(""), term) { continue; }
        for cap in parts.filter(|c| !c.is_empty()) {
            let (name, value) = cap.split_once('=').map(|(n, v)| (n, v.to_string()))
                .unwrap_or_else(|| (cap.trim_end_matches('@'), if cap.ends_with('@') { String::new() } else { "1".into() }));
            if name == "colors" {
                // terminfo colors, not the 256 feature: what tty_check_fg/bg and client_colours
                // read when neither 256 nor RGB is set
                features.on &= !COLOURS;
                match value.parse::<u32>().unwrap_or(0) {
                    n if n >= 256 => features.set_colours("t256"),
                    n if n >= 16 => features.set_colours("16"),
                    n if n >= 8 => {}
                    _ => features.set_colours("mono"),
                }
            }
            // tty_term_override: strunvis, which keeps ^G as two characters (terminfo's own
            // caret notation is decoded in parse_capabilities)
            let value = super::terminfo::unvis(&value);
            if caps.get(name) != Some(&value) {
                caps.insert(name.to_string(), value);
            }
        }
    }
}

/// tty_term_override_next: split at `:`, where `::` is a literal colon.
pub fn override_tokens(s: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != ':' { out.last_mut().unwrap().push(c); }
        else if chars.peek() == Some(&':') { chars.next(); out.last_mut().unwrap().push(':'); }
        else { out.push(String::new()); }
    }
    out
}

fn decode_capability(s: &str) -> String {
    let mut out = String::new(); let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some('E' | 'e') => out.push('\x1b'), Some('n') => out.push('\n'), Some('r') => out.push('\r'),
                Some('t') => out.push('\t'), Some(c @ '0'..='7') => {
                    let mut n = c.to_digit(8).unwrap();
                    for _ in 0..2 { if chars.clone().next().is_some_and(|c| ('0'..='7').contains(&c)) { n = n * 8 + chars.next().unwrap().to_digit(8).unwrap(); } }
                    if let Some(c) = char::from_u32(n) { out.push(c); }
                }
                Some(c) => out.push(c), None => out.push('\\'),
            },
            '^' => if let Some(c) = chars.next() { out.push(if c == '?' { '\x7f' } else { ((c as u8) & 31) as char }); },
            c => out.push(c),
        }
    }
    out
}

pub fn cursor_style(s: &str) -> u8 {
    match s { "blinking-block" => 1, "block" => 2, "blinking-underline" => 3, "underline" => 4, "blinking-bar" => 5, "bar" => 6, _ => 0 }
}

/// tty_update_cursor: the default cursor is Se, or Ss 0 when Se is missing (an override
/// that removes it leaves it empty).
pub fn cursor_sequence(caps: &std::collections::BTreeMap<String, String>, style: u8) -> String {
    if style == 0 { if let Some(se) = caps.get("Se").filter(|se| !se.is_empty()) { return se.clone(); } }
    string_capability(caps, "Ss", "\x1b[%p1%d q", &[&style.to_string()])
}

/// tmux ignores malformed width entries, including reversed or invalid ranges.
pub fn codepoint_widths(entries: &[String]) -> Vec<(u32, u32, u16)> {
    entries.iter().filter_map(|s| {
        let (range, width) = s.split_once('=')?;
        let width = width.parse::<u16>().ok().filter(|n| *n <= 2)?;
        let cp = |s: &str| s.strip_prefix("U+").and_then(|s| u32::from_str_radix(s, 16).ok()).filter(|n| *n > 0 && *n <= 0x10ffff);
        let (a, b) = if range.starts_with("U+") {
            if let Some((a, b)) = range.split_once('-') { (cp(a)?, cp(b)?) } else { let n = cp(range)?; (n, n) }
        } else { let mut chars = range.chars(); let ch = chars.next()?; if chars.next().is_some() { return None; } (ch as u32, ch as u32) };
        (a <= b).then_some((a, b, width))
    }).collect()
}

/// Windows consoles have no terminfo database; use their native VT capabilities.
#[cfg(windows)]
fn terminfo_capabilities(_term: &str) -> Arc<BTreeMap<String, String>> {
    #[cfg(test)]
    if let Some(text) = super::terminfo::test_entry(_term) {
        return Arc::new(parse_capabilities(&text));
    }
    Default::default()
}

#[cfg(unix)]
fn terminfo_capabilities(term: &str) -> Arc<BTreeMap<String, String>> {
    use std::sync::{Mutex, OnceLock};
    #[cfg(test)]
    if let Some(text) = super::terminfo::test_entry(term) {
        return Arc::new(parse_capabilities(&text));
    }
    static CACHE: OnceLock<Mutex<BTreeMap<String, Arc<BTreeMap<String, String>>>>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap();
    if let Some(caps) = cache.get(term) { return caps.clone(); }
    let mut caps = BTreeMap::new();
    if !term.is_empty() && !term.starts_with('-') {
        if let Ok(output) = std::process::Command::new(super::terminfo::infocmp()).args(["-1", "-x", term]).output() {
            if output.status.success() {
                caps = parse_capabilities(&String::from_utf8_lossy(&output.stdout));
            }
        }
    }
    let caps = Arc::new(caps);
    if cache.len() < 128 { cache.insert(term.to_string(), caps.clone()); }
    caps
}

/// The string capabilities in `infocmp -1 -x` output, without their $<..> padding, as
/// tty_term_create reads them (tty-term.c:599, tty_term_strip): vt100's clear is
/// \E[H\E[J$<50>, which would otherwise reach the terminal as text.
#[cfg_attr(all(windows, not(test)), allow(dead_code))]
fn parse_capabilities(text: &str) -> BTreeMap<String, String> {
    let mut caps = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim().trim_end_matches(',');
        if let Some((name, value)) = line.split_once('=') {
            caps.insert(name.to_string(), super::terminfo::strip_padding(&decode_capability(value)));
        }
    }
    // a terminfo entry without csr cannot scroll a region (render.rs, can_scroll); kept
    // as `csr@` keeps it, which a later csr= override replaces
    if !caps.is_empty() {
        caps.entry("csr".into()).or_default();
    }
    caps
}

/// Expand the parameter forms used by VT cursor and selection capabilities.
pub fn string_capability(caps: &std::collections::BTreeMap<String, String>, name: &str, fallback: &str, params: &[&str]) -> String {
    super::termcap::expand(caps.get(name).map(String::as_str).unwrap_or(fallback), params).unwrap_or_default()
}
