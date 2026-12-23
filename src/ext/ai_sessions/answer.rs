//! Answers the questions that come up in a pane where a restore typed a Claude Code
//! Remote Control command, for [`FOR`] after that and with at most [`MOST`] sends of
//! keys:
//!
//! - a yes/no question near the cursor, each once (`@ai-claude-rc-answer`,
//!   `@ai-claude-rc-answer-keys`);
//! - Claude Code asking to trust the folder the server was recorded in ([`super::trust`],
//!   `@ai-claude-rc-trust`), which the yes/no answer is never given to.
//!
//! The server loop reads the pane's screen when it has had output, at most every
//! [`EVERY`].

use super::trust::{self, Cursor};
use crate::server::{PaneId, Server};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long after its command is typed a pane's questions are answered.
const FOR: Duration = Duration::from_secs(60);
/// The most times keys are sent to a pane.
const MOST: u32 = 3;
/// The least time between two readings of a pane's screen.
const EVERY: Duration = Duration::from_millis(300);
/// The time from output to the reading, for the rest of what is being drawn to come.
const SETTLE: Duration = Duration::from_millis(100);
/// The most Down keys sent to a trust dialog, and the time the screen has to show what
/// one did before another is sent.
const DOWNS: u32 = 2;
const DOWN_AGAIN: Duration = Duration::from_secs(1);
/// The rows read above and below the cursor's.
const ABOVE: usize = 12;
const BELOW: usize = 4;

/// A restored pane being watched for questions.
#[derive(Debug)]
pub struct Watch {
    generation: u32,
    /// The directory the server was recorded in.
    cwd: String,
    /// The trust question on the screen was answered (Enter sent).
    trusted: bool,
    /// The Down keys sent to the dialog on the screen, and when the last one was.
    downs: u32,
    down_at: Option<Instant>,
    until: Instant,
    answers: u32,
    /// The questions answered that are still on the screen.
    shown: Vec<String>,
    /// When the screen is to be read (None: no output since it was).
    due: Option<Instant>,
    read: Option<Instant>,
}

impl Watch {
    fn new(generation: u32, cwd: &str, now: Instant) -> Watch {
        Watch { generation, cwd: cwd.to_string(), trusted: false, downs: 0, down_at: None, until: now + FOR, answers: 0, shown: Vec::new(), due: None, read: None }
    }

    pub fn due(&self) -> Option<Instant> {
        self.due
    }

    /// The pane had output.
    pub fn output(&mut self, now: Instant) {
        if self.due.is_none() {
            self.due = Some(next_read(self.read, now));
        }
    }

    /// Whether nothing more is answered.
    fn over(&self, now: Instant) -> bool {
        now >= self.until || self.answers >= MOST
    }

    /// The visible screen's lines, read now: None when they ask no trust question, else
    /// the keys to send for it (none: it is left to the user). `on`: it may be answered.
    fn trust(&mut self, lines: &[String], on: bool, home: Option<&Path>, now: Instant) -> Option<&'static [&'static str]> {
        self.due = None;
        self.read = Some(now);
        let dialog = trust::dialog(lines);
        let Some(folder) = dialog.as_ref().map(|d| d.folder.as_str()).or_else(|| trust::prompt(lines)) else {
            (self.trusted, self.downs, self.down_at) = (false, 0, None);
            return None;
        };
        if !on || self.over(now) || self.trusted || !trust::same_folder(folder, &self.cwd, home.filter(|_| dialog.is_none())) {
            return Some(&[]);
        }
        let keys: &[&str] = match dialog.map(|d| d.cursor) {
            None => &["y", "Enter"],
            Some(Cursor::Yes) => &["Enter"],
            Some(Cursor::Other) if self.downs < DOWNS => {
                // the screen may not show the last Down yet
                if let Some(until) = self.down_at.map(|t| t + DOWN_AGAIN).filter(|t| now < *t) {
                    self.due = Some(until);
                    return Some(&[]);
                }
                (self.downs, self.down_at) = (self.downs + 1, Some(now));
                &["Down"]
            }
            Some(_) => return Some(&[]),
        };
        self.trusted = keys != ["Down"];
        self.answers += 1;
        Some(keys)
    }

    /// The screen's lines, read now: the question to answer, if the lowest one on the
    /// screen has not been answered.
    fn look(&mut self, lines: &[String], now: Instant) -> Option<String> {
        self.due = None;
        self.read = Some(now);
        if self.over(now) {
            return None;
        }
        let asked: Vec<String> = lines.iter().filter(|l| !trust::is_prompt(l)).filter_map(|l| question(l)).collect();
        self.shown.retain(|q| asked.contains(q));
        let last = asked.last()?;
        if self.shown.contains(last) {
            return None;
        }
        self.shown.push(last.clone());
        self.answers += 1;
        Some(last.clone())
    }
}

