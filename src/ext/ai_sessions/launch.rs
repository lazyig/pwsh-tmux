//! The options an agent was started with, kept so that a restore starts it with them
//! again (`#{ai_session_args}`). Only the options listed here are kept, from each
//! program's `--help` (Claude Code 2.1, Codex 0.169, Antigravity 1.5): those that say how
//! a session runs. Never one that picks or starts a session, a prompt or any other word
//! that is not an option or its value. The words are typed into a shell, so each must be
//! made of characters no shell (sh, zsh, bash, fish, pwsh, cmd) takes for itself.

use super::snapshot::Agent;

/// The most words kept of one command line.
const MAX_WORDS: usize = 32;

/// The longest word kept, in bytes.
const MAX_WORD: usize = 256;

/// The values an option takes.
#[derive(Clone, Copy, PartialEq)]
enum Takes {
    Nothing,
    /// The next word.
    One,
    /// The next word, unless it is an option.
    Maybe,
    /// Every word up to the next option.
    Many,
}

use Takes::{Many, Maybe, Nothing, One};

const CLAUDE: &[(&str, Takes)] = &[
    ("--add-dir", Many),
    ("--agent", One),
    ("--allow-dangerously-skip-permissions", Nothing),
    ("--allowedTools", Many),
    ("--allowed-tools", Many),
    ("--autocompact", One),
    ("--ax-screen-reader", Nothing),
    ("--bare", Nothing),
    ("--brief", Nothing),
    ("--chrome", Nothing),
    ("--no-chrome", Nothing),
    ("--dangerously-skip-permissions", Nothing),
    ("--disable-slash-commands", Nothing),
    ("--disallowedTools", Many),
    ("--disallowed-tools", Many),
    ("--effort", One),
    ("--fallback-model", One),
    ("--ide", Nothing),
    ("--mcp-config", Many),
    ("--model", One),
    ("--permission-mode", One),
    ("--plugin-dir", One),
    ("--remote-control", Maybe),
    ("--remote-control-session-name-prefix", One),
    ("--restricted", Nothing),
    ("--safe-mode", Nothing),
    ("--setting-sources", One),
    ("--settings", One),
    ("--strict-mcp-config", Nothing),
    ("--tools", Many),
    ("--verbose", Nothing),
];

/// Claude Code's options that are not kept and whose value may look like an option.
const CLAUDE_SKIPPED: &[&str] = &["--agents", "--append-system-prompt", "--debug-file", "--json-schema", "-n", "--name", "--session-id", "--sdk-url", "--system-prompt"];

/// `claude remote-control`'s (before or after the subcommand).
const CLAUDE_RC: &[(&str, Takes)] = &[
    ("--capacity", One),
    ("--chrome", Nothing),
    ("--no-chrome", Nothing),
    ("--create-session-in-dir", Nothing),
    ("--no-create-session-in-dir", Nothing),
    ("--name", One),
    ("--permission-mode", One),
    ("--remote-control-session-name-prefix", One),
    ("--settings", One),
    ("--spawn", One),
    ("--verbose", Nothing),
    ("-v", Nothing),
];
const CLAUDE_RC_SKIPPED: &[&str] = &["--debug-file", "--session-id"];

/// Those of [`CLAUDE_RC`] that `claude remote-control` refuses with `--session-id` and
/// `--continue`.
const SPAWN_OPTIONS: &[&str] = &["--spawn", "--capacity", "--create-session-in-dir", "--no-create-session-in-dir"];

const CODEX: &[(&str, Takes)] = &[
    ("--add-dir", One),
    ("--approve-for-me", Nothing),
    ("-a", One),
    ("--ask-for-approval", One),
    ("-c", One),
    ("--config", One),
    ("--dangerously-bypass-approvals-and-sandbox", Nothing),
    ("--dangerously-bypass-hook-trust", Nothing),
    ("--disable", One),
    ("--enable", One),
    ("--full-auto", Nothing),
    ("--local-provider", One),
    ("-m", One),
    ("--model", One),
    ("--no-alt-screen", Nothing),
    ("--no-daemon", Nothing),
    ("--oss", Nothing),
    ("-p", One),
    ("--profile", One),
    ("-s", One),
    ("--sandbox", One),
    ("--search", Nothing),
    ("--strict-config", Nothing),
    ("--yolo", Nothing),
];
const CODEX_SKIPPED: &[&str] = &["-C", "--cd", "-i", "--image", "--remote", "--remote-auth-token-env"];

