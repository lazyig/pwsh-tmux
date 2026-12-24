//! Which AI agent runs in each pane, and its session id. Runs on a helper thread (it
//! reads the process table and a few small files).
//!
//! - Claude Code writes `<config dir>/sessions/<pid>.json` (`CLAUDE_CONFIG_DIR`, else
//!   `~/.claude`) with `pid`, `sessionId`, `cwd` and `kind`. A pane runs it when that pid
//!   is the pane's process or one of its descendants. The name of the process does not
//!   matter; on Linux its `procStart` and `pidDomain` must be the live process's (the pid
//!   was not reused, and is not one of another container's).
//! - Codex (`codex`, the native program under any wrapper) does not say which session it
//!   has: its threads are written by an app-server daemon that one codex starts and the
//!   others share. Its session is the interactive rollout
//!   (`$CODEX_HOME/sessions/YYYY/MM/DD/rollout-*.jsonl`, first line `session_meta`) of
//!   its working directory written since it started (the latest one; with several codex
//!   processes in one directory, each takes the first one made after it started).
//! - Antigravity (`agy`) keeps the last conversation of each directory in
//!   `~/.gemini/antigravity-cli/cache/last_conversations.json`; it is taken when that
//!   conversation's file changed since the process started.
//!
//! - Claude Code Remote Control (`claude rc`, `claude remote-control`) is recognised by
//!   its command line ([`super::claude_rc`]); the sessions it starts below itself have
//!   records of their own, which do not count. Its session id is in the
//!   `<config dir>/projects/*/bridge-pointer.json` that names its pid.
//!
//! A Claude Code with no record (it writes one only once the session runs: not while it
//! asks whether to trust its folder) is taken from its command line when that names the
//! session it resumes (`--resume`, `-r`, `--session-id`); a codex with no rollout gets
//! the id of its `codex resume <id>`.
//!
//! When an id is not found it is None, and the agent is resumed with its "continue"
//! command.

use super::claude_rc::{self, Pointers};
use super::json::{self, Json};
use super::launch;
use super::procs;
use super::snapshot::{valid_id, Agent};
use crate::server::PaneId;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A pane to look at.
pub struct PaneReq {
    pub id: PaneId,
    pub generation: u32,
    pub pid: Option<u32>,
    /// The pane's current directory as the server knows it (for agents whose own
    /// directory cannot be read, on Windows).
    pub path: String,
}

/// An agent found in a pane.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub pane: PaneId,
    pub generation: u32,
    pub agent: Agent,
    pub session_id: Option<String>,
    pub cwd: String,
    /// The options it was started with that are kept ([`launch::options`]).
    pub args: Vec<String>,
    /// The session records of a Claude Code pane, whose `status` says whether it works
    /// (ext-ai-agents): its process's own, else those of the nearest processes below it
    /// that have one (the sessions of a Remote Control server).
    #[cfg_attr(not(feature = "ext-ai-agents"), allow(dead_code))]
    pub records: Vec<PathBuf>,
}

/// How far below a Claude Code process its sessions' records are looked for, in how many
/// processes, and how many are taken.
const RECORD_DEPTH: usize = 4;
const RECORD_LOOKS: usize = 64;
const RECORDS: usize = 16;

/// `root` if `has` says it has a record, else the nearest processes below it that have
/// one (not looking below those), within the limits above.
fn record_pids(children: &HashMap<u32, Vec<u32>>, root: u32, has: impl Fn(u32) -> bool) -> Vec<u32> {
    let mut queue = vec![(root, 0)];
    let mut seen = HashSet::from([root]);
    let mut out = Vec::new();
    let mut i = 0;
    while i < queue.len().min(RECORD_LOOKS) && out.len() < RECORDS {
        let (pid, depth) = queue[i];
        i += 1;
        if has(pid) {
            out.push(pid);
        } else if depth < RECORD_DEPTH {
            for &child in children.get(&pid).map(Vec::as_slice).unwrap_or_default() {
                if seen.insert(child) {
                    queue.push((child, depth + 1));
                }
            }
        }
    }
    out
}

/// The record `dir`/sessions/`pid`.json, when it is that of the live process `pid`.
fn record_of(dir: &Path, pid: u32) -> Option<(PathBuf, Json)> {
    let path = dir.join("sessions").join(format!("{pid}.json"));
    let v = super::snapshot::read_capped(&path, 1 << 20).ok().flatten().and_then(|t| json::parse(&t))?;
    live_record(&v, pid).then_some((path, v))
}

/// Where the agents keep their state.
#[derive(Clone, Debug)]
pub struct Dirs {
    pub claude: Option<PathBuf>,
    pub codex: Option<PathBuf>,
    pub agy: Option<PathBuf>,
}

impl Dirs {
    /// From the server's environment.
    pub fn from_env() -> Dirs {
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = crate::server::procinfo::home_dir().map(PathBuf::from);
        Dirs {
            claude: var("CLAUDE_CONFIG_DIR").or_else(|| home.as_ref().map(|h| h.join(".claude"))),
            codex: var("CODEX_HOME").or_else(|| home.as_ref().map(|h| h.join(".codex"))),
            agy: home.map(|h| h.join(".gemini").join("antigravity-cli")),
        }
    }
}

/// A codex rollout's first line.
#[derive(Clone, Debug)]
struct Rollout {
    id: String,
    cwd: String,
    /// Seconds since the epoch.
    created: u64,
}

