//! What an agent's screen says it does, from the bottom of the live screen: that it waits
//! for its user (a permission prompt, a question with choices, a plan to approve, an MCP
//! server's request or a trust question), or that it works (the line or footer it shows
//! while a turn runs; for Claude Code only without a session record, which says it
//! better). No hook is needed. A UI is taken only with two of its parts
//! together (the question or the footer's key hints, and the option that is chosen), so
//! that output which only mentions one is not.
//!
//! The texts are those of Claude Code 2.1.357, codex 0.169.0 and agy 1.5.20 (read from
//! their programs; herdr's detection manifests, Apache-2.0, were a reference for which
//! parts are dependable). Another version may word them differently: then its prompt is
//! not seen until the rules here follow.

use crate::ext::ai_sessions::trust;

/// How many lines with text from the bottom of the screen are looked at.
const TAIL: usize = 40;
/// The most lines with text below a dialog's last option (its footer, wrapped).
const BELOW: usize = 4;

/// A line of the screen without the borders of a box around it.
struct Line<'a> {
    text: &'a str,
    /// It starts with the cursor of the chosen option (also an input box's prompt).
    cursor: bool,
    /// `text` without the cursor and the option's number.
    label: &'a str,
    numbered: bool,
}

fn line(row: &str) -> Line<'_> {
    let text = row.trim_matches(|c: char| c.is_whitespace() || ('\u{2502}'..='\u{2503}').contains(&c));
    let after = text.strip_prefix(['\u{276f}', '\u{203a}', '>']).filter(|r| r.is_empty() || r.starts_with(' '));
    let mut label = after.unwrap_or(text).trim_start();
    let number = label.trim_start_matches(|c: char| c.is_ascii_digit());
    let numbered = number.len() < label.len() && number.starts_with(". ");
    if numbered {
        label = number[2..].trim_start();
    }
    Line { text, cursor: after.is_some(), label, numbered }
}

/// Whether `below` can follow a dialog's last option: only its footer.
fn ends(below: &[Line]) -> bool {
    below.len() <= BELOW && !below.iter().any(|l| l.cursor)
}

/// The bottom of a screen.
struct Tail<'a> {
    lines: Vec<Line<'a>>,
    /// The last two lines (a footer may wrap once), in lower case; empty when the last
    /// has the cursor, as an input box's has and no footer.
    footer: String,
}

impl Tail<'_> {
    fn of(rows: &[String]) -> Tail<'_> {
        let mut lines: Vec<Line> = rows.iter().rev().map(|r| line(r)).filter(|l| !l.text.is_empty()).take(TAIL).collect();
        lines.reverse();
        let mut footer = String::new();
        if lines.last().is_some_and(|l| !l.cursor) {
            footer = lines[lines.len().saturating_sub(2)..].iter().map(|l| l.text).collect::<Vec<_>>().join(" ").to_lowercase();
        }
        Tail { lines, footer }
    }

    fn says(&self, hint: &str) -> bool {
        self.footer.contains(hint)
    }

    /// The last line `is` accepts.
    fn find(&self, is: impl Fn(&str) -> bool) -> Option<usize> {
        self.lines.iter().rposition(|l| is(l.text))
    }

    /// Whether the options from line `from` on are a dialog's that is open: the chosen
    /// one is among those `is` accepts, and nothing but a footer follows the last of
    /// them (an agent's input box, with its cursor, follows one that is only shown).
    fn open(&self, from: usize, is: impl Fn(&Line) -> bool) -> bool {
        let options = &self.lines[from..];
        let Some(last) = options.iter().rposition(&is) else { return false };
        options.iter().any(|l| l.cursor && is(l)) && ends(&options[last + 1..])
    }

    /// [`Tail::open`] after the last line that asks `question`.
    fn asked(&self, question: impl Fn(&str) -> bool, is: impl Fn(&Line) -> bool) -> bool {
        self.find(question).is_some_and(|q| self.open(q + 1, is))
    }
}

fn begins(l: &Line, words: &[&str]) -> bool {
    words.iter().any(|w| l.label.starts_with(w))
}

fn yes_or_no(l: &Line) -> bool {
    begins(l, &["Yes", "No"])
}