/// Antigravity's (its flags may have one dash or two: the names are without them).
const AGY: &[(&str, Takes)] = &[
    ("add-dir", One),
    ("agent", One),
    ("dangerously-skip-permissions", Nothing),
    ("disable-slash-commands", Nothing),
    ("effort", One),
    ("mode", One),
    ("model", One),
    ("project", One),
    ("remote-agent", Nothing),
    ("remote-control", Nothing),
    ("sandbox", Nothing),
    ("settings", One),
];
const AGY_SKIPPED: &[&str] =
    &["conversation", "i", "input-format", "json-schema", "log-file", "output-format", "print-timeout", "prompt", "prompt-interactive", "r", "resume"];

/// Whether a word may be typed into a shell as it is. (cmd expands `%name%`, so only one
/// `%` is let through.)
fn safe(word: &str) -> bool {
    (1..=MAX_WORD).contains(&word.len())
        && word.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:/=,@+%-".contains(&b))
        && word.bytes().filter(|&b| b == b'%').count() < 2
}

/// A value: not an option, nor what zsh (`=name`) or pwsh (`@name`) would expand.
fn safe_value(word: &str) -> bool {
    safe(word) && !word.starts_with(['-', '=', '@'])
}

/// Whether dropping this option (with `value`) could leave the agent freer than it was.
fn restricts(agent: Agent, name: &str, value: &str) -> bool {
    match agent {
        Agent::Claude | Agent::ClaudeRc => {
            matches!(name, "--disallowedTools" | "--disallowed-tools" | "--tools" | "--settings" | "--setting-sources" | "--permission-mode" | "--restricted" | "--safe-mode")
        }
        Agent::Codex => match name {
            "-s" | "--sandbox" | "-a" | "--ask-for-approval" | "-p" | "--profile" => true,
            "-c" | "--config" => about_permissions(value),
            _ => false,
        },
        Agent::Agy => matches!(name, "settings" | "mode" | "sandbox"),
    }
}

/// Whether a codex `key=value` override is about what codex may do.
fn about_permissions(setting: &str) -> bool {
    let key = setting.split('=').next().unwrap_or("");
    ["sandbox", "approval", "permission"].iter().any(|k| key.contains(k))
}

/// Whether the option lets the agent do more without asking.
fn widens(agent: Agent, name: &str, value: &str) -> bool {
    match agent {
        Agent::Claude | Agent::ClaudeRc => match name {
            "--dangerously-skip-permissions" | "--allow-dangerously-skip-permissions" | "--allowedTools" | "--allowed-tools" => true,
            "--permission-mode" => !matches!(value, "plan" | "manual" | "default" | "dontAsk"),
            _ => false,
        },
        Agent::Codex => match name {
            "--dangerously-bypass-approvals-and-sandbox" | "--dangerously-bypass-hook-trust" | "--yolo" | "--full-auto" | "--approve-for-me" => true,
            "-a" | "--ask-for-approval" => value == "never",
            "-s" | "--sandbox" => value == "danger-full-access",
            "-c" | "--config" => about_permissions(value),
            _ => false,
        },
        Agent::Agy => name == "dangerously-skip-permissions" || (name == "mode" && value != "plan"),
    }
}

/// A kept option: its words, and whether it [`widens`].
struct Kept {
    words: Vec<String>,
    widens: bool,
}

