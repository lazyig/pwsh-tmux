//! Claude Code's folder trust dialog, as it is on a pane's screen (2.1.356):
//!
//! ```text
//!  Trust this folder?
//!
//!  /the/folder
//!
//!  (why it asks: not looked at, it differs between folders)
//!
//!  ❯ No, exit
//!    Yes, I trust this folder
//!
//!  enter to confirm · esc to cancel
//! ```
//!
//! It is taken only when it is the last thing on the screen.

/// The dialog's title, its option that trusts the folder and the start of its footer.
const TITLE: &str = "Trust this folder?";
const YES: &str = "Yes, I trust this folder";
const FOOTER: &str = "enter to confirm";
/// The cursor before the option that is chosen.
const CURSOR: char = '\u{276f}';
/// The most lines with text from the title to the footer (a narrow pane wraps them), and
/// from the option to the footer.
const HEIGHT: usize = 30;
const OPTIONS: usize = 4;

/// Where the dialog's cursor is.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Cursor {
    /// On "Yes, I trust this folder".
    Yes,
    /// On another option.
    Other,
    /// Not seen.
    None,
}

/// A trust question on the screen.
#[derive(Debug, PartialEq)]
pub struct Dialog {
    /// The folder as the dialog shows it.
    pub folder: String,
    pub cursor: Cursor,
}

/// The trust dialog at the bottom of the screen with these lines.
pub fn dialog(lines: &[String]) -> Option<Dialog> {
    let text: Vec<&str> = lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
    // (the footer may wrap once)
    let footer = (text.len().saturating_sub(2)..text.len()).rev().find(|&i| text[i].starts_with(FOOTER))?;
    let option = |l: &str| l.strip_prefix(CURSOR).map_or(l, str::trim_start) == YES;
    let yes = (footer.saturating_sub(OPTIONS)..footer).rev().find(|&i| option(text[i]))?;
    let title = (footer.saturating_sub(HEIGHT)..yes).rev().find(|&i| text[i] == TITLE)?;
    let folder = text[title + 1..yes].first()?.to_string();
    let cursor = if text[yes].starts_with(CURSOR) {
        Cursor::Yes
    } else if text[title + 1..footer].iter().any(|l| l.starts_with(CURSOR)) {
        Cursor::Other
    } else {
        Cursor::None
    };
    Some(Dialog { folder, cursor })
}

/// The lines of the visible screen, wrapped rows joined.
pub fn screen_lines(screen: &vt100::Screen) -> Vec<String> {
    let top = screen.scrollback_len();
    let mut out = Vec::new();
    let mut line = String::new();
    for row in 0..screen.size().0.get() as usize {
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

/// Whether a pane's screen asks to trust a folder.
#[cfg_attr(not(feature = "ext-ai-agents"), allow(dead_code))]
pub fn asks(screen: &vt100::Screen) -> bool {
    dialog(&screen_lines(screen)).is_some()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// The dialog's screen for `folder`, the cursor on option `on` (0: No, 1: Yes), with
    /// `why` as its explanation.
    pub fn shown(folder: &str, on: usize, why: &str) -> Vec<String> {
        let mark = |i| if i == on { "\u{276f}" } else { " " };
        let text = format!(
            "{}\n Trust this folder?\n\n {folder}\n\n{why}\n\n {} No, exit\n {} Yes, I trust this folder\n\n enter to confirm \u{b7} esc to cancel\n\n",
            "\u{2500}".repeat(20),
            mark(0),
            mark(1),
        );
        text.lines().map(str::to_string).collect()
    }

    pub const HOME_WHY: &str = " This is your home folder, so Yes lasts for this session only.\n Files here can run code without asking. Learn more: https://code.claude.com/docs/en/permissions";

    #[test]
    fn the_trust_dialog_is_known() {
        let of = |folder: &str, cursor| Some(Dialog { folder: folder.into(), cursor });
        assert_eq!(dialog(&shown("/config", 0, HOME_WHY)), of("/config", Cursor::Other));
        assert_eq!(dialog(&shown("/config", 1, HOME_WHY)), of("/config", Cursor::Yes));
        assert_eq!(dialog(&shown("/w/a b", 0, " Claude Code will be able to read files here.")), of("/w/a b", Cursor::Other));
        assert_eq!(dialog(&shown("/config", 2, HOME_WHY)), of("/config", Cursor::None));
        let without = |part: &str| shown("/config", 1, HOME_WHY).into_iter().filter(|l| !l.contains(part)).collect::<Vec<_>>();
        for part in ["Trust this folder?", "Yes, I trust", "enter to confirm"] {
            assert_eq!(dialog(&without(part)), None, "{part}");
        }
        // something below it: it was answered, or the text is only shown
        let mut old = shown("/config", 1, HOME_WHY);
        old.extend(["$ ls".to_string(), "a b".to_string()]);
        assert_eq!(dialog(&old), None);
    }
}