/// Looks for agents; keeps what it read that does not change.
pub struct Detector {
    pub dirs: Dirs,
    /// Claude Code's bridge-pointer.json files read.
    pointers: Pointers,
    /// Rollout files read: their session (None: not an interactive session).
    rollouts: HashMap<PathBuf, Option<Rollout>>,
    /// Antigravity's last conversation per directory, and when its file was changed.
    agy_last: Option<(SystemTime, Vec<(String, String)>)>,
}

/// Codex subcommands that are not an interactive session (`resume`, `fork` and no
/// subcommand are).
const CODEX_NOT_INTERACTIVE: &[&str] = &[
    "exec", "e", "review", "app-server", "mcp-server", "mcp", "plugin", "login", "logout", "apply", "a", "completion", "sandbox", "debug", "cloud", "responses-api-proxy",
    "stdio-to-uds", "remote-control", "update", "doctor", "queue", "archive", "delete", "unarchive", "migrate-rollouts", "migrate-nfs-db", "exec-server", "features", "help",
];

/// Codex options that take a value (`codex --help`, 0.169): the word after them is not
/// a subcommand.
const CODEX_VALUE_OPTIONS: &[&str] = &[
    "-c", "--config", "--enable", "--disable", "--remote", "--remote-auth-token-env", "-i", "--image", "-m", "--model", "--local-provider", "-p", "--profile", "-s", "--sandbox", "-C",
    "--cd", "--add-dir", "-a", "--ask-for-approval",
];

/// Antigravity subcommands (`agy --help`, 1.5.3): none is an interactive session.
const AGY_SUBCOMMANDS: &[&str] = &[
    "acp", "agent", "agents", "changelog", "conversations", "help", "install", "mcp", "mic-serve", "models", "plugin", "plugins", "remote-control", "update",
];

/// Antigravity options that take a value (its flags may have one dash or two).
const AGY_VALUE_OPTIONS: &[&str] = &[
    "add-dir", "agent", "conversation", "effort", "input-format", "json-schema", "log-file", "mode", "model", "output-format", "print-timeout", "project", "settings", "r", "resume",
];

/// Claude Code subcommands (`claude --help`, 2.1): none is an interactive session that
/// an id option resumes. (`rc` and `remote-control` are [`claude_rc`]'s.)
const CLAUDE_SUBCOMMANDS: &[&str] = &[
    "agents", "attach", "auth", "auto-mode", "config", "daemon", "doctor", "gateway", "install", "kill", "logs", "mcp", "migrate-installer", "plugin", "plugins", "project", "rc",
    "remote-control", "respawn", "rm", "setup-token", "stop", "ultrareview", "update", "upgrade",
];

/// Seconds of slack between clocks (a file's time and a process's start).
const SLACK: u64 = 2;

/// Seconds a Claude Code record's `startedAt` may be before its process's start (the
/// clocks are read differently); an older record is another process's that had the pid.
pub(super) const CLAUDE_SLACK: u64 = 5;

/// How far back codex rollouts are looked for (a codex running longer than this gets no
/// id, and is resumed with `codex resume --last`).
const CODEX_LOOK_BACK: u64 = 14 * 86_400;

impl Detector {
    pub fn new(dirs: Dirs) -> Detector {
        Detector { dirs, pointers: Pointers::default(), rollouts: HashMap::new(), agy_last: None }
    }