fn claude(t: &Tail) -> bool {
    // a permission prompt (Bash, edit, create, fetch, MCP tool, network, ...) and the
    // plan to approve
    let ask = |s: &str| s.starts_with("Do you want to ") || s.starts_with("Would you like to proceed") || s.starts_with("Run a dynamic workflow?");
    if t.asked(ask, yes_or_no) {
        return true;
    }
    // AskUserQuestion, and a permission prompt worded some other way
    let choices = t.says("esc to cancel") && (t.says("enter to select") || t.says("tab to amend") || t.says("ctrl+e to explain"));
    if choices && t.open(0, |l| l.numbered) {
        return true;
    }
    // AskUserQuestion's last page, after several questions
    let has = |label: &str| t.lines.iter().any(|l| l.numbered && l.label == label);
    if has("Submit answers") && has("Cancel") && t.open(0, |l| l.numbered && begins(l, &["Submit answers", "Cancel"])) {
        return true;
    }
    // an MCP server asks for input (its form or a URL); the cursor may be on a field
    let server = |s: &str| s.starts_with("MCP server ") && (s.contains("requests your input") || s.contains("wants to open a URL"));
    t.find(server).is_some_and(|q| {
        let after = &t.lines[q + 1..];
        let button = after.iter().rposition(|l| begins(l, &["Accept", "Decline"]));
        button.is_some_and(|b| ends(&after[b + 1..])) && t.says("esc to cancel")
    })
}

fn codex(t: &Tail) -> bool {
    // a command, an edit, permissions, network access or a tool to approve
    let ask = |s: &str| {
        s.starts_with("Would you like to ") || s.starts_with("Do you want to approve ") || s.starts_with("Approve app tool call?") || s.ends_with(" needs your approval.")
    };
    if t.asked(ask, |l| l.numbered) {
        return true;
    }
    if t.says("to confirm") && t.says("to cancel") && t.open(0, |l| l.numbered && begins(l, &["Yes", "No", "Allow", "Cancel"])) {
        return true;
    }
    // its question to the user (the answer's field has the cursor when it has no options)
    if (t.says("to submit answer") || t.says("to submit all")) && t.lines.iter().any(|l| l.cursor) {
        return true;
    }
    t.asked(|s| s.starts_with("Trust this folder?"), |l| begins(l, &["Trust and continue", "Open restricted", "Back", "Quit", "No"]))
}

fn agy(t: &Tail) -> bool {
    // permission prompts and questions: the footer's keys, with the chosen option
    if t.says("navigate") && (t.says("tab amend") || t.says("esc skip")) && t.open(0, |l| l.numbered || yes_or_no(l)) {
        return true;
    }
    if t.find(|s| s.starts_with("Requesting permission for:")).is_some() && t.asked(|s| s.starts_with("Do you want to proceed?"), yes_or_no) {
        return true;
    }
    t.asked(|s| s.starts_with("Do you trust the contents of this project?"), yes_or_no)
}

/// Whether the screen with these lines (wrapped rows joined) of a pane running `agent`
/// (`#{pane_ai_agent}`) waits for the user.
pub fn waiting(agent: &str, rows: &[String]) -> bool {
    match agent {
        "claude" | "claude-rc" => trust::dialog(rows).is_some() || trust::prompt(rows).is_some() || claude(&Tail::of(rows)),
        "codex" => codex(&Tail::of(rows)),
        "agy" => agy(&Tail::of(rows)),
        _ => false,
    }
}

/// How many lines with text from the bottom a working line is looked for in (below it
/// are queued messages, the input box and its footer).
const LIVE: usize = 12;

/// Claude Code: `esc to interrupt` in the footer (`\u{23f5}\u{23f5} accept edits on · esc to
/// interrupt`), or in its spinner's line (`\u{273b} Thinking… (esc to interrupt)`).
fn claude_works(lines: &[&str]) -> bool {
    let rule = |l: &str| l.starts_with('\u{2500}');
    let footer = (lines.len().saturating_sub(3)..lines.len()).any(|i| {
        let l = lines[i];
        l.contains("esc to interrupt")
            && (l.starts_with(['\u{23f5}', '\u{23f8}']) || (l.trim_start_matches(['\u{2500}', ' ']).starts_with("esc to interrupt") && (rule(l) || i > 0 && rule(lines[i - 1]))))
    });
    footer
        || lines.iter().any(|l| {
            l.starts_with(['\u{b7}', '\u{2722}', '\u{2733}', '\u{2736}', '\u{273b}', '\u{273d}']) && l.contains('\u{2026}') && l.contains("esc to interrupt)")
        })
}