/// When a screen with output at `now`, last read at `read`, is to be read: once the rest
/// of what is being drawn has come, and at most every [`EVERY`].
pub(crate) fn next_read(read: Option<Instant>, now: Instant) -> Instant {
    let settled = now + SETTLE;
    read.map_or(settled, |t| settled.max(t + EVERY))
}

/// The yes/no question a line asks: its text up to the `(y/n)`, `[Y/n]`, `y/n?`,
/// `(yes/no)` or `[yes/no]` (in lower case, without what a spinner or a box draws before
/// it, and without what follows, such as the answer echoed). None when it asks none.
fn question(line: &str) -> Option<String> {
    let line = line.to_ascii_lowercase();
    let marked = ["(y/n)", "[y/n]", "(yes/no)", "[yes/no]"].iter().filter_map(|m| line.rfind(m).map(|i| i + m.len()));
    let asked = line.match_indices("y/n?").filter(|(i, _)| !line[..*i].ends_with(|c: char| c.is_alphanumeric())).map(|(i, m)| i + m.len());
    let end = marked.chain(asked).max()?;
    Some(line[..end].trim_start_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '(' | '[')).to_string())
}

/// The keys an answer sends (`send-keys` key names), from the two options' values: none
/// when answering is off.
fn keys(answer: Option<&str>, keys: Option<&str>) -> Vec<String> {
    if crate::ext::is_off(answer) {
        return Vec::new();
    }
    keys.unwrap_or("y Enter").split_whitespace().map(str::to_string).collect()
}

fn option<'a>(srv: &'a Server, name: &str) -> Option<&'a str> {
    srv.opts_session.get(name).or_else(|| srv.opts_server.get(name))
}

/// A restore typed a claude-rc command, recorded in `cwd`, into `pane`.
pub fn watch(srv: &mut Server, pane: PaneId, cwd: &str, now: Instant) {
    if let Some(generation) = srv.panes.get(&pane).map(|p| p.generation) {
        srv.ext.ai.answers.insert(pane, Watch::new(generation, cwd, now));
    }
}

/// Reads the screens that are due, and drops the watches that are over.
pub fn tick(srv: &mut Server) {
    if srv.ext.ai.answers.is_empty() {
        return;
    }
    let now = Instant::now();
    let due: Vec<PaneId> = srv.ext.ai.answers.iter().filter(|(_, w)| w.due.is_some_and(|t| t <= now)).map(|(p, _)| *p).collect();
    for pane in due {
        look(srv, pane, now);
    }
    srv.ext.ai.answers.retain(|_, w| !w.over(now));
}

/// The last reading of `pane`'s screen: it is watched no more.
pub fn finish(srv: &mut Server, pane: PaneId) {
    if srv.ext.ai.answers.contains_key(&pane) {
        look(srv, pane, Instant::now());
        srv.ext.ai.answers.remove(&pane);
    }
}

