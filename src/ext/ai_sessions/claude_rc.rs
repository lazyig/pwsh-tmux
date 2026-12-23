//! Claude Code Remote Control (`claude rc`, the same as `claude remote-control`): which
//! processes are its server, and the session it serves. Runs on the helper thread
//! ([`super::detect`]).
//!
//! The server has no session record of its own (the sessions it starts below itself do);
//! it writes `<config dir>/projects/<its directory's name>/bridge-pointer.json` with its
//! `pid`, `procStart`, `sessionId` (`session_...`), `dir` and `source` (`standalone`).

use super::detect::{same_process, split_options, CLAUDE_SLACK};
use super::json::{self, Json};
use super::procs;
use super::snapshot::{read_capped, valid_id};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The most project directories looked into for bridge pointers.
const MAX_PROJECTS: usize = 4096;

/// The largest bridge-pointer.json read.
const MAX_POINTER: u64 = 1 << 20;

/// `claude` options that take a value in the next word (before the subcommand, that
/// word is not the subcommand).
pub(super) const VALUE_OPTIONS: &[&str] = &[
    "--add-dir", "--agent", "--agents", "--allowedTools", "--allowed-tools", "--append-system-prompt", "--disallowedTools", "--disallowed-tools", "--effort", "--fallback-model",
    "--input-format", "--mcp-config", "--model", "--name", "-n", "--output-format", "--permission-mode", "--remote-control", "--resume", "-r", "--sdk-url", "--session-id",
    "--setting-sources", "--settings", "--spawn", "--capacity", "--system-prompt",
];

/// The bridge pointers read, by path: when changed, how long, and what they hold.
#[derive(Default)]
pub struct Pointers(HashMap<PathBuf, (SystemTime, u64, Option<Json>)>);

impl Pointers {
    /// Every bridge-pointer.json under the config directory `claude`; only the files
    /// changed since the last look are read.
    fn read(&mut self, claude: &Path) -> Vec<(&Json, SystemTime)> {
        let mut seen = HashSet::new();
        for dir in std::fs::read_dir(claude.join("projects")).into_iter().flatten().flatten().take(MAX_PROJECTS) {
            let path = dir.path().join("bridge-pointer.json");
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            let Some(modified) = meta.modified().ok().filter(|_| meta.is_file()) else { continue };
            if self.0.get(&path).is_none_or(|(t, len, _)| (*t, *len) != (modified, meta.len())) {
                let v = read_capped(&path, MAX_POINTER).ok().flatten().and_then(|t| json::parse(&t));
                self.0.insert(path.clone(), (modified, meta.len(), v));
            }
            seen.insert(path);
        }
        self.0.retain(|p, _| seen.contains(p));
        self.0.values().filter_map(|(t, _, v)| Some((v.as_ref()?, *t))).collect()
    }
}

/// Whether a word of a command line is Claude Code itself: `claude` (or `claude.exe`),
/// or one of the native installer's `.../claude/versions/<version>`.
fn is_claude(word: &str) -> bool {
    let word = word.replace('\\', "/");
    procs::named(word.rsplit('/').next().unwrap_or(""), "claude") || word.contains("/claude/versions/")
}

/// Whether the process named `name` with the command line `args` is a Remote Control
/// server: Claude Code whose first word that is not an option is `rc` or
/// `remote-control` (not after `-p` or `--`, where it is a prompt).
fn is_server(name: &str, args: &[String]) -> bool {
    let Some(rest) = claude_args(name, args) else { return false };
    let (options, first) = split_options(rest, |o| VALUE_OPTIONS.contains(&o));
    matches!(first, Some("rc" | "remote-control"))
        && !options.iter().any(|o| matches!(*o, "-p" | "--print"))
        && !rest.iter().take_while(|a| Some(a.as_str()) != first).any(|a| a == "--")
}

/// The arguments given to Claude Code by the process named `name` with the command line
/// `args`: those after the word that is `claude` (see [`is_claude`]; as a script its
/// interpreter comes first), or all but the first of a process named `claude`. None when
/// the process is not Claude Code.
pub(super) fn claude_args<'a>(name: &str, args: &'a [String]) -> Option<&'a [String]> {
    let claude = |i: usize| args.get(i).is_some_and(|a| is_claude(a));
    let named = procs::named(name, "claude");
    // (claude as a script: its interpreter comes first)
    if claude(0) {
        Some(&args[1..])
    } else if named && claude(1) {
        Some(&args[2..])
    } else if named && !args.is_empty() {
        Some(&args[1..])
    } else {
        None
    }
}

/// The pointer of the server process `pid` (started at `start`): the latest written of
/// those with its pid, and on Linux its `procStart`. One written before the process
/// started is a dead process's whose pid was reused.
fn pointer_of<'a>(pointers: &[(&'a Json, SystemTime)], pid: u32, start: Option<u64>) -> Option<&'a Json> {
    let secs = |t: SystemTime| t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    pointers
        .iter()
        .filter(|(v, _)| v.get("pid").and_then(Json::as_u64) == Some(pid as u64) && same_process(v, pid))
        .filter(|(_, t)| start.is_none_or(|s| secs(*t) + CLAUDE_SLACK >= s))
        .max_by_key(|(_, t)| *t)
        .map(|(v, _)| *v)
}

/// A pointer's session id (None if it cannot be used) and directory.
fn session(v: &Json) -> (Option<String>, Option<String>) {
    let id = v.get("sessionId").and_then(Json::as_str).filter(|id| valid_id(id)).map(str::to_string);
    let dir = v.get("dir").and_then(Json::as_str).filter(|d| !d.is_empty() && !d.chars().any(char::is_control)).map(str::to_string);
    (id, dir)
}