/// The options kept of `args`, the arguments given to `agent` (without the program's
/// name). Also what checks the words read from a snapshot: of its own result it keeps
/// all. When an option that restricts the agent cannot be kept, none that lets it do
/// more without asking is kept either.
pub fn options(agent: Agent, args: &[String]) -> Vec<String> {
    let (table, skipped) = match agent {
        Agent::Claude => (CLAUDE, CLAUDE_SKIPPED),
        Agent::ClaudeRc => (CLAUDE_RC, CLAUDE_RC_SKIPPED),
        Agent::Codex => (CODEX, CODEX_SKIPPED),
        Agent::Agy => (AGY, AGY_SKIPPED),
    };
    let go = agent == Agent::Agy;
    let mut kept: Vec<Kept> = Vec::new();
    let mut count = 0;
    let mut lost = false;
    let mut i = 0;
    while let Some(word) = args.get(i) {
        i += 1;
        if word == "--" {
            break;
        }
        if !word.starts_with('-') || word == "-" {
            // (Go stops reading flags at the first word that is not one)
            if go {
                break;
            }
            continue;
        }
        // the option's name, and a value in the same word
        let (name, joined) = if go {
            let flag = word.trim_start_matches('-');
            flag.split_once('=').map_or((flag, None), |(n, v)| (n, Some(v)))
        } else if word.starts_with("--") {
            word.split_once('=').map_or((word.as_str(), None), |(n, v)| (n, Some(v)))
        } else {
            match (word.get(..2), word.get(2..)) {
                // (`-mNAME`, `-m=NAME`)
                (Some(n), Some(v)) if !v.is_empty() => (n, Some(v.strip_prefix('=').unwrap_or(v))),
                _ => (word.as_str(), None),
            }
        };
        let Some(&(_, takes)) = table.iter().find(|(n, _)| *n == name) else {
            if joined.is_none() && skipped.contains(&name) {
                i += 1;
            }
            continue;
        };
        let mut values: Vec<&str> = Vec::new();
        if joined.is_none() {
            while let Some(next) = args.get(i) {
                let take = match takes {
                    Nothing => false,
                    One => values.is_empty(),
                    Maybe => values.is_empty() && !next.starts_with('-'),
                    Many => !next.starts_with('-'),
                };
                if !take {
                    break;
                }
                values.push(next);
                i += 1;
            }
        }
        let mut option = Kept { words: vec![word.clone()], widens: false };
        let value;
        if let Some(v) = joined {
            // (a Go flag without a value may be given one: `--sandbox=false`)
            if !(safe(word) && safe_value(v) && (takes != Nothing || go)) {
                lost |= restricts(agent, name, v);
                continue;
            }
            value = v;
        } else {
            let fine: Vec<&str> = values.iter().copied().filter(|v| safe_value(v)).collect();
            let needs = matches!(takes, One | Many);
            if fine.len() < values.len() || (needs && values.is_empty()) {
                lost |= restricts(agent, name, values.first().copied().unwrap_or(""));
            }
            // (of several values the usable ones stay; otherwise option and value go)
            if fine.is_empty() && (needs || !values.is_empty()) {
                continue;
            }
            value = fine.first().copied().unwrap_or("");
            option.words.extend(fine.iter().map(|v| v.to_string()));
        }
        if count + option.words.len() > MAX_WORDS {
            lost |= restricts(agent, name, value);
            continue;
        }
        count += option.words.len();
        option.widens = widens(agent, name, value);
        kept.push(option);
    }
    kept.into_iter().filter(|k| !(lost && k.widens)).flat_map(|k| k.words).collect()
}