/// Reads `pane`'s screen and answers the question there.
fn look(srv: &mut Server, pane: PaneId, now: Instant) {
    let Some(generation) = srv.ext.ai.answers.get(&pane).map(|w| w.generation) else { return };
    let Some(p) = srv.panes.get(&pane).filter(|p| p.generation == generation && p.dead.is_none()) else {
        srv.ext.ai.answers.remove(&pane);
        return;
    };
    // a frame being drawn, or a mode that would take the keys: later
    if p.mode.is_some() || p.screen().synchronized_output() {
        if let Some(w) = srv.ext.ai.answers.get_mut(&pane) {
            w.due = Some(now + EVERY);
        }
        return;
    }
    let (visible, lines) = (trust::screen_lines(p.screen()), lines_at_cursor(p.screen()));
    // (with synchronize-panes the keys would go to the window's other panes too)
    let synchronized = srv.window_of(pane).is_some_and(|w| srv.opt_window_on(Some(w), "synchronize-panes"));
    let answer = keys(option(srv, "@ai-claude-rc-answer"), option(srv, "@ai-claude-rc-answer-keys"));
    let trust_on = !crate::ext::is_off(option(srv, "@ai-claude-rc-trust"));
    let home = crate::server::procinfo::home_dir().map(PathBuf::from);
    let Some(w) = srv.ext.ai.answers.get_mut(&pane) else { return };
    if synchronized {
        w.due = None;
        return;
    }
    let target = format!("%{pane}");
    let (keys, what): (Vec<String>, String) = match w.trust(&visible, trust_on, home.as_deref(), now) {
        Some([]) => return,
        Some(keys) => (keys.iter().map(|k| k.to_string()).collect(), format!("the question to trust {}", w.cwd)),
        None if answer.is_empty() => {
            w.due = None;
            return;
        }
        None => {
            let Some(question) = w.look(&lines, now) else { return };
            (answer, format!("\"{question}\""))
        }
    };
    let mut argv = vec!["send-keys", "-t", &target, "--"];
    argv.extend(keys.iter().map(String::as_str));
    let message = match super::run(srv, &argv) {
        Ok(_) => format!("ai-sessions: answered {what} in {target} with {}", keys.join(" ")),
        Err(e) => format!("ai-sessions: {what} in {target} not answered: {e}"),
    };
    srv.add_message(&message);
}

