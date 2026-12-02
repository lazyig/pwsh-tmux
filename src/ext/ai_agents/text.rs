//! A pane's text as the `ai-*` commands read it: no escape sequences, the rows of a
//! line that wraps joined into one line (as `capture-pane -J` joins them, but keeping
//! the blanks at the end of a wrapped row, which belong to the line).
//!
//! Lines are numbered for `ai-read -s`: the first history row's line is
//! `Screen::history_lines_dropped()` (lines that have left the top of the history) and
//! each row that does not wrap ends one line. A new width rewraps rows but keeps those
//! numbers (see vendor/vt100/PATCHES.md).

/// The rows `index` (history, then the visible screen) as text, and whether it wraps.
fn row_text(screen: &vt100::Screen, index: usize) -> (String, bool) {
    let (text, wrapped) = crate::cells::text_at(screen, index);
    if !wrapped {
        return (text, false);
    }
    // a wrapped row's trailing blanks are part of its line ("a b" wrapped after "a ")
    match screen.history_row(index) {
        Some(row) if !row.metadata().any(|(_, m)| m.tab_width != 0) => {
            let mut s = String::new();
            row.write_plain(&mut s, screen.size().1.get());
            (s, true)
        }
        _ => (text, true),
    }
}

/// Every line of a pane, history and screen.
pub struct Lines {
    /// The number of `lines[0]`.
    pub first: u64,
    pub lines: Vec<String>,
    /// The number of the line the first visible row is part of.
    pub screen_top: u64,
}

impl Lines {
    /// A dead pane's remain-on-exit message is written on a new line at the foot of the
    /// screen: the empty lines between it and what the command left are the rest of the
    /// screen the command did not use, and are left out as the end of a screen is.
    pub fn close_gap_before_last(&mut self) {
        let Some(last) = self.lines.iter().rposition(|l| !l.is_empty()) else { return };
        let keep = self.lines[..last].iter().rposition(|l| !l.is_empty()).map_or(0, |i| i + 1);
        if keep < last {
            self.lines.drain(keep..last);
        }
    }

    /// The number after the last line that is not empty (`first` when there is none):
    /// blank lines at the end (the rest of the screen) are not output.
    pub fn end(&self) -> u64 {
        self.first + self.lines.iter().rposition(|l| !l.is_empty()).map_or(0, |i| i + 1) as u64
    }

    /// The lines numbered `from` up to `end`, at most the last `last` of them, each
    /// with a newline.
    pub fn text(&self, from: u64, end: u64, last: Option<usize>) -> String {
        let a = from.saturating_sub(self.first) as usize;
        let b = (end.saturating_sub(self.first) as usize).min(self.lines.len());
        let mut sel = &self.lines[a.min(b)..b];
        if let Some(n) = last {
            sel = &sel[sel.len().saturating_sub(n)..];
        }
        let mut out = String::new();
        for l in sel {
            out.push_str(l);
            out.push('\n');
        }
        out
    }
}

/// The lines of the history and the visible screen.
pub fn lines(screen: &vt100::Screen) -> Lines {
    let total = screen.history_rows_len();
    let hist = screen.scrollback_len();
    let first = screen.history_lines_dropped();
    let mut out = Lines { first, lines: Vec::new(), screen_top: first };
    let mut line = String::new();
    for i in 0..total {
        let number = first + out.lines.len() as u64;
        if i == hist {
            out.screen_top = number;
        }
        let (text, wrapped) = row_text(screen, i);
        line.push_str(&text);
        if !wrapped || i + 1 == total {
            out.lines.push(std::mem::take(&mut line));
        }
    }
    out
}

/// Where a wait has looked so far: the history counters (rows added, generation) when
/// it last looked.
#[derive(Clone, Copy, Debug)]
pub struct Seen {
    added: u64,
    generation: u64,
}

impl Seen {
    /// Nothing of the history yet (only the screen will be looked at).
    pub fn now(screen: &vt100::Screen) -> Seen {
        let (added, _, generation) = screen.history_counters();
        Seen { added, generation }
    }

    /// As [`Seen::now`], but the last `rows` rows that went into the history are looked
    /// at too: a dead pane's remain-on-exit message scrolled its screen up a row.
    pub fn back(screen: &vt100::Screen, rows: u64) -> Seen {
        let (added, _, generation) = screen.history_counters();
        Seen { added: added.saturating_sub(rows), generation }
    }
}