    /// The agent each pane runs (panes with none are left out).
    pub fn scan(&mut self, panes: &[PaneReq]) -> Vec<Found> {
        let table = procs::table();
        let kids = procs::children(&table);
        // every process under a pane: (pane's position in `panes`, depth)
        let mut under: HashMap<u32, (usize, usize)> = HashMap::new();
        for (i, p) in panes.iter().enumerate() {
            let Some(root) = p.pid.filter(|pid| table.contains_key(pid)) else { continue };
            for (pid, depth) in procs::descendants(&table, &kids, root) {
                under.entry(pid).or_insert((i, depth));
            }
        }
        // the nearest agent below each pane: (depth, agent, pid, id, cwd)
        type Candidate = (usize, Agent, u32, Option<String>, Option<String>);
        let mut best: HashMap<usize, Candidate> = HashMap::new();
        fn offer(best: &mut HashMap<usize, Candidate>, i: usize, cand: Candidate) {
            if best.get(&i).is_none_or(|b| (cand.0, cand.1) < (b.0, b.1)) {
                best.insert(i, cand);
            }
        }
        // (a Remote Control server is nearer the pane than the sessions it runs, whose
        // records are below)
        for (pid, session_id, cwd) in claude_rc::servers(&mut self.pointers, self.dirs.claude.as_deref(), &table, &under) {
            let (i, depth) = under[&pid];
            offer(&mut best, i, (depth, Agent::ClaudeRc, pid, session_id, cwd));
        }
        for (pid, session_id, cwd) in self.claude_sessions(&under) {
            let (i, depth) = under[&pid];
            offer(&mut best, i, (depth, Agent::Claude, pid, session_id, cwd));
        }
        // a pane with no record of Claude Code: one whose command line names the session
        // (a record, at whatever depth, wins over every command line)
        let recorded: HashSet<usize> = best.iter().filter(|(_, b)| matches!(b.1, Agent::Claude | Agent::ClaudeRc)).map(|(i, _)| *i).collect();
        for (&pid, &(i, depth)) in &under {
            let Some(p) = table.get(&pid).filter(|_| !recorded.contains(&i)) else { continue };
            let Some(args) = procs::args(pid) else { continue };
            if let Some(id) = claude_rc::claude_args(&p.name, &args).and_then(claude_resumed) {
                offer(&mut best, i, (depth, Agent::Claude, pid, Some(id), None));
            }
        }
        for (&pid, &(i, depth)) in &under {
            let Some(p) = table.get(&pid) else { continue };
            let agent = if procs::named(&p.name, "codex") {
                Agent::Codex
            } else if procs::named(&p.name, "agy") {
                Agent::Agy
            } else {
                continue;
            };
            if best.get(&i).is_some_and(|b| (b.0, b.1) <= (depth, agent)) || !interactive(agent, procs::args(pid).as_deref()) {
                continue;
            }
            // (for codex, the id its command line resumes, until a rollout says)
            let resumed = if agent == Agent::Codex { procs::args(pid).and_then(|a| codex_resumed(&a)) } else { None };
            offer(&mut best, i, (depth, agent, pid, resumed, None));
        }
        let mut found: Vec<Found> = Vec::new();
        let mut codex: Vec<(usize, String, Option<u64>)> = Vec::new();
        let mut agy: Vec<(usize, String, Option<u64>)> = Vec::new();
        let mut order: Vec<_> = best.into_iter().collect();
        order.sort_by_key(|(i, _)| *i);
        for (i, (_, agent, pid, session_id, cwd)) in order {
            let pane = &panes[i];
            let cwd = cwd.or_else(|| procs::cwd(pid)).unwrap_or_else(|| pane.path.clone());
            match agent {
                Agent::Codex => codex.push((found.len(), cwd.clone(), procs::start_time(pid))),
                Agent::Agy => agy.push((found.len(), cwd.clone(), procs::start_time(pid))),
                Agent::Claude | Agent::ClaudeRc => {}
            }
            let args = table.get(&pid).and_then(|p| Some(launch_options(agent, &p.name, &procs::args(pid)?))).unwrap_or_default();
            let records = match (&self.dirs.claude, agent) {
                (Some(dir), Agent::Claude | Agent::ClaudeRc) => {
                    let live = |p: u32| table.contains_key(&p) && record_of(dir, p).is_some();
                    record_pids(&kids, pid, live).into_iter().map(|p| dir.join("sessions").join(format!("{p}.json"))).collect()
                }
                _ => Vec::new(),
            };
            found.push(Found { pane: pane.id, generation: pane.generation, agent, session_id, cwd, args, records });
        }
        if !codex.is_empty() {
            for (k, id) in self.codex_sessions(&codex, secs(SystemTime::now())) {
                if id.is_some() {
                    found[k].session_id = id;
                }
            }
        }
        // a directory's last conversation is the newest agy's there; the others' are not
        // known
        for (n, (k, cwd, start)) in agy.iter().enumerate() {
            let newer = agy.iter().enumerate().any(|(m, (_, c, s))| m != n && same_dir(c, cwd) && (*s, m) > (*start, n));
            found[*k].session_id = if newer { None } else { self.agy_conversation(cwd, *start) };
        }
        found
    }

    /// Claude Code sessions run by processes in `under`: (pid, session id, its directory).
    fn claude_sessions(&self, under: &HashMap<u32, (usize, usize)>) -> Vec<(u32, Option<String>, Option<String>)> {
        let Some(dir) = self.dirs.claude.as_ref().map(|d| d.join("sessions")) else { return Vec::new() };
        let Ok(list) = std::fs::read_dir(&dir) else { return Vec::new() };
        let mut out = Vec::new();
        for e in list.flatten() {
            let name = e.file_name();
            let Some(pid) = name.to_str().and_then(|n| n.strip_suffix(".json")).and_then(|n| n.parse::<u32>().ok()) else { continue };
            if !under.contains_key(&pid) {
                continue;
            }
            let Some(v) = super::snapshot::read_capped(&e.path(), 1 << 20).ok().flatten().and_then(|t| json::parse(&t)) else { continue };
            if let Some(session) = claude_record(&v, pid) {
                out.push((pid, session.0, session.1));
            }
        }
        out
    }

    /// Ids for codex processes (position in the results, directory, start time): the
    /// latest interactive rollout of the directory changed since the process started;
    /// of several processes in one directory, each (the latest started first) takes the
    /// first one made after it started that no later process took.
    /// A process whose start is not known (or older than [`CODEX_LOOK_BACK`]) gets none.
    fn codex_sessions(&mut self, procs: &[(usize, String, Option<u64>)], now: u64) -> Vec<(usize, Option<String>)> {
        let horizon = now.saturating_sub(CODEX_LOOK_BACK);
        let known = |p: &&(usize, String, Option<u64>)| p.2.is_some_and(|s| s >= horizon);
        let Some(earliest) = procs.iter().filter(known).filter_map(|p| p.2).min() else {
            return procs.iter().map(|p| (p.0, None)).collect();
        };
        let files = self.dirs.codex.as_ref().map(|c| rollout_files(&c.join("sessions"), earliest)).unwrap_or_default();
        // (rollout, modified)
        let mut recent: Vec<(Rollout, u64)> = Vec::new();
        let mut seen = HashSet::new();
        for (path, modified) in files {
            seen.insert(path.clone());
            // a first line codex has not finished writing is read again on the next scan
            let meta = match self.rollouts.get(&path) {
                Some(meta) => meta.clone(),
                None => {
                    let (meta, whole) = read_rollout(&path);
                    if whole {
                        self.rollouts.insert(path.clone(), meta.clone());
                    }
                    meta
                }
            };
            if let Some(r) = meta {
                recent.push((r, modified));
            }
        }
        // forget files no longer looked at
        self.rollouts.retain(|p, _| seen.contains(p));
        let mut out = Vec::new();
        let mut taken: HashSet<String> = HashSet::new();
        // (a directory is resolved once a scan, not for every process and rollout)
        let mut dirs = Resolved::default();
        // newest process first
        let mut order: Vec<&(usize, String, Option<u64>)> = procs.iter().collect();
        order.sort_by_key(|p| std::cmp::Reverse(p.2));
        for p in order {
            let (k, cwd) = (p.0, &p.1);
            let Some(start) = p.2.filter(|_| known(&p)) else {
                out.push((k, None));
                continue;
            };
            let alone = procs.iter().filter(|p| dirs.same(&p.1, cwd)).count() == 1;
            let pick = recent
                .iter()
                .filter(|(r, modified)| modified + SLACK >= start && !taken.contains(&r.id) && dirs.same(&r.cwd, cwd))
                .filter(|(r, _)| alone || r.created + SLACK >= start)
                .max_by_key(|(r, modified)| if alone { *modified } else { u64::MAX - r.created })
                .map(|(r, _)| r.id.clone());
            if let Some(id) = &pick {
                taken.insert(id.clone());
            }
            out.push((k, pick));
        }
        out
    }