/// The Remote Control servers among the processes `under` the panes: (pid, session id,
/// directory). Where a process's command line cannot be read (Windows), a `claude`
/// that a standalone pointer names is one.
pub fn servers(cache: &mut Pointers, claude: Option<&Path>, table: &procs::Table, under: &HashMap<u32, (usize, usize)>) -> Vec<(u32, Option<String>, Option<String>)> {
    // (pid, its command line says it is a server; None: not known)
    let candidates: Vec<(u32, Option<bool>)> = under
        .keys()
        .filter_map(|&pid| {
            let name = &table.get(&pid)?.name;
            match procs::args(pid) {
                Some(args) => is_server(name, &args).then_some((pid, Some(true))),
                None => procs::named(name, "claude").then_some((pid, None)),
            }
        })
        .collect();
    if candidates.is_empty() {
        return Vec::new();
    }
    let pointers = claude.map(|c| cache.read(c)).unwrap_or_default();
    let mut out = Vec::new();
    for (pid, known) in candidates {
        let pointer = pointer_of(&pointers, pid, procs::start_time(pid));
        if known.is_none() && pointer.and_then(|v| v.get("source")).and_then(Json::as_str) != Some("standalone") {
            continue;
        }
        let (id, dir) = pointer.map(session).unwrap_or_default();
        out.push((pid, id, dir));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn servers_by_command_line() {
        for yes in [
            "claude rc",
            "claude remote-control",
            "claude remote-control --continue",
            "claude rc --session-id session_1",
            "claude rc --name x --spawn worktree --permission-mode plan",
            "claude --permission-mode plan --model m rc",
            "claude --verbose remote-control",
            "/home/u/.local/bin/claude rc",
            "/home/u/.local/share/claude/versions/2.1.354 rc",
            r"C:\Users\u\.local\bin\claude.exe remote-control",
        ] {
            assert!(is_server("claude", &words(yes)), "{yes}");
        }
        // by the name or the command line alone, and as a script of an interpreter
        assert!(is_server("2.1.354", &words("claude rc")));
        assert!(is_server("claude", &words("/bin/sh /x/bin/claude rc")));
        for no in [
            "claude",
            "claude --resume rc",
            "claude --resume 0f9e",
            "claude -r rc",
            "claude --name rc",
            "claude --remote-control rc",
            "claude -p rc",
            "claude --print remote-control",
            "claude -- rc",
            "claude mcp rc",
            "claude fix the rc file",
            "/home/u/.local/share/claude/versions/2.1.354 --print --sdk-url wss://x --session-id cse_1 --input-format stream-json",
        ] {
            assert!(!is_server("claude", &words(no)), "{no}");
        }
        assert!(!is_server("vim", &words("vim rc")));
        assert!(!is_server("sh", &words("sh rc")));
        assert!(!is_server("claude", &[]));
    }

    #[test]
    fn pointers_by_pid_and_start() {
        let me = std::process::id();
        let start = procs::start_time(me);
        let root = std::env::temp_dir().join(format!("pwsh-tmux-ai-rc-{me}"));
        let _ = std::fs::remove_dir_all(&root);
        let write = |project: &str, text: &str| {
            let dir = root.join("projects").join(project);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("bridge-pointer.json"), text).unwrap();
        };
        let pointer = |pid: u32, id: &str, extra: &str| format!(r#"{{"sessionId":"{id}","environmentId":"env_1","source":"standalone","pid":{pid},"dir":"/w"{extra}}}"#);
        let mut cache = Pointers::default();
        let find = |cache: &mut Pointers, start: Option<u64>| {
            let all = cache.read(&root);
            pointer_of(&all, me, start).map(session)
        };
        assert_eq!(find(&mut cache, start), None);
        write("other", &pointer(me + 1, "session_other", ""));
        assert_eq!(find(&mut cache, start), None);
        write("a", &pointer(me, "session_a", ""));
        assert_eq!(find(&mut cache, start), Some((Some("session_a".into()), Some("/w".into()))));
        // an id that cannot be typed into a shell is not used
        write("a", &pointer(me, "x; touch pwned", ""));
        assert_eq!(find(&mut cache, start).map(|s| s.0), Some(None));
        // written before the process started: a dead process's
        write("a", &pointer(me, "session_a", ""));
        assert_eq!(find(&mut cache, Some(start.unwrap() + 3600)), None);
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let ticks = procs::start_ticks(me).unwrap();
            write("a", &pointer(me, "session_ticks", &format!(r#","procStart":"{ticks}""#)));
            assert_eq!(find(&mut cache, start).and_then(|s| s.0).as_deref(), Some("session_ticks"));
            write("a", &pointer(me, "session_wrong_start", &format!(r#","procStart":"{}""#, ticks + 1)));
            assert_eq!(find(&mut cache, start), None);
        }
        // too large to be one
        write("a", &pointer(me, "session_big", &format!(r#","pad":"{}""#, "x".repeat(MAX_POINTER as usize))));
        assert_eq!(find(&mut cache, start), None);
        // a file gone is forgotten
        std::fs::remove_dir_all(root.join("projects/a")).unwrap();
        assert_eq!(find(&mut cache, start), None);
        assert_eq!(cache.0.len(), 1);
        let _ = std::fs::remove_dir_all(root);
    }
}