/// The lines of the visible screen around the cursor, wrapped rows joined.
fn lines_at_cursor(screen: &vt100::Screen) -> Vec<String> {
    let top = screen.scrollback_len();
    let rows = screen.size().0.get() as usize;
    let cursor = screen.cursor_position().0 as usize;
    let mut out = Vec::new();
    let mut line = String::new();
    for row in cursor.saturating_sub(ABOVE)..rows.min(cursor + BELOW + 1) {
        let (text, wrapped) = crate::cells::text_at(screen, top + row);
        line.push_str(&text);
        if !wrapped {
            out.push(std::mem::take(&mut line));
        }
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yes_no_questions() {
        for (line, asked) in [
            ("Continue? (y/n)", "continue? (y/n)"),
            ("Enable Remote Control? (Y/n) ", "enable remote control? (y/n)"),
            ("Proceed [y/N]: y", "proceed [y/n]"),
            ("  ⠋ Overwrite? [Y/n]", "overwrite? [y/n]"),
            ("│ Trust this folder (yes/no)? │", "trust this folder (yes/no)"),
            ("Are you sure [yes/no]", "are you sure [yes/no]"),
            ("Continue y/n?", "continue y/n?"),
            ("(y/n)", "(y/n)"),
        ] {
            assert_eq!(question(line).as_deref(), Some(asked), "{line}");
        }
        for line in ["", "yes or no", "y/n", "(y/n/a)", "(yes/nope)", "any/n? maybe", "day/n?", "1. Yes  2. No", "claude remote-control --continue", "/tmp/y/n"] {
            assert_eq!(question(line), None, "{line}");
        }
    }

    #[test]
    fn each_question_once_three_in_all_within_a_minute() {
        let l = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut w = Watch::new(0, "/w", start);
        assert_eq!(w.look(&l(&["$ claude rc"]), at(1)), None);
        assert_eq!(w.look(&l(&["A? (y/n)"]), at(2)).as_deref(), Some("a? (y/n)"));
        // still there, also with the answer echoed
        assert_eq!(w.look(&l(&["A? (y/n) y"]), at(3)), None);
        // another below it, then only the first again: that one was answered
        assert_eq!(w.look(&l(&["A? (y/n) y", "B? (y/n)"]), at(4)).as_deref(), Some("b? (y/n)"));
        assert_eq!(w.look(&l(&["A? (y/n) y", "done"]), at(5)), None);
        assert!(!w.over(at(5)));
        // gone, then asked again
        assert_eq!(w.look(&l(&["ok"]), at(6)), None);
        assert_eq!(w.look(&l(&["A? (y/n)"]), at(7)).as_deref(), Some("a? (y/n)"));
        // three answers
        assert!(w.over(at(7)));
        assert_eq!(w.look(&l(&["C? (y/n)"]), at(8)), None);
        // a minute
        let mut w = Watch::new(0, "/w", start);
        assert!(!w.over(at(59)) && w.over(at(60)));
        assert_eq!(w.look(&l(&["A? (y/n)"]), at(60)), None);
    }

    #[test]
    fn output_is_read_soon_but_not_too_often() {
        let start = Instant::now();
        let mut w = Watch::new(0, "/w", start);
        assert_eq!(w.due(), None);
        w.output(start);
        w.output(start + Duration::from_millis(50));
        assert_eq!(w.due(), Some(start + SETTLE));
        w.look(&[], start + SETTLE);
        assert_eq!(w.due(), None);
        w.output(start + SETTLE);
        assert_eq!(w.due(), Some(start + SETTLE + EVERY));
    }

    #[test]
    fn a_trust_dialog_is_answered_on_yes_only() {
        use super::trust::tests::{shown, HOME_WHY};
        let cwd = if cfg!(windows) { "C:/w/p" } else { "/w/p" };
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let screen = |folder: &str, on| shown(folder, on, HOME_WHY);
        let gone = ["$ ".to_string()];
        let none: &[&str] = &[];
        // Down, then Enter once
        let mut w = Watch::new(0, cwd, start);
        assert_eq!(w.trust(&screen(cwd, 0), true, None, at(100)), Some(&["Down"][..]));
        // read again before the Down shows: nothing yet, and read again later
        assert_eq!(w.trust(&screen(cwd, 0), true, None, at(400)), Some(none));
        assert_eq!(w.due(), Some(at(100) + DOWN_AGAIN));
        assert_eq!(w.trust(&screen(cwd, 1), true, None, at(700)), Some(&["Enter"][..]));
        assert_eq!(w.trust(&screen(cwd, 1), true, None, at(1000)), Some(none));
        assert_eq!(w.trust(&gone, true, None, at(1300)), None);
        // already on Yes
        let mut w = Watch::new(0, cwd, start);
        assert_eq!(w.trust(&screen(cwd, 1), true, None, at(100)), Some(&["Enter"][..]));
        // a cursor that does not move: two Downs, never Enter
        let mut w = Watch::new(0, cwd, start);
        let sent: Vec<_> = (1..10).map(|s| w.trust(&screen(cwd, 0), true, None, at(s * 1100)).unwrap()).filter(|k| !k.is_empty()).collect();
        assert_eq!(sent, [&["Down"][..], &["Down"]]);
        // another folder, the option off, no cursor, past the minute: nothing
        for (folder, on, cursor, when) in [("/w", true, 1, 100), (cwd, false, 1, 100), (cwd, false, 0, 100), (cwd, true, 2, 100), (cwd, true, 1, 60_000)] {
            let mut w = Watch::new(0, cwd, start);
            assert_eq!(w.trust(&screen(folder, cursor), on, None, at(when)), Some(none), "{folder} {on} {cursor} {when}");
        }
        // no footer: not the dialog
        let cut: Vec<String> = screen(cwd, 1).into_iter().filter(|l| !l.contains("enter to")).collect();
        assert_eq!(Watch::new(0, cwd, start).trust(&cut, true, None, at(100)), None);
    }

    #[test]
    fn the_trust_line_is_answered_for_the_recorded_folder() {
        let root = if cfg!(windows) { "C:" } else { "" };
        let (cwd, home) = (format!("{root}/h/me/p"), format!("{root}/h/me"));
        let home = Some(Path::new(&home));
        let start = Instant::now();
        let ask = |folder: &str, on| {
            let mut w = Watch::new(0, &cwd, start);
            let lines = [format!("Trust {folder}? [y/N] ")];
            let keys = w.trust(&lines, on, home, start);
            // once
            assert_eq!(w.trust(&lines, on, home, start), Some(&[][..]));
            // and never by the yes/no answer
            assert_eq!(w.look(&lines, start), None);
            keys
        };
        for folder in [cwd.as_str(), &format!("{cwd}/"), "~/p", "~/p/"] {
            assert_eq!(ask(folder, true), Some(&["y", "Enter"][..]), "{folder}");
            assert_eq!(ask(folder, false), Some(&[][..]), "{folder}");
        }
        for folder in ["~", "/h/me", "/elsewhere", "p"] {
            assert_eq!(ask(folder, true), Some(&[][..]), "{folder}");
        }
    }

    #[test]
    fn answer_options() {
        assert_eq!(keys(None, None), ["y", "Enter"]);
        assert_eq!(keys(Some("on"), Some("y Enter")), ["y", "Enter"]);
        for off in ["off", "no", "false", "0", "none", "OFF"] {
            assert!(keys(Some(off), Some("y")).is_empty(), "{off}");
        }
        assert!(keys(None, Some("  ")).is_empty());
    }
}