    /// Antigravity's last conversation in `cwd`, if it changed since `start`.
    fn agy_conversation(&mut self, cwd: &str, start: Option<u64>) -> Option<String> {
        let dir = self.dirs.agy.clone()?;
        let file = dir.join("cache").join("last_conversations.json");
        let modified = std::fs::metadata(&file).and_then(|m| m.modified()).ok()?;
        if self.agy_last.as_ref().is_none_or(|(t, _)| *t != modified) {
            let map = super::snapshot::read_capped(&file, 4 << 20).ok().flatten().and_then(|t| json::parse(&t)).map(|v| match v {
                Json::Obj(m) => m.into_iter().filter_map(|(k, v)| Some((k, v.as_str()?.to_string()))).collect(),
                _ => Vec::new(),
            });
            self.agy_last = Some((modified, map.unwrap_or_default()));
        }
        let (_, map) = self.agy_last.as_ref()?;
        let id = map.iter().find(|(dir, _)| same_dir(dir, cwd)).map(|(_, id)| id.clone()).filter(|id| valid_id(id))?;
        let changed = secs(std::fs::metadata(dir.join("conversations").join(format!("{id}.db"))).and_then(|m| m.modified()).ok()?);
        (changed + SLACK >= start.unwrap_or(0)).then_some(id)
    }
}

/// Whether the session record `v` is that of the live process `pid`.
fn live_record(v: &Json, pid: u32) -> bool {
    if v.get("pid").and_then(Json::as_u64) != Some(pid as u64) || !same_process(v, pid) {
        return false;
    }
    // on every system: a record written before its process started is a dead process's
    // whose pid was reused (records of ended sessions stay behind)
    if let (Some(started), Some(start)) = (v.get("startedAt").and_then(Json::as_u64), procs::start_time(pid)) {
        // (milliseconds; a number of seconds is taken as is)
        let started = if started > 100_000_000_000 { started / 1000 } else { started };
        if started + CLAUDE_SLACK < start {
            return false;
        }
    }
    true
}

/// A Claude Code session record (`sessions/<pid>.json`) of the live process `pid`: its
/// session id (None if it has none or one that cannot be used) and directory. None when
/// the record is not an interactive session, or is not that process's.
fn claude_record(v: &Json, pid: u32) -> Option<(Option<String>, Option<String>)> {
    if v.get("kind").and_then(Json::as_str).is_some_and(|k| k != "interactive") || !live_record(v, pid) {
        return None;
    }
    let id = v.get("sessionId").and_then(Json::as_str).filter(|id| valid_id(id)).map(str::to_string);
    let cwd = v.get("cwd").and_then(Json::as_str).filter(|c| !c.is_empty()).map(str::to_string);
    Some((id, cwd))
}

/// On Linux, whether the `procStart` and `pidDomain` a Claude Code file records (a
/// session record, a bridge pointer), when it has them, are those of the live process
/// `pid` (the pid was not reused, and is not one of another container's). Elsewhere
/// they are not checked.
pub(super) fn same_process(_v: &Json, _pid: u32) -> bool {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let (Some(theirs), Some(ours)) = (_v.get("pidDomain").and_then(Json::as_str), procs::pid_domain()) {
            if theirs.starts_with("linux::") && theirs != ours {
                return false;
            }
        }
        if let Some(recorded) = _v.get("procStart").and_then(Json::as_u64) {
            if procs::start_ticks(_pid) != Some(recorded) {
                return false;
            }
        }
    }
    true
}

/// The options kept of the command line `args` of an agent's process named `name`.
fn launch_options(agent: Agent, name: &str, args: &[String]) -> Vec<String> {
    let rest = match agent {
        Agent::Claude | Agent::ClaudeRc => claude_rc::claude_args(name, args),
        Agent::Codex | Agent::Agy => args.get(1..),
    };
    launch::options(agent, rest.unwrap_or_default())
}

/// Whether an agent process with these arguments (None: not known) is an interactive
/// session: not `codex exec` and the like, not agy's updater or its print mode.
/// Only the options before the first word that is not an option count, and that word
/// (a subcommand, or a prompt) is looked at only as the subcommand it may be.
fn interactive(agent: Agent, args: Option<&[String]>) -> bool {
    let Some(args) = args else { return true };
    let rest = args.get(1..).unwrap_or_default();
    match agent {
        Agent::Codex => {
            let (_, first) = split_options(rest, |o| CODEX_VALUE_OPTIONS.contains(&o));
            !first.is_some_and(|w| CODEX_NOT_INTERACTIVE.contains(&w))
        }
        Agent::Agy => {
            // (Go flags: one dash or two, a value after `=` or as the next word)
            let name = |o: &str| o.trim_start_matches('-').split('=').next().unwrap_or("").to_string();
            let (options, first) = split_options(rest, |o| !o.contains('=') && AGY_VALUE_OPTIONS.contains(&name(o).as_str()));
            let print = options.iter().any(|o| {
                let n = name(o);
                n.starts_with("bg-") || matches!(n.as_str(), "p" | "print" | "prompt")
            });
            !print && !first.is_some_and(|w| AGY_SUBCOMMANDS.contains(&w))
        }
        Agent::Claude | Agent::ClaudeRc => true,
    }
}