/// Codex's status line, at the left edge: `\u{2022} Working (5s • esc to interrupt)` (its
/// header changes with what it does, and more may follow).
fn codex_works(rows: &[String]) -> bool {
    rows.iter().rev().filter(|r| !r.trim().is_empty()).take(LIVE).any(|r| {
        let Some(line) = r.strip_prefix(['\u{2022}', '\u{25e6}']).filter(|r| r.starts_with(' ')) else { return false };
        line.split_once(" to interrupt)").and_then(|(head, _)| head.rsplit_once(" (")).is_some_and(|(_, time)| time.starts_with(|c: char| c.is_ascii_digit()) && time.contains("s \u{2022} "))
    })
}

/// Antigravity: `Generating… (12s · esc to cancel)`, or the `esc to cancel` footer under
/// its input box's border or with its spinner above (its dialogs' footers have neither,
/// and idle it says `? for shortcuts`).
fn agy_works(lines: &[&str]) -> bool {
    let last = &lines[lines.len().saturating_sub(2)..];
    if last.iter().any(|l| l.contains("? for shortcuts")) {
        return false;
    }
    if lines.iter().any(|l| l.ends_with("esc to cancel)") && l.contains("\u{2026} (")) {
        return true;
    }
    let rule = |l: &str| l.starts_with("\u{2500}\u{2500}\u{2500}");
    let spinner = lines.iter().any(|l| l.strip_prefix(|c| ('\u{2801}'..='\u{28ff}').contains(&c)).is_some_and(|r| r.starts_with(' ')));
    (lines.len().saturating_sub(2)..lines.len()).any(|i| {
        let l = lines[i];
        l.trim_start_matches(['\u{2500}', ' ']).starts_with("esc to cancel") && (spinner || rule(l) || i > 0 && rule(lines[i - 1]))
    })
}