/// The first line matching `re` of the rows that went into the history since `seen` and
/// the visible rows (a line that begins in the history is read whole). `seen` moves on
/// to now, so each history row is looked at once; the screen is looked at every time.
/// After the history was cleared or rewrapped (its generation changed) only the screen
/// is: those rows were looked at already, as the screen rows they were.
pub fn find(screen: &vt100::Screen, re: &fancy_regex::Regex, seen: &mut Seen) -> Option<String> {
    let (added, _, generation) = screen.history_counters();
    let hist = screen.scrollback_len();
    let total = screen.history_rows_len();
    let new = if generation == seen.generation { added.saturating_sub(seen.added).min(hist as u64) as usize } else { 0 };
    *seen = Seen { added, generation };
    let wraps = |i: usize| screen.history_row(i).is_some_and(|r| r.wrapped());
    let mut start = hist - new;
    while start > 0 && wraps(start - 1) {
        start -= 1;
    }
    let mut line = String::new();
    for i in start..total {
        let (text, wrapped) = row_text(screen, i);
        line.push_str(&text);
        if !wrapped || i + 1 == total {
            if re.is_match(&line).unwrap_or(false) {
                return Some(line);
            }
            line.clear();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU16;

    fn parser(rows: u16, cols: u16, hist: usize) -> vt100::Parser {
        vt100::Parser::new(NonZeroU16::new(rows).unwrap(), NonZeroU16::new(cols).unwrap(), hist)
    }

    #[test]
    fn lines_join_wrapped_rows_and_number_them() {
        let mut p = parser(4, 10, 100);
        p.process(b"one\r\ntwo is longer than ten\r\nthree\r\n$ ");
        let l = lines(p.screen());
        assert_eq!(l.first, 0);
        assert_eq!(&l.lines[..4], ["one", "two is longer than ten", "three", "$"]);
        assert_eq!(l.end(), 4);
        assert_eq!(l.text(1, l.end(), None), "two is longer than ten\nthree\n$\n");
        assert_eq!(l.text(0, l.end(), Some(2)), "three\n$\n");
        // a blank at the end of a wrapped row stays
        let mut p = parser(4, 4, 100);
        p.process(b"abc def\r\n");
        assert_eq!(lines(p.screen()).lines[0], "abc def");
    }

    #[test]
    fn numbers_survive_a_rewrap_and_the_history_limit() {
        let mut p = parser(5, 20, 3);
        for i in 0..12 {
            p.process(format!("line {i} {}\r\n", "x".repeat(i * 3)).as_bytes());
        }
        let number_of = |p: &vt100::Parser, text: &str| {
            let l = lines(p.screen());
            l.lines.iter().position(|x| x.starts_with(text)).map(|i| l.first + i as u64)
        };
        assert_eq!(number_of(&p, "line 11 "), Some(11));
        p.set_size(NonZeroU16::new(5).unwrap(), NonZeroU16::new(37).unwrap());
        assert_eq!(number_of(&p, "line 11 "), Some(11));
        assert!(lines(p.screen()).first > 0);
    }

    #[test]
    fn find_looks_at_new_history_and_the_screen() {
        let re = fancy_regex::Regex::new("^ready").unwrap();
        let mut p = parser(3, 20, 100);
        p.process(b"ready old\r\na\r\nb\r\nc\r\n");
        // "ready old" is in the history before the wait starts: not looked at
        let mut seen = Seen::now(p.screen());
        assert_eq!(find(p.screen(), &re, &mut seen), None);
        // it scrolls through the screen into the history between two looks
        p.process(b"ready now\r\nd\r\ne\r\nf\r\n");
        assert_eq!(find(p.screen(), &re, &mut seen).as_deref(), Some("ready now"));
        assert_eq!(find(p.screen(), &re, &mut seen), None);
        // on the screen it is found every time
        p.process(b"ready again");
        assert_eq!(find(p.screen(), &re, &mut seen).as_deref(), Some("ready again"));
        assert_eq!(find(p.screen(), &re, &mut seen).as_deref(), Some("ready again"));
    }

    #[test]
    fn a_dead_panes_message_line_scrolls_nothing_out_of_sight() {
        // the command's last line was at the top of a full screen; the remain-on-exit
        // message's new line at the foot scrolled it into the history
        let re = fancy_regex::Regex::new("^done").unwrap();
        let mut p = parser(4, 20, 100);
        p.process(b"done\r\n\r\n\r\n");
        p.process(b"\x1b[r\x1b[4;1H\r\nPane is dead\r");
        assert_eq!(find(p.screen(), &re, &mut Seen::now(p.screen())), None);
        assert_eq!(find(p.screen(), &re, &mut Seen::back(p.screen(), 1)).as_deref(), Some("done"));
        let mut l = lines(p.screen());
        assert_eq!(l.text(l.first, l.end(), None), "done\n\n\n\nPane is dead\n");
        l.close_gap_before_last();
        assert_eq!(l.text(l.first, l.end(), None), "done\nPane is dead\n");
    }
}