/// The session an interactive Claude Code with these arguments (after `claude`) resumes:
/// the value of `--resume` or `-r`, else of `--session-id`. None for a print mode, a
/// subcommand, and without such an option (or a value that is not a usable id).
fn claude_resumed(args: &[String]) -> Option<String> {
    let args = args.split(|a| a == "--").next().unwrap_or_default();
    let (_, first) = split_options(args, |o| claude_rc::VALUE_OPTIONS.contains(&o));
    if first.is_some_and(|w| CLAUDE_SUBCOMMANDS.contains(&w)) || args.iter().any(|a| a == "-p" || a == "--print") {
        return None;
    }
    // (options may follow a prompt, or an option with several values)
    let value = |names: &[&str]| {
        args.iter().enumerate().find_map(|(i, a)| {
            let (name, joined) = a.split_once('=').map_or((a.as_str(), None), |(n, v)| (n, Some(v)));
            if !names.contains(&name) {
                return None;
            }
            joined.or_else(|| args.get(i + 1).map(String::as_str)).filter(|id| valid_id(id)).map(str::to_string)
        })
    };
    value(&["--resume", "-r"]).or_else(|| value(&["--session-id"]))
}

/// The session `codex resume <id>` names (`args` with the program's name). None for any
/// other command, and with `--last` (a word after it is a prompt).
fn codex_resumed(args: &[String]) -> Option<String> {
    let takes_value = |o: &str| CODEX_VALUE_OPTIONS.contains(&o);
    let mut rest = args.get(1..)?;
    // the words that are not options: `resume`, then the session
    let mut words = Vec::new();
    while words.len() < 2 {
        let (options, word) = split_options(rest, takes_value);
        if options.contains(&"--last") {
            return None;
        }
        let word = word?;
        words.push(word);
        let at = rest.iter().position(|a| std::ptr::eq(a.as_str(), word))?;
        rest = &rest[at + 1..];
    }
    (words[0] == "resume" && valid_id(words[1])).then(|| words[1].to_string())
}

/// The options before the first word that is not one (`takes_value` says which options
/// have their value in the next word), and that word. `--` ends the options.
pub(super) fn split_options<'a>(args: &'a [String], takes_value: impl Fn(&str) -> bool) -> (Vec<&'a str>, Option<&'a str>) {
    let mut options = Vec::new();
    let mut i = 0;
    while let Some(a) = args.get(i) {
        let a = a.as_str();
        if a == "--" {
            return (options, args.get(i + 1).map(String::as_str));
        }
        if !a.starts_with('-') || a == "-" {
            return (options, Some(a));
        }
        options.push(a);
        i += if takes_value(a) { 2 } else { 1 };
    }
    (options, None)
}

/// Whether two directories are the same: as written (without a trailing separator; on
/// Windows either separator and any case), else once resolved.
pub(super) fn same_dir(a: &str, b: &str) -> bool {
    Resolved::default().same(a, b)
}

/// The directories [`Resolved::same`] has resolved (None: it cannot be).
#[derive(Default)]
struct Resolved(HashMap<String, Option<PathBuf>>);

impl Resolved {
    fn resolve(&mut self, dir: &str) -> Option<&PathBuf> {
        if !self.0.contains_key(dir) {
            self.0.insert(dir.to_string(), std::fs::canonicalize(dir).ok());
        }
        self.0[dir].as_ref()
    }

    /// [`same_dir`].
    fn same(&mut self, a: &str, b: &str) -> bool {
        same_written(a, b) || {
            let x = self.resolve(a).cloned();
            x.is_some() && x.as_ref() == self.resolve(b)
        }
    }
}

fn same_written(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        let s = if cfg!(windows) { s.replace('\\', "/").to_lowercase() } else { s.to_string() };
        let t = s.trim_end_matches('/');
        if t.is_empty() { s } else { t.to_string() }
    };
    norm(a) == norm(b)
}