/// Whether the screen with these lines (wrapped rows joined) of a pane running `agent`
/// shows that the agent works.
pub fn working(agent: &str, rows: &[String]) -> bool {
    let tail = Tail::of(rows);
    let lines: Vec<&str> = tail.lines[tail.lines.len().saturating_sub(LIVE)..].iter().map(|l| l.text).collect();
    match agent {
        "claude" | "claude-rc" => claude_works(&lines),
        "codex" => codex_works(rows),
        "agy" => agy_works(&lines),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(screen: &str) -> Vec<String> {
        screen.lines().map(str::to_string).collect()
    }

    fn waits(agent: &str, screen: &str) -> bool {
        waiting(agent, &rows(screen))
    }

    /// Claude Code's input box, which is below its output whenever no dialog is open.
    const INPUT: &str = "
──────────────────────────────────────────
❯ 
──────────────────────────────────────────
  ? for shortcuts
";

    const BASH: &str = "
⏺ I'll remove the old build output.

──────────────────────────────────────────
 Bash command

   find /srv/very/long/path/to/a/project/target -name '*.o' -newer Cargo.toml -print0 |
     xargs -0 rm -f && cargo clean --manifest-path /srv/very/long/path/to/a/project/Cargo.toml &&
     echo done
   Remove the old object files

 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, and don't ask again for find commands in /srv/very/long/path/to/a/project and
      the directories below it
   3. No, and tell Claude what to do differently (esc)

 Esc to cancel · Tab to amend · ctrl+e to explain
";

    const EDIT: &str = "
──────────────────────────────────────────
 Edit file
 src/main.rs
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
  1  fn main() {
  2 -    println!(\"a\");
  2 +    println!(\"b\");
  3  }
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
 Do you want to make this edit to main.rs?
 ❯ 1. Yes
   2. Yes, allow all edits during this session (shift+tab)
   3. No

 Esc to cancel · Tab to amend
";

    const CREATE_BOXED: &str = "
╭────────────────────────────────────────╮
│ Create file                            │
│ Do you want to create notes.txt?       │
│   1. Yes                               │
│ ❯ 2. No, and tell Claude what to do    │
╰────────────────────────────────────────╯
";

    const FETCH: &str = "
 Fetch

   https://example.com/page
   Claude wants to fetch content from example.com

 Do you want to allow Claude to fetch this content?
 ❯ 1. Yes
   2. Yes, and don't ask again for example.com
   3. No, and tell Claude what to do differently (esc)
";

    const QUESTION: &str = "
──────────────────────────────────────────
 ☐ Storage

 Which storage should the service use?

   1. SQLite
      One file, no server to run.
   2. PostgreSQL
      For several writers at once.
 ❯ 3. Files
      Plain JSON files in a directory, which is the least to set up but has no way to
      look anything up without reading every one of them.
   4. Type something.
──────────────────────────────────────────
   5. Chat about this

 Enter to select · ↑/↓ to navigate · Esc to cancel
";

    const SUBMIT: &str = "
 ←  ☒ Storage  ☒ Tests  ✔ Submit  →

 Review your answers

 ● Which storage should the service use?
   → SQLite

 Ready to submit your answers?

 ❯ 1. Submit answers
   2. Cancel
";

    const PLAN: &str = "
 Ready to code?

 Here is Claude's plan:
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
 1. Add the recogniser
 2. Test it
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌

 Claude has written up a plan and is ready to execute. Would you like to proceed?

 Would you like to proceed?

 ❯ 1. Yes, and auto-accept edits
   2. Yes, manually approve edits
   3. No, keep planning

 ctrl+g to edit in VS Code · ~/.claude/plans/a-plan.md
";

    const ELICITATION: &str = "
──────────────────────────────────────────
 MCP server “deploy” requests your input

 Which environment?

 ❯ * environment: (not set)

    Accept    Decline

 Esc to cancel · ↑/↓ to navigate
";

    const CODEX_COMMAND: &str = "
  Would you like to run the following command?

  $ cargo publish --manifest-path /srv/very/long/path/to/a/project/Cargo.toml

› 1. Yes, proceed (y)
  2. Yes, and don't ask again for commands that start with `cargo publish` (p)
  3. No, and tell Codex what to do differently (esc)

  Press enter to confirm or esc to cancel
";

    const CODEX_EDITS: &str = "
  Would you like to make the following edits?

  src/main.rs (+1 -1)

  1. Yes, proceed (y)
› 2. Yes, and don't ask again for these files (a)
  3. No, and tell Codex what to do differently (esc)
";

    const CODEX_QUESTION: &str = "
  Question 1/1 (1 unanswered)
  Which name should the flag have?

  › Type your answer

  enter to submit answer | esc to interrupt
";

    const CODEX_TRUST: &str = "
  Trust this folder? Codex can read, edit, and run files here, subject to your permission settings.

  /srv/project

› 1. Trust and continue
  2. Quit

  enter continue · esc back
";

    const AGY: &str = "
 Requesting permission for: rm -rf build

 Do you want to proceed?
 > 1. Yes
   2. Yes, and don't ask again
   3. No

 ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command
 esc to cancel
";

    const AGY_QUESTION: &str = "
 Which storage?
 > 1. SQLite
   2. Files
 ↑/↓ Navigate · enter Select · esc Skip
 esc to cancel
";

    const AGY_TRUST: &str = "
 Do you trust the contents of this project?

 > Yes, I trust this folder
   No, exit

 ↑/↓ Navigate · enter Confirm
";

    const ALL: [(&str, &str); 15] = [
        ("claude", BASH),
        ("claude", EDIT),
        ("claude", CREATE_BOXED),
        ("claude-rc", FETCH),
        ("claude", QUESTION),
        ("claude", SUBMIT),
        ("claude", PLAN),
        ("claude", ELICITATION),
        ("codex", CODEX_COMMAND),
        ("codex", CODEX_EDITS),
        ("codex", CODEX_QUESTION),
        ("codex", CODEX_TRUST),
        ("agy", AGY),
        ("agy", AGY_QUESTION),
        ("agy", AGY_TRUST),
    ];

    #[test]
    fn waiting_screens_are_known() {
        for (agent, screen) in ALL {
            assert!(waits(agent, screen), "{agent}: {screen}");
            // with blank rows below it, as on a screen not yet full
            assert!(waits(agent, &format!("{screen}\n\n\n")), "{agent}: {screen}");
        }
        assert!(waiting("claude", &crate::ext::ai_sessions::trust::tests::shown("/w", 0, " why")));
        assert!(waits("claude-rc", "$ claude rc\nTrust /w/p? [y/N] \n"));
    }

    const WORKS: [(&str, &str); 7] = [
        ("claude", "⏺ Running the tests.\n\n✻ Thinking… (esc to interrupt)\n\n──────────\n❯ \n──────────\n  ? for shortcuts\n"),
        ("claude", "──────────\n❯ \n──────────\n  ⏵⏵ accept edits on (shift+tab to cycle) · esc to interrupt\n"),
        ("claude", "──────────\n❯ \n──────────\n  esc to interrupt\n"),
        ("codex", "• Ran cargo build\n\n• Working (5s • esc to interrupt)\n\n› Explain this codebase\n\n  gpt-5 default · ~/w\n"),
        ("codex", "◦ Fixing the parser (1m 02s • esc to interrupt) · 1 background terminal running\n\n› \n"),
        ("agy", "  Reading the files.\n\n⣯ Generating...\n──────────\n > \n──────────\n esc to cancel                  Gemini 3 Pro\n"),
        ("agy", "  Reading the files.\n\nThinking… (12s · esc to cancel)\n──────────\n > \n──────────\n"),
    ];

    #[test]
    fn working_screens_are_known() {
        for (agent, screen) in WORKS {
            assert!(working(agent, &rows(screen)), "{agent}: {screen}");
            assert!(working(agent, &rows(&format!("{screen}\n\n\n"))), "{agent}: {screen}");
            // the turn ended: its reply and the input box followed
            let after = format!("{screen}{}{INPUT}", "  done\n".repeat(12));
            assert!(!working(agent, &rows(&after)), "{agent}: {after}");
        }
        for (agent, screen) in [
            // one part alone, or quoted in a reply
            ("claude", "  Press esc to interrupt a turn.\n──────────\n❯ \n──────────\n  ? for shortcuts\n"),
            ("claude", "esc to interrupt\n❯ \n"),
            ("codex", "  • Working (5s • esc to interrupt)\n› \n"),
            ("codex", "• Press esc to interrupt)\n› \n"),
            ("codex", "• Ran sleep (5s)\n› \n  ? for shortcuts\n"),
            ("agy", "Thinking… (12s · esc to cancel)\n──────────\n > \n──────────\n ? for shortcuts\n"),
            ("agy", "⣯ Generating...\n > \n"),
            ("", "• Working (5s • esc to interrupt)\n"),
        ] {
            assert!(!working(agent, &rows(screen)), "{agent}: {screen}");
        }
        // a dialog's footer is not a working one
        for (agent, screen) in ALL.iter().filter(|a| a.0 == "agy") {
            assert!(!working(agent, &rows(screen)), "{agent}: {screen}");
        }
    }

    /// A UI that is only shown: in a reply or a transcript, the agent's input box (or its
    /// working line and the box) is below it.
    #[test]
    fn a_dialog_quoted_above_the_input_box_does_not_wait() {
        for (agent, screen) in ALL {
            for below in [INPUT, "\n✻ Thinking… (esc to interrupt)\n❯ \n", "\n› Explain this codebase\n  ? for shortcuts\n", "\n> \n"] {
                assert!(!waits(agent, &format!("{screen}{below}")), "{agent}: {screen}{below}");
            }
            // answered: its output followed
            let output: String = (0..6).map(|i| format!("  line {i}\n")).collect();
            assert!(!waits(agent, &format!("{screen}{output}")), "{agent}: {screen}");
        }
    }

    #[test]
    fn one_part_of_a_dialog_is_not_enough() {
        for screen in [
            "Do you want to proceed?",
            "Do you want to proceed?\n1. Yes\n2. No",
            " ❯ 1. Yes\n   2. No",
            "Would you like to proceed?\n❯ run the tests",
            "Esc to cancel · Tab to amend",
            "Enter to select · ↑/↓ to navigate · Esc to cancel",
            "❯ 1. SQLite\n  2. Files",
            "❯ 1. Submit answers",
            "MCP server “deploy” requests your input",
            "Press enter to confirm or esc to cancel",
            "Would you like to run the following command?\n$ ls",
            "Requesting permission for: ls",
            "↑/↓ Navigate · tab Amend",
            // a picker the user opened
            "Select model\n❯ 1. Default\n  2. Opus\nEnter to confirm · Esc to exit",
            "",
        ] {
            for agent in ["claude", "codex", "agy"] {
                assert!(!waits(agent, screen), "{agent}: {screen}");
            }
        }
        // one agent's UI in another's pane, or in no agent's
        assert!(!waits("claude", CODEX_QUESTION) && !waits("codex", BASH) && !waits("", BASH));
    }
}