/// The text of `#{ai_session_args}` in `command`, the resume or continue command of
/// `agent` with the kept `args`: joined by spaces. A Remote Control command that names its
/// session (`--session-id`, `--continue`) gets none of the options it would refuse.
pub fn expansion(agent: Agent, command: &str, args: &[String]) -> String {
    let named = |w: &str| w == "--continue" || w == "-c" || w == "--session-id" || w.starts_with("--session-id=");
    if agent != Agent::ClaudeRc || !command.split_whitespace().any(named) {
        return args.join(" ");
    }
    let mut out = Vec::new();
    let mut words = args.iter();
    while let Some(w) = words.next() {
        let name = w.split('=').next().unwrap_or("");
        if !SPAWN_OPTIONS.contains(&name) {
            out.push(w.as_str());
        } else if matches!(name, "--spawn" | "--capacity") && !w.contains('=') {
            words.next();
        }
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &[&str]) -> Vec<String> {
        line.iter().map(|w| w.to_string()).collect()
    }

    /// The kept words of `line` (split at spaces), joined; keeping them again changes
    /// nothing.
    fn kept(agent: Agent, line: &str) -> String {
        let out = options(agent, &words(&line.split_whitespace().collect::<Vec<_>>()));
        assert_eq!(options(agent, &out), out, "{line}");
        out.join(" ")
    }

    #[test]
    fn claude_keeps_how_the_session_runs() {
        use Agent::Claude;
        let all = "--permission-mode auto --model=opus --effort high --fallback-model sonnet,haiku --add-dir /a /b --allowedTools Edit Read \
                   --disallowed-tools=WebFetch --mcp-config /m.json --settings /s.json --setting-sources user,project --agent rev --verbose \
                   --dangerously-skip-permissions --strict-mcp-config --remote-control box --plugin-dir /p";
        assert_eq!(kept(Claude, all), all.split_whitespace().collect::<Vec<_>>().join(" "));
        // what picks or starts a session, prompts and the rest are not kept
        for line in [
            "--resume abc-1", "-r abc-1", "--resume=abc-1", "--continue", "-c", "--session-id abc-1", "--fork-session", "-p", "--print", "--sdk-url wss://x", "--from-pr 5", "--worktree wt",
            "--tmux", "--bg", "-n name", "--unknown value", "hello", "--append-system-prompt --verbose", "-- --verbose",
        ] {
            assert_eq!(kept(Claude, line), "", "{line}");
        }
        assert_eq!(kept(Claude, "--resume abc-1 --permission-mode auto fix"), "--permission-mode auto");
        assert_eq!(kept(Claude, "prompt --model opus --verbose"), "--model opus --verbose");
        assert_eq!(kept(Claude, "--remote-control --verbose"), "--remote-control --verbose");
    }

    #[test]
    fn unsafe_values_are_dropped_with_their_option() {
        use Agent::Claude;
        let long = "x".repeat(257);
        for bad in ["a b", "a;b", "$(x)", "`x`", "a&b", "a|b", "a>b", "a<b", "(x)", "a*", "a?", "[a]", "{a}", "~", "#x", "a!", "a\\b", "a\nb", "'x'", "\"x\"", "é", "", "=x", "@x", "-x", "%A%", &long] {
            assert_eq!(options(Claude, &words(&["--model", bad, "--verbose"])), words(if bad == "-x" { &["--verbose"] } else { &["--verbose"] }), "{bad:?}");
            assert_eq!(options(Claude, &words(&[&format!("--model={bad}"), "--verbose"])), words(&["--verbose"]), "{bad:?}");
        }
        assert_eq!(options(Claude, &words(&["--model", &"x".repeat(256)])).len(), 2);
        assert_eq!(options(Claude, &words(&["--allowedTools", "Bash(git *)", "Edit"])), words(&["--allowedTools", "Edit"]));
        let many: Vec<String> = (0..40).map(|_| "--verbose".to_string()).collect();
        assert_eq!(options(Claude, &many).len(), MAX_WORDS);
    }

    #[test]
    fn a_lost_restriction_takes_the_freedoms_with_it() {
        let free = ["--dangerously-skip-permissions", "--permission-mode", "auto", "--model", "m"];
        for lost in [&["--disallowedTools", "Bash(rm *)"][..], &["--settings", "/a b.json"], &["--tools"], &["--settings={\"a\":1}"]] {
            let line: Vec<&str> = free.iter().chain(lost).copied().collect();
            assert_eq!(options(Agent::Claude, &words(&line)), words(&["--model", "m"]), "{lost:?}");
        }
        assert_eq!(options(Agent::Claude, &words(&["--permission-mode", "plan", "--settings", "/a b"])), words(&["--permission-mode", "plan"]));
        assert_eq!(options(Agent::Codex, &words(&["--full-auto", "-c", "sandbox_mode=\"read-only\"", "-m", "g"])), words(&["-m", "g"]));
        // (a model set with quotes restricts nothing)
        assert_eq!(options(Agent::Codex, &words(&["--full-auto", "-c", "model=\"o3\""])), words(&["--full-auto"]));
        assert_eq!(options(Agent::Agy, &words(&["--dangerously-skip-permissions", "--settings", "{\"a\": 1}"])), words(&[]));
    }

    #[test]
    fn rc_keeps_server_options_but_spawn_ones_only_for_a_new_session() {
        use Agent::ClaudeRc;
        let line = "rc --session-id session_1 --permission-mode auto --name box --spawn worktree --capacity=4 --no-create-session-in-dir --verbose --continue -c";
        let out = "--permission-mode auto --name box --spawn worktree --capacity=4 --no-create-session-in-dir --verbose";
        assert_eq!(kept(ClaudeRc, line), out);
        let args = words(&out.split(' ').collect::<Vec<_>>());
        for named in ["claude remote-control --session-id x", "claude rc --continue"] {
            assert_eq!(expansion(ClaudeRc, named, &args), "--permission-mode auto --name box --verbose", "{named}");
        }
        assert_eq!(expansion(ClaudeRc, "claude remote-control", &args), out);
        assert_eq!(kept(ClaudeRc, "--permission-mode plan remote-control --model m"), "--permission-mode plan");
    }

    #[test]
    fn codex_keeps_how_the_session_runs() {
        use Agent::Codex;
        let all = "-m gpt-5 -s workspace-write -a on-request -c model_reasoning_effort=high -p work --search --add-dir /a --enable x --disable=y \
                   --full-auto --dangerously-bypass-approvals-and-sandbox --no-alt-screen --oss --local-provider ollama -mo3 -ck=v --sandbox=read-only";
        assert_eq!(kept(Codex, all), all.split_whitespace().collect::<Vec<_>>().join(" "));
        assert_eq!(kept(Codex, "resume abc-1 -s read-only --last --all -C /x --cd /y -i a.png --remote ws://h --worktree prompt -m g"), "-s read-only -m g");
        assert_eq!(kept(Codex, "fork abc-1"), "");
        assert_eq!(kept(Codex, "--cd -m"), "");
    }

    #[test]
    fn agy_keeps_how_the_session_runs() {
        use Agent::Agy;
        let all = "--model m -effort high --mode=plan --add-dir /a --agent x --sandbox --dangerously-skip-permissions --project p --remote-control";
        assert_eq!(kept(Agy, all), all);
        assert_eq!(kept(Agy, "--conversation abc -r abc --resume=abc -c --continue -i hi --log-file /l --new-project --model m"), "--model m");
        assert_eq!(kept(Agy, "--verbose word --model m"), "");
    }
}