fn secs(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Rollout files under `sessions` (its YYYY/MM/DD directories from the day before
/// `since` on) changed since `since`: (path, when changed).
fn rollout_files(sessions: &Path, since: u64) -> Vec<(PathBuf, u64)> {
    // (the directories are named in local time: a day earlier covers any time zone)
    let first = chrono::DateTime::from_timestamp(since.saturating_sub(86_400 + SLACK) as i64, 0).map(|d| d.date_naive());
    let first = first.map(|d| {
        use chrono::Datelike;
        (d.year() as u32, d.month(), d.day())
    });
    let numbered = |dir: &Path| -> Vec<(u32, PathBuf)> {
        std::fs::read_dir(dir)
            .map(|r| r.flatten().filter_map(|e| Some((e.file_name().to_str()?.parse::<u32>().ok()?, e.path()))).collect())
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    for (y, ydir) in numbered(sessions) {
        if first.is_some_and(|f| y < f.0) {
            continue;
        }
        for (m, mdir) in numbered(&ydir) {
            if first.is_some_and(|f| (y, m) < (f.0, f.1)) {
                continue;
            }
            for (d, ddir) in numbered(&mdir) {
                if first.is_some_and(|f| (y, m, d) < f) {
                    continue;
                }
                let Ok(files) = std::fs::read_dir(&ddir) else { continue };
                for f in files.flatten() {
                    let name = f.file_name();
                    let name = name.to_string_lossy();
                    if !(name.starts_with("rollout-") && name.ends_with(".jsonl")) {
                        continue;
                    }
                    let Some(modified) = f.metadata().and_then(|m| m.modified()).ok().map(secs) else { continue };
                    if modified + SLACK >= since {
                        out.push((f.path(), modified));
                    }
                }
            }
        }
    }
    out
}

/// The interactive session a rollout file holds (its first line), None for any other
/// (`codex exec`, a subagent's, a review's) or a file that cannot be read.
/// A rollout's first line, and whether it was read whole (ends with a newline, or is at
/// the 4 MiB cap, which a later read would not get past either).
fn read_rollout(path: &Path) -> (Option<Rollout>, bool) {
    use std::io::{BufRead, Read};
    const CAP: u64 = 4 << 20;
    let Ok(f) = std::fs::File::open(path) else { return (None, false) };
    let mut line = String::new();
    if std::io::BufReader::new(f.take(CAP)).read_line(&mut line).is_err() {
        return (None, false);
    }
    let whole = line.ends_with('\n') || line.len() as u64 >= CAP;
    (rollout_meta(&line), whole)
}

fn rollout_meta(line: &str) -> Option<Rollout> {
    let v = json::parse(line.trim_end())?;
    if v.get("type").and_then(Json::as_str) != Some("session_meta") {
        return None;
    }
    let p = v.get("payload")?;
    // codex exec, and threads codex made itself (source is an object for subagents)
    if p.get("originator").and_then(Json::as_str).is_some_and(|o| o == "codex_exec") {
        return None;
    }
    match p.get("source") {
        None => {}
        Some(Json::Str(s)) if s != "exec" => {}
        Some(_) => return None,
    }
    let id = p.get("id").and_then(Json::as_str).filter(|id| valid_id(id))?.to_string();
    let cwd = p.get("cwd").and_then(Json::as_str)?.to_string();
    let created = p
        .get("timestamp")
        .and_then(Json::as_str)
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map(|t| t.timestamp().max(0) as u64)
        .unwrap_or(0);
    Some(Rollout { id, cwd, created })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_records() {
        let me = std::process::id();
        let rec = |extra: &str| json::parse(&format!(r#"{{"pid":{me},"sessionId":"abc-123","cwd":"/w"{extra}}}"#)).unwrap();
        assert_eq!(claude_record(&rec(""), me), Some((Some("abc-123".into()), Some("/w".into()))));
        assert_eq!(claude_record(&rec(r#","kind":"interactive""#), me).map(|r| r.0), Some(Some("abc-123".into())));
        assert_eq!(claude_record(&rec(r#","kind":"sdk""#), me), None);
        assert_eq!(claude_record(&rec(""), me + 1), None);
        let bad_id = json::parse(&format!(r#"{{"pid":{me},"sessionId":"a b","cwd":"/w"}}"#)).unwrap();
        assert_eq!(claude_record(&bad_id, me), Some((None, Some("/w".into()))));
        // a record older than the process with its pid is another (dead) process's
        let now_ms = secs(SystemTime::now()) * 1000;
        assert!(claude_record(&rec(&format!(r#","startedAt":{now_ms}"#)), me).is_some());
        assert_eq!(claude_record(&rec(r#","startedAt":1000000"#), me), None);
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let ticks = procs::start_ticks(me).unwrap();
            assert!(claude_record(&rec(&format!(r#","procStart":"{ticks}""#)), me).is_some());
            assert_eq!(claude_record(&rec(&format!(r#","procStart":"{}""#, ticks + 1)), me), None);
            let ours = procs::pid_domain().unwrap();
            assert!(claude_record(&rec(&format!(r#","pidDomain":"{ours}""#)), me).is_some());
            assert_eq!(claude_record(&rec(r#","pidDomain":"linux::pid:[1]""#), me), None);
        }
    }

    #[test]
    fn records_below_the_agent() {
        // 1: a Remote Control server; 2 and 5 its sessions, 3 below 2, 4 and 6 to 8 helpers
        let kids: HashMap<u32, Vec<u32>> = [(1, vec![2, 4]), (2, vec![3]), (4, vec![5]), (5, vec![]), (6, vec![7]), (7, vec![8])].into();
        let find = |root, with: &[u32]| record_pids(&kids, root, |p| with.contains(&p));
        // the process's own, and nothing below it
        assert_eq!(find(1, &[1, 2, 3]), vec![1]);
        // else the nearest ones below, not those below them
        assert_eq!(find(1, &[2, 3, 5]), vec![2, 5]);
        assert_eq!(find(1, &[3]), vec![3]);
        assert!(find(1, &[]).is_empty());
        // only so deep, and a cycle of reused pids ends
        let chain: HashMap<u32, Vec<u32>> = (1..10).map(|p| (p, vec![p + 1])).collect();
        assert_eq!(record_pids(&chain, 1, |p| p == 1 + RECORD_DEPTH as u32), vec![1 + RECORD_DEPTH as u32]);
        assert!(record_pids(&chain, 1, |p| p == 2 + RECORD_DEPTH as u32).is_empty());
        let cycle: HashMap<u32, Vec<u32>> = [(1, vec![2]), (2, vec![1])].into();
        assert!(record_pids(&cycle, 1, |_| false).is_empty());
        // and only so many
        let many: HashMap<u32, Vec<u32>> = [(1, (2..200).collect())].into();
        assert_eq!(record_pids(&many, 1, |p| p > 1).len(), RECORDS);
    }

    #[test]
    fn rollout_first_lines() {
        let line = |originator: &str, source: &str| {
            format!(r#"{{"timestamp":"x","type":"session_meta","payload":{{"id":"01a2-ff","timestamp":"2026-11-25T00:25:27.834Z","cwd":"/w","originator":"{originator}","source":{source},"cli_version":"0.169.0"}}}}"#)
        };
        let r = rollout_meta(&line("codex-tui", "\"cli\"")).unwrap();
        assert_eq!((r.id.as_str(), r.cwd.as_str(), r.created), ("01a2-ff", "/w", 1_795_566_327));
        assert!(rollout_meta(&line("codex-tui", "\"vscode\"")).is_some());
        assert!(rollout_meta(&line("codex_exec", "\"exec\"")).is_none());
        assert!(rollout_meta(&line("codex-tui", r#"{"subagent":"review"}"#)).is_none());
        assert!(rollout_meta(r#"{"type":"response_item","payload":{}}"#).is_none());
    }

    #[test]
    fn interactive_agents() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(interactive(Agent::Codex, None));
        assert!(interactive(Agent::Codex, Some(&a(&["codex"]))));
        assert!(interactive(Agent::Codex, Some(&a(&["codex", "resume", "--last"]))));
        assert!(interactive(Agent::Codex, Some(&a(&["codex", "exec the plan"]))));
        assert!(!interactive(Agent::Codex, Some(&a(&["codex", "exec", "hi"]))));
        assert!(!interactive(Agent::Codex, Some(&a(&["codex", "app-server", "--listen", "unix://"]))));
        assert!(interactive(Agent::Agy, Some(&a(&["agy", "--continue"]))));
        assert!(!interactive(Agent::Agy, Some(&a(&["agy", "--bg-updater"]))));
        assert!(!interactive(Agent::Agy, Some(&a(&["agy", "-p=hello"]))));
        // only the first word that is not an option is a subcommand
        assert!(interactive(Agent::Codex, Some(&a(&["codex", "--cd", "e"]))));
        assert!(interactive(Agent::Codex, Some(&a(&["codex", "-m", "exec"]))));
        // (a first word that is a subcommand is one, as codex parses it)
        assert!(!interactive(Agent::Codex, Some(&a(&["codex", "-m", "o3", "a"]))));
        assert!(interactive(Agent::Codex, Some(&a(&["codex", "resume", "exec"]))));
        assert!(interactive(Agent::Codex, Some(&a(&["codex", "--search", "debug this"]))));
        assert!(!interactive(Agent::Codex, Some(&a(&["codex", "-c", "x=1", "exec", "hi"]))));
        assert!(!interactive(Agent::Codex, Some(&a(&["codex", "--oss", "e", "hi"]))));
        assert!(!interactive(Agent::Agy, Some(&a(&["agy", "--model", "p", "-p"]))));
        assert!(interactive(Agent::Agy, Some(&a(&["agy", "--model", "p"]))));
        assert!(interactive(Agent::Agy, Some(&a(&["agy", "-i", "fix -p handling"]))));
        assert!(interactive(Agent::Agy, Some(&a(&["agy", "--", "-p"]))));
        assert!(!interactive(Agent::Agy, Some(&a(&["agy", "-print", "hi"]))));
        assert!(!interactive(Agent::Agy, Some(&a(&["agy", "mcp", "list"]))));
    }

    #[test]
    fn resumed_sessions_by_command_line() {
        let words = |line: &str| line.split_whitespace().map(str::to_string).collect::<Vec<_>>();
        for (args, id) in [
            ("--resume abc-1", "abc-1"),
            ("--resume=abc-1", "abc-1"),
            ("-r abc-1", "abc-1"),
            ("--session-id abc-1", "abc-1"),
            ("--session-id=abc-1 --model m", "abc-1"),
            ("--model opus --dangerously-skip-permissions --resume abc-1", "abc-1"),
            ("--add-dir a b --resume abc-1", "abc-1"),
            ("fix --resume abc-1", "abc-1"),
            // forked: the session asked to resume, not the new one's
            ("--resume abc-1 --fork-session --session-id def-2", "abc-1"),
        ] {
            assert_eq!(claude_resumed(&words(args)).as_deref(), Some(id), "{args}");
        }
        for args in [
            "",
            "--continue",
            "--resume",
            "--resume --verbose",
            "--resume=",
            "--resume a/b",
            "-p --resume abc-1",
            "--resume abc-1 --print",
            "--model m rc --session-id abc-1",
            "remote-control --session-id abc-1",
            "mcp add x --resume abc-1",
            "--verbose update --resume abc-1",
            "config --resume abc-1",
            "-- --resume abc-1",
        ] {
            assert_eq!(claude_resumed(&words(args)), None, "{args}");
        }
        for (args, id) in [("codex resume abc-1", "abc-1"), ("codex -m o3 resume -c x=1 abc-1 go on", "abc-1")] {
            assert_eq!(codex_resumed(&words(args)).as_deref(), Some(id), "{args}");
        }
        for args in ["codex", "codex resume", "codex resume --last", "codex resume --last abc-1", "codex fork abc-1", "codex exec resume abc-1", "codex -m resume abc-1", "codex abc-1"] {
            assert_eq!(codex_resumed(&words(args)), None, "{args}");
        }
    }

    #[test]
    fn directories_compare() {
        assert!(same_dir("/a/b", "/a/b/") && same_dir("/", "/") && !same_dir("/a/b", "/a/c"));
        if cfg!(windows) {
            assert!(same_dir(r"C:\Users\X", "c:/users/x/"));
        }
    }

    /// A rollout tree with sessions of two codex processes in one directory and one in
    /// another.
    #[cfg(unix)]
    #[test]
    fn a_directory_is_the_same_through_a_link_once_resolved() {
        let base = std::env::temp_dir().join(format!("pwsh-tmux-same-dir-{}", std::process::id()));
        let real = base.join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, base.join("link")).unwrap();
        let (real, link) = (real.to_str().unwrap(), format!("{}/link/", base.display()));
        let mut dirs = Resolved::default();
        for _ in 0..2 {
            assert!(dirs.same(real, &link));
            assert!(!dirs.same(real, "/nonexistent-dir"));
            assert!(dirs.same("/nonexistent-dir/", "/nonexistent-dir"), "as written");
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn codex_sessions_by_directory_and_start() {
        let root = std::env::temp_dir().join(format!("pwsh-tmux-ai-codex-{}", std::process::id()));
        let day = root.join("sessions/2026/11/25");
        std::fs::create_dir_all(&day).unwrap();
        let write = |name: &str, id: &str, cwd: &str, created: &str, exec: bool| {
            let (o, s) = if exec { ("codex_exec", "\"exec\"") } else { ("codex-tui", "\"cli\"") };
            let text = format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"timestamp\":\"{created}\",\"cwd\":\"{cwd}\",\"originator\":\"{o}\",\"source\":{s}}}}}\n{{\"type\":\"x\"}}\n");
            std::fs::write(day.join(format!("rollout-{name}.jsonl")), text).unwrap();
        };
        // (the files are all modified now; creation times tell the processes apart)
        write("1", "id-old", "/p", "2026-11-25T00:00:00Z", false);
        write("2", "id-new", "/p", "2026-11-25T00:10:00Z", false);
        write("3", "id-exec", "/p", "2026-11-25T00:20:00Z", true);
        write("4", "id-q", "/q", "2026-11-25T00:00:00Z", false);
        let t = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp() as u64;
        let mut d = Detector::new(Dirs { claude: None, codex: Some(root.clone()), agy: None });
        let ids = d.codex_sessions(&[
            (0, "/p".into(), Some(t("2026-11-24T23:59:00Z"))),
            (1, "/p".into(), Some(t("2026-11-25T00:05:00Z"))),
            (2, "/q".into(), Some(t("2026-11-24T23:00:00Z"))),
            (3, "/r".into(), Some(t("2026-11-24T23:00:00Z"))),
            // a start that is not known, or too long ago: no id
            (4, "/s".into(), None),
        ], t("2026-11-25T01:00:00Z"));
        let get = |k: usize| ids.iter().find(|i| i.0 == k).unwrap().1.clone();
        assert_eq!(get(1).as_deref(), Some("id-new"));
        assert_eq!(get(0).as_deref(), Some("id-old"));
        // alone in its directory: the latest changed rollout, even one made before it
        // started (a resumed session)
        assert_eq!(get(2).as_deref(), Some("id-q"));
        assert_eq!(get(3), None);
        assert_eq!(get(4), None);
        let old = d.codex_sessions(&[(0, "/q".into(), Some(t("2026-11-24T23:00:00Z")))], t("2026-11-24T23:00:00Z") + CODEX_LOOK_BACK + 1);
        assert_eq!(old, vec![(0, None)]);
        // the exec rollout was read once and remembered as not interactive
        assert_eq!(d.rollouts.len(), 4);
        assert_eq!(d.rollouts.values().filter(|r| r.is_none()).count(), 1);
        // a first line codex is still writing is not remembered, and is read again
        let line = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"id-r\",\"timestamp\":\"2026-11-25T00:30:00Z\",\"cwd\":\"/r\",\"originator\":\"codex-tui\",\"source\":\"cli\"}}\n";
        let path = day.join("rollout-5.jsonl");
        std::fs::write(&path, &line[..40]).unwrap();
        let r = [(0, "/r".into(), Some(t("2026-11-25T00:25:00Z")))];
        assert_eq!(d.codex_sessions(&r, t("2026-11-25T01:00:00Z")), vec![(0, None)]);
        assert!(!d.rollouts.contains_key(&path));
        std::fs::write(&path, line).unwrap();
        assert_eq!(d.codex_sessions(&r, t("2026-11-25T01:00:00Z")), vec![(0, Some("id-r".into()))]);
        assert!(d.rollouts.contains_key(&path));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn agy_conversations() {
        let root = std::env::temp_dir().join(format!("pwsh-tmux-ai-agy-{}", std::process::id()));
        std::fs::create_dir_all(root.join("cache")).unwrap();
        std::fs::create_dir_all(root.join("conversations")).unwrap();
        std::fs::write(root.join("cache/last_conversations.json"), r#"{"/w":"c0ffee-1","/v":"bad id"}"#).unwrap();
        std::fs::write(root.join("conversations/c0ffee-1.db"), "").unwrap();
        let mut d = Detector::new(Dirs { claude: None, codex: None, agy: Some(root.clone()) });
        let now = secs(SystemTime::now());
        assert_eq!(d.agy_conversation("/w", Some(now - 60)).as_deref(), Some("c0ffee-1"));
        assert_eq!(d.agy_conversation("/w/", Some(now - 60)).as_deref(), Some("c0ffee-1"));
        // the conversation is older than the process: another run's
        assert_eq!(d.agy_conversation("/w", Some(now + 600)), None);
        assert_eq!(d.agy_conversation("/v", Some(0)), None);
        assert_eq!(d.agy_conversation("/x", Some(0)), None);
        let _ = std::fs::remove_dir_all(root);
    }
}
