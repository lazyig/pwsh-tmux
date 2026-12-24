//! ext-ai-agents: commands for AI agents (Claude Code, Codex, ...) that work in a pane
//! and need other panes: to run a server or a long build next to them (`ai-run`), wait
//! for its output instead of polling with sleep (`ai-wait`), read only what is new
//! (`ai-read -s`), and see what runs where (`ai-ls`). `#{ai_state}` says whether an
//! agent works, waits for its user or is idle, and a window rings its bell once when
//! one of its agents starts waiting. `ai-next` (prefix `a`) goes to an agent that waits,
//! and `#{ai_working}`, `#{ai_waiting}`, `#{ai_idle}` count them for a status line.
//!
//! - The caller of a command is the pane the client was started in (the client sends
//!   `PWSH_TMUX_PANE`, `Identity::ctx_pane`). `ai-run` marks the panes it makes
//!   `@ai_owner %<caller>`; `ai-send` and `ai-kill` only act on those, or on a pane the
//!   user handed over with `@ai_allow on`. The user is the same either way: this keeps
//!   an agent from typing into the wrong pane by mistake, it is not a security boundary.
//! - Waits (`ai-wait`, `ai-run -w`) never block the server loop: the command returns
//!   `Err("\0ext-wait\0<token>")`, `run_queue` hands the rest of the client's queue to
//!   [`park`], and the wait is checked when the pane has output ([`pane_output`]), when
//!   its command exits ([`pane_exited`]) and by [`tick`] (idle time, timeouts, panes that
//!   have gone), which runs each time round the server loop; the loop sleeps until the
//!   next of those is due ([`deadline`]), as it has no once-a-second tick. Then the queue
//!   continues from the pending queues (its output in the client's), or is finished
//!   with an error. A waiting queue holds its client's later items back
//!   ([`holds_queue`]), and goes with its client ([`client_lost`]); when the server
//!   exits the waits fail ([`server_exiting`]).

mod screen;
mod text;

use super::ai_sessions::{next_read, pane_records, trust, Records, Status};
use crate::opts::Opts;
use crate::server::{ClientId, Ctx, Flow, PaneId, Queue, Server, SessId, WinId};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// The commands of this extension: (name, alias, flags without value, flags with value).
pub const COMMANDS: [(&str, &str, &str, &str); 8] = [
    ("ai-help", "", "", ""),
    ("ai-kill", "", "", "t"),
    ("ai-ls", "", "j", ""),
    ("ai-next", "", "p", ""),
    ("ai-read", "", "s", "St"),
    ("ai-run", "", "kWw", "cnT"),
    ("ai-send", "", "l", "t"),
    ("ai-wait", "", "", "ipTt"),
];
/// Their argument counts.
pub const ARG_COUNTS: [(&str, i32, i32); 8] = [("ai-help", 0, 0), ("ai-kill", 0, 0), ("ai-ls", 0, 0), ("ai-next", 0, 0), ("ai-read", 0, 0), ("ai-run", 1, -1), ("ai-send", 1, -1), ("ai-wait", 0, 0)];
/// Their usage strings.
pub const USAGE: [(&str, &str); 8] = [
    ("ai-help", ""),
    ("ai-kill", "[-t target-pane]"),
    ("ai-ls", "[-j]"),
    ("ai-next", "[-p]"),
    ("ai-read", "[-s] [-S lines] [-t target-pane]"),
    ("ai-run", "[-kWw] [-c start-directory] [-n name] [-T timeout] shell-command [argument ...]"),
    ("ai-send", "[-l] [-t target-pane] key ..."),
    ("ai-wait", "[-i idle-seconds] [-p regex] [-T timeout] [-t target-pane]"),
];

/// How often Claude Code's session records are looked at for a change.
const RECORDS_EVERY: Duration = Duration::from_secs(1);

/// The queue item `ai-run -w` adds after its output: closes the pane (unless -k).
static CLOSE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| crate::server::internal_mark("ext-ai-close"));

/// The server state of this extension.
#[derive(Default)]
pub struct State {
    /// Waits a command has set up, until `run_queue` hands over its queue ([`park`]).
    setup: Vec<Wait>,
    /// Waits with their queues.
    waits: Vec<Wait>,
    next_token: u64,
    /// `ai-read -s`: where each (reader pane, read pane) has read to.
    cursors: HashMap<(Option<PaneId>, PaneId), ReadPos>,
    /// Panes that waited for their user at the last look (pane, generation).
    waiting: HashSet<(PaneId, u32)>,
    /// The screens of the panes running an agent, looked at for what it does.
    screens: HashMap<PaneId, Screen>,
    /// The session records of the panes running Claude Code, and when they are next
    /// looked at.
    records: HashMap<PaneId, Records>,
    records_due: Option<Instant>,
}

/// What an agent's pane was last seen to show.
struct Screen {
    generation: u32,
    /// It waits for the user ([`screen::waiting`]).
    asks: bool,
    /// It shows that it works ([`screen::working`]).
    works: bool,
    /// When the screen is to be read (None: no output since it was).
    due: Option<Instant>,
    read: Option<Instant>,
}

/// Where a reader of a pane has read to (`ai-read -s`).
struct ReadPos {
    /// The pane's generation (a respawned pane is read from its start).
    generation: u32,
    /// The number of the next line to read.
    next: u64,
    /// The lines numbered `shown_from` up to `next` as they were read, those that were on
    /// the screen then (only those can change): a line among them that is different
    /// now (it grew, or was redrawn) is read again, with what follows it.
    shown_from: u64,
    shown: Vec<String>,
}

struct Wait {
    token: u64,
    pane: PaneId,
    generation: u32,
    what: What,
    started: Instant,
    deadline: Option<Instant>,
    queue: Option<Queue>,
}

enum What {
    /// `ai-run -w`: the pane's text and exit status; the pane is closed after unless `keep`.
    Run { keep: bool },
    /// `ai-wait`: a line matching `re`, `idle` without output, or the exit.
    Wait { re: Option<fancy_regex::Regex>, idle: Option<Duration>, seen: text::Seen },
}

/// How a wait ends: output (and the exit status for the client), or an error.
enum Outcome {
    Out(String, i32),
    Fail(String),
}

// ---- helpers -------------------------------------------------------------------------------

/// The pane the command's client runs in (its `PWSH_TMUX_PANE`), if that pane exists.
fn caller(srv: &Server, ctx: &Ctx) -> Option<PaneId> {
    let c = ctx.reply.or(ctx.client)?;
    srv.clients.get(&c)?.ident.as_ref()?.ctx_pane.filter(|p| srv.panes.contains_key(p))
}

/// The directory the command's client runs in.
fn client_cwd(srv: &Server, ctx: &Ctx) -> Option<String> {
    let c = ctx.reply.or(ctx.client)?;
    srv.clients.get(&c)?.ident.as_ref().map(|i| i.cwd.clone()).filter(|d| !d.is_empty())
}

/// Whether the queue can wait: it is a client's (as wait-for's check).
fn able(srv: &Server, ctx: &Ctx) -> bool {
    ctx.hook_depth < 2 && ctx.reply.or(ctx.client).is_some_and(|c| srv.clients.contains_key(&c))
}

/// The pane `-t` names (the current pane without it).
fn target(srv: &Server, ctx: &Ctx, o: &Opts) -> Result<PaneId, String> {
    srv.resolve_pane(ctx, o.get('t'))?.pane.ok_or_else(|| "no such pane".to_string())
}

/// Seconds (a decimal number, at least 0) given to `flag`.
fn seconds(o: &Opts, flag: char) -> Result<Option<Duration>, String> {
    let Some(v) = o.get(flag) else { return Ok(None) };
    match v.trim().parse::<f64>() {
        Ok(s) if s.is_finite() && (0.0..=1e9).contains(&s) => Ok(Some(Duration::from_secs_f64(s))),
        _ => Err(format!("-{flag}: not a number of seconds: {v}")),
    }
}

/// An exit status as words (`3`, `signal 9`) and as the client's exit status. A pane
/// closed before its command exited is 128 + SIGHUP, as new-pane -W has it.
fn exit_words(status: Option<i32>) -> (String, i32) {
    match status {
        Some(s) => match crate::server::exit_signal(s) {
            Some(sig) => (format!("signal {sig}"), 128 + sig),
            None => (s.to_string(), if (0..=255).contains(&s) { s } else { i32::from((s as u32 & 0xff) as u8).max(1) }),
        },
        None => ("signal 1".into(), 129),
    }
}

/// What `ai-run` sets `@ai_owner` to: the caller's pane, or [`OUTSIDE`] for a caller that
/// runs in no pane.
fn owner_name(caller: Option<PaneId>) -> String {
    caller.map_or_else(|| OUTSIDE.to_string(), |c| format!("%{c}"))
}

/// The `@ai_owner` of a pane made by `ai-run` run outside any pane (a script, an agent in
/// a terminal of its own): any caller outside a pane may control it, as one caller.
const OUTSIDE: &str = "outside";

/// Whether `pane` is dead with its remain-on-exit message written: the message's new
/// line at the foot of the screen scrolled the screen up a row (see
/// `Server::pane_exited_now`).
fn dead_message(srv: &Server, pane: PaneId) -> bool {
    srv.panes.get(&pane).is_some_and(|p| p.dead.is_some()) && !srv.opt_pane_str(pane, "remain-on-exit-format").is_empty()
}

/// Whether the caller may type into or close `pane`: it made the pane (`@ai_owner`),
/// or the user handed it over (`@ai_allow on`).
fn may_control(srv: &Server, caller: Option<PaneId>, pane: PaneId) -> Result<(), String> {
    let p = srv.panes.get(&pane).ok_or("no such pane")?;
    let owner = p.options.get("@ai_owner").unwrap_or("");
    let mine = owner == owner_name(caller);
    if mine || crate::options::is_on(p.options.get("@ai_allow").unwrap_or("")) {
        return Ok(());
    }
    Err(format!("pane %{pane} is not one this agent made with ai-run (the user can hand a pane over with: set -p -t %{pane} @ai_allow on)"))
}

/// Runs a command as the configuration would, with `pane` as the current pane, and its
/// output.
fn run(srv: &mut Server, pane: Option<PaneId>, argv: &[&str]) -> Result<String, String> {
    let mut ctx = Ctx { pane, ..Ctx::default() };
    srv.exec(argv.iter().map(|s| s.to_string()).collect(), &mut ctx)?;
    Ok(ctx.out.to_string())
}

/// Client side: whether a command of the list waits (`ai-wait`, `ai-run -w`), by any name
/// that resolves to it (see [`super::client_waits`]).
#[cfg_attr(not(unix), allow(dead_code))]
pub fn client_waits(cmds: &[Vec<String>]) -> bool {
    cmds.iter().any(|c| {
        let Some((name, args)) = c.split_first() else { return false };
        match crate::server::canonical_command(name) {
            Some("ai-wait") => true,
            Some(run @ "ai-run") => COMMANDS.iter().find(|c| c.0 == run).is_some_and(|c| crate::opts::getopt(args, c.2, c.3).is_ok_and(|o| o.has('w'))),
            _ => false,
        }
    })
}

/// `#{ai_state}` of a pane: `waiting` when its agent's session record or screen says it
/// waits for its user ([`waits`]); else `working` when they say it works ([`works`]),
/// also over an `@ai_state` of `working` or `idle` (a hook comes late or not at all);
/// else `@ai_state` when set (the agent's own hooks say it), else `done` for a dead pane,
/// else `idle`.
fn state(srv: &Server, pane: PaneId) -> Option<String> {
    let p = srv.panes.get(&pane)?;
    let hook = hook_state(p);
    Some(if waits(srv, p) {
        "waiting"
    } else if p.dead.is_none() && matches!(hook, None | Some("working" | "idle")) && works(srv, p) {
        "working"
    } else {
        hook.unwrap_or(if p.dead.is_some() { "done" } else { "idle" })
    }
    .into())
}

/// What the session records of `pane`'s Claude Code say (None: it has none that does).
fn recorded(srv: &Server, pane: PaneId) -> Option<Status> {
    srv.ext.agents.records.get(&pane)?.status()
}

/// What `p`'s screen showed, unless it was respawned since.
fn seen<'a>(srv: &'a Server, p: &crate::server::Pane) -> Option<&'a Screen> {
    srv.ext.agents.screens.get(&p.id).filter(|s| s.generation == p.generation)
}

/// Whether the agent in `p` works: Claude Code's session record says, and without one
/// (other agents) its screen does.
fn works(srv: &Server, p: &crate::server::Pane) -> bool {
    super::ai_sessions::pane_agent(srv, p.id).is_some() && recorded(srv, p.id).map_or_else(|| seen(srv, p).is_some_and(|s| s.works), |s| s == Status::Busy)
}

/// The `@ai_state` of `p`, unless unset or empty.
fn hook_state(p: &crate::server::Pane) -> Option<&str> {
    p.options.get("@ai_state").filter(|v| !v.is_empty())
}

/// Whether `p` waits for its user: its `@ai_state` says so, or its screen or session
/// record does and `@ai_state` does not say anything but `working` or `idle`.
fn waits(srv: &Server, p: &crate::server::Pane) -> bool {
    let asks = || p.dead.is_none() && (seen(srv, p).is_some_and(|s| s.asks) || recorded(srv, p.id) == Some(Status::Waiting));
    match hook_state(p) {
        Some("waiting") => true,
        None | Some("working" | "idle") => asks(),
        Some(_) => false,
    }
}

/// Keeps a [`Screen`] for each pane running an agent, and reads the screens that are due.
fn read_screens(srv: &mut Server, now: Instant) {
    let agent = |srv: &Server, pane: PaneId| super::ai_sessions::pane_agent(srv, pane).filter(|_| srv.panes.get(&pane).is_some_and(|p| p.dead.is_none()));
    let mut screens = std::mem::take(&mut srv.ext.agents.screens);
    let mut changed = false;
    // (an agent that has gone no longer waits or works: the status line shows it)
    screens.retain(|pane, s| {
        let stays = agent(srv, *pane).is_some();
        changed |= !stays && (s.asks || s.works);
        stays
    });
    for p in srv.panes.values().filter(|p| agent(srv, p.id).is_some()) {
        let unread = || Screen { generation: p.generation, asks: false, works: false, due: Some(now), read: None };
        let s = screens.entry(p.id).or_insert_with(unread);
        if s.generation != p.generation {
            *s = unread();
        }
    }
    for (&pane, s) in screens.iter_mut().filter(|(_, s)| s.due.is_some_and(|t| t <= now)) {
        let (Some(p), Some(name)) = (srv.panes.get(&pane), agent(srv, pane)) else { continue };
        // a frame being drawn: later
        if p.screen().synchronized_output() {
            s.due = Some(next_read(Some(now), now));
            continue;
        }
        let lines = trust::screen_lines(p.screen());
        let (asks, works) = (screen::waiting(name, &lines), screen::working(name, &lines));
        (s.due, s.read) = (None, Some(now));
        changed |= std::mem::replace(&mut s.asks, asks) != asks;
        changed |= std::mem::replace(&mut s.works, works) != works;
    }
    srv.ext.agents.screens = screens;
    // (the status line of any session shows them: window tabs, the ai module)
    if changed {
        srv.mark_all_dirty();
    }
}

/// Keeps the [`Records`] of each pane running Claude Code, and looks at them for a change
/// every [`RECORDS_EVERY`].
fn read_records(srv: &mut Server, now: Instant) {
    let mut records = std::mem::take(&mut srv.ext.agents.records);
    let mut changed = false;
    records.retain(|&pane, r| {
        let stays = !pane_records(srv, pane).is_empty() && srv.panes.get(&pane).is_some_and(|p| p.dead.is_none());
        changed |= !stays && r.status().is_some();
        stays
    });
    for p in srv.panes.values().filter(|p| p.dead.is_none()) {
        let paths = pane_records(srv, p.id);
        if !paths.is_empty() {
            records.entry(p.id).or_default().set(paths);
        }
    }
    if !records.is_empty() && srv.ext.agents.records_due.is_none_or(|t| t <= now) {
        for r in records.values_mut() {
            let was = r.status();
            r.read();
            changed |= r.status() != was;
        }
        srv.ext.agents.records_due = Some(now + RECORDS_EVERY);
    } else if records.is_empty() {
        srv.ext.agents.records_due = None;
    }
    srv.ext.agents.records = records;
    if changed {
        srv.mark_all_dirty();
    }
}

/// `#{ai_agent}` (as `#{pane_ai_agent}`) and `#{ai_state}` of a pane,
/// `#{window_ai_state}` of a window ([`window_state`]), where agents wait
/// (`#{ai_waiting_where}`, [`places`]), and the agents of the server counted by their
/// state: `#{ai_agents}`, `#{ai_working}`, `#{ai_waiting}`, `#{ai_idle}` (see
/// [`agent_panes`]).
pub fn format_var(srv: &Server, name: &str, wid: Option<WinId>, pane: Option<PaneId>) -> Option<String> {
    let count = |want: Option<&str>| agent_panes(srv).iter().filter(|(_, s)| want.is_none_or(|w| s == w)).count().to_string();
    match name {
        "ai_agent" => Some(pane.and_then(|p| super::ai_sessions::pane_agent(srv, p)).unwrap_or_default().to_string()),
        "ai_state" => Some(pane.and_then(|p| state(srv, p)).unwrap_or_default()),
        "ai_agents" => Some(count(None)),
        "ai_working" => Some(count(Some("working"))),
        "ai_waiting" => Some(count(Some("waiting"))),
        "ai_idle" => Some(count(Some("idle"))),
        "window_ai_state" => {
            let panes = wid.and_then(|w| srv.windows.get(&w)).map(|w| w.panes()).unwrap_or_default();
            let states: Vec<String> = panes.into_iter().filter(|p| is_agent(srv, *p)).filter_map(|p| state(srv, p)).collect();
            Some(window_state(states.iter().map(String::as_str)).to_string())
        }
        "ai_waiting_where" => Some(waiting_where(srv)),
        _ => None,
    }
}

/// Whether `pane` is a live pane of an agent: one was found in it, or the agent's hooks
/// set its `@ai_state`.
fn is_agent(srv: &Server, pane: PaneId) -> bool {
    srv.panes.get(&pane).is_some_and(|p| p.dead.is_none() && (super::ai_sessions::pane_agent(srv, pane).is_some() || hook_state(p).is_some()))
}

/// `#{window_ai_state}`, of the states of a window's agents: the most urgent, `waiting`
/// over `working` over `idle`; `done` and any other word a hook set count as `idle`
/// (nothing there asks for the user). Empty without agents.
fn window_state<'a>(states: impl IntoIterator<Item = &'a str>) -> &'static str {
    let mut all = "";
    for s in states {
        match s {
            "waiting" => return "waiting",
            "working" => all = "working",
            _ if all.is_empty() => all = "idle",
            _ => {}
        }
    }
    all
}

/// `#{ai_waiting_where}`: the windows with an agent that waits (see [`places`]).
fn waiting_where(srv: &Server) -> String {
    let waiting: HashSet<WinId> = agent_panes(srv).into_iter().filter(|(_, s)| s == "waiting").filter_map(|(p, _)| srv.window_of(p)).collect();
    let links = srv.sessions.values().flat_map(|s| s.links.iter().map(move |(i, w)| (s.id, s.name.as_str(), *i, *w)));
    places(links, &waiting)
}

/// `session:window-index` of each window of `waiting`, space separated, by session name
/// and index. A window in several sessions (a group's, or a linked one) is named once,
/// under the oldest of them (a group's first, not the sessions attached to it later) at
/// its first index there.
fn places<'a>(links: impl IntoIterator<Item = (SessId, &'a str, u32, WinId)>, waiting: &HashSet<WinId>) -> String {
    let mut first: HashMap<WinId, (SessId, u32, &str)> = HashMap::new();
    for (sid, name, idx, wid) in links {
        if !waiting.contains(&wid) {
            continue;
        }
        let at = first.entry(wid).or_insert((sid, idx, name));
        if (sid, idx) < (at.0, at.1) {
            *at = (sid, idx, name);
        }
    }
    let mut at: Vec<(&str, u32)> = first.into_values().map(|(_, idx, name)| (name, idx)).collect();
    at.sort_unstable();
    at.iter().map(|(name, idx)| format!("{name}:{idx}")).collect::<Vec<_>>().join(" ")
}

/// The live panes of agents ([`is_agent`]), each with its `#{ai_state}`, in session,
/// window and pane order (a window linked into several sessions once).
fn agent_panes(srv: &Server) -> Vec<(PaneId, String)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for s in srv.sessions.values() {
        for wid in s.links.values() {
            let Some(w) = srv.windows.get(wid) else { continue };
            for pane in w.panes() {
                if is_agent(srv, pane) && seen.insert(pane) {
                    out.push((pane, state(srv, pane).unwrap_or_default()));
                }
            }
        }
    }
    out
}

/// The pane `ai-next` goes to from `current`: the next agent after it (in
/// [`agent_panes`] order, round to the start) that waits, else the next that is idle.
fn next_agent(panes: &[(PaneId, String)], current: Option<PaneId>) -> Option<PaneId> {
    let start = current.and_then(|c| panes.iter().position(|(p, _)| *p == c)).map_or(0, |i| i + 1);
    let after = |want: &str| (0..panes.len()).map(|k| &panes[(start + k) % panes.len()]).find(|(_, s)| s == want).map(|(p, _)| *p);
    after("waiting").or_else(|| after("idle"))
}

/// The key ai-next is bound to in the prefix table (set before the configuration, which
/// can bind the key to something else or unbind it).
pub const NEXT_KEY: &str = "a";

/// Before the configuration: binds [`NEXT_KEY`] to `ai-next`, as a default binding.
pub fn before_config(srv: &mut Server) {
    srv.bindings.entry("prefix".into()).or_default().insert(NEXT_KEY.into(), crate::server::Binding {
        cmd: "ai-next".into(),
        repeat: false,
        note: "Go to an AI agent that waits for you, or else one that is idle".into(),
    });
}

// ---- waiting -------------------------------------------------------------------------------

/// Sets up a wait for the queue of the command running now; the command returns the
/// marker this gives.
fn wait_for(srv: &mut Server, pane: PaneId, what: What, timeout: Option<Duration>) -> String {
    let generation = srv.panes.get(&pane).map_or(0, |p| p.generation);
    let now = Instant::now();
    let st = &mut srv.ext.agents;
    st.next_token += 1;
    let token = st.next_token;
    st.setup.push(Wait { token, pane, generation, what, started: now, deadline: timeout.map(|t| now + t), queue: None });
    format!("\0ext-wait\0{token}")
}

/// `run_queue` hands over the queue of a command that waits; None when it is kept.
pub fn park(srv: &mut Server, token: &str, q: Queue) -> Option<Queue> {
    let st = &mut srv.ext.agents;
    let i = st.setup.iter().position(|w| token.parse() == Ok(w.token))?;
    let mut w = st.setup.swap_remove(i);
    // (a wait set up for a command run some other way never gets a queue)
    st.setup.clear();
    w.queue = Some(q);
    st.waits.push(w);
    None
}

/// Ends wait `i` of the list: the queue to continue (with the output), or None (it was
/// finished with an error).
fn finish(srv: &mut Server, i: usize, outcome: Outcome) -> Option<Queue> {
    let w = srv.ext.agents.waits.remove(i);
    let mut q = w.queue?;
    match outcome {
        Outcome::Out(text, status) => {
            q.ctx.out.push_str(&text);
            if status != 0 {
                q.ctx.retval = status;
            }
            if let What::Run { keep: false } = w.what {
                q.cmds.push_front(vec![CLOSE.clone(), w.pane.to_string(), w.generation.to_string()]);
                q.soft += 1;
            }
            Some(q)
        }
        Outcome::Fail(e) => {
            srv.finish_queue(q, Some(e));
            None
        }
    }
}

/// `ai-run -w`'s output: the pane's text and its exit status.
fn run_output(srv: &Server, pane: PaneId, status: Option<i32>) -> Outcome {
    let (words, code) = exit_words(status);
    let mut out = String::new();
    if let Some(p) = srv.panes.get(&pane) {
        let l = text::lines(p.screen());
        out = l.text(l.first, l.end(), None);
    }
    out.push_str(&format!("[exit {words}]\n"));
    Outcome::Out(out, code)
}

/// When `w` ends by the clock: its timeout, or `-i` seconds after the pane's last output
/// (or the start of the wait). Now when the pane it waits for has gone, or the client
/// whose queue it holds (what [`check`] and [`tick`] end at once).
fn wait_deadline(srv: &Server, w: &Wait, now: Instant) -> Option<Instant> {
    if w.queue.as_ref().is_some_and(|q| client_of(q).is_none_or(|c| !srv.clients.contains_key(&c))) {
        return Some(now);
    }
    let Some(p) = srv.panes.get(&w.pane).filter(|p| p.generation == w.generation) else { return Some(now) };
    let idle = match &w.what {
        // (a time too far off to be told apart from no time)
        What::Wait { idle: Some(idle), .. } => w.started.max(p.last_output).checked_add(*idle),
        _ => None,
    };
    [w.deadline, idle].into_iter().flatten().min()
}

/// When [`tick`] next has work to do: the first wait to end by the clock, a screen to
/// read ([`read_screens`]), a look at the session records ([`read_records`]), or now when a
/// pane's `@ai_state` has become or stopped being `waiting` since the last look (its
/// bell rings in [`tick`], whatever set the option, even a command run after this turn's
/// tick).
pub fn deadline(srv: &Server) -> Option<Instant> {
    let now = Instant::now();
    if waiting_changed(srv) {
        return Some(now);
    }
    let reads = srv.ext.agents.screens.values().filter_map(|s| s.due).chain(srv.ext.agents.records_due);
    srv.ext.agents.waits.iter().filter_map(|w| wait_deadline(srv, w, now)).chain(reads).min()
}

/// Whether wait `w` is over now, looking at the pane's text (`output`) or the clock.
fn check(srv: &mut Server, i: usize, output: bool, clock: bool) -> Option<Outcome> {
    let now = Instant::now();
    let w = &mut srv.ext.agents.waits[i];
    let Some(p) = srv.panes.get(&w.pane).filter(|p| p.generation == w.generation) else {
        // closed without an exit seen (kill-pane): as new-pane -W, 128 + SIGHUP
        return Some(match w.what {
            What::Run { .. } => Outcome::Out("[exit signal 1]\n".into(), 129),
            What::Wait { .. } => Outcome::Out("exited signal 1\n".into(), 0),
        });
    };
    if let What::Wait { re, idle, seen } = &mut w.what {
        if output && let Some(re) = re && let Some(line) = text::find(p.screen(), re, seen) {
            return Some(Outcome::Out(format!("match: {line}\n"), 0));
        }
        if clock && let Some(idle) = idle && now.duration_since(w.started.max(p.last_output)) >= *idle {
            return Some(Outcome::Out("idle\n".into(), 0));
        }
    }
    if clock && w.deadline.is_some_and(|d| now >= d) {
        return Some(Outcome::Fail("timeout".into()));
    }
    None
}

/// Checks the waits (on `pane` only, if given) and ends those that are over. Whether
/// one was finished with an error (a timeout).
fn check_all(srv: &mut Server, pane: Option<PaneId>, output: bool, clock: bool) -> bool {
    let mut failed = false;
    let mut i = 0;
    while i < srv.ext.agents.waits.len() {
        if pane.is_some_and(|p| srv.ext.agents.waits[i].pane != p) {
            i += 1;
            continue;
        }
        match check(srv, i, output, clock) {
            Some(outcome) => match finish(srv, i, outcome) {
                Some(q) => srv.ev.pending.push_back(q),
                None => failed = true,
            },
            None => i += 1,
        }
    }
    failed
}

/// Output was parsed into `pane`.
pub fn pane_output(srv: &mut Server, pane: PaneId) {
    if let Some(s) = srv.ext.agents.screens.get_mut(&pane).filter(|s| s.due.is_none()) {
        s.due = Some(next_read(s.read, Instant::now()));
    }
    if srv.ext.agents.waits.iter().any(|w| w.pane == pane && matches!(&w.what, What::Wait { re: Some(_), .. })) {
        // (only a match ends a wait here: nothing fails)
        check_all(srv, Some(pane), true, false);
    }
}

/// `pane`'s command exited (the pane is still as it was): the queues of the waits that
/// ended, for the core to continue once it has handled the pane (so its pane-died hook
/// sees the pane before `ai-run -w` closes it).
pub fn pane_exited(srv: &mut Server, pane: PaneId, status: Option<i32>) -> Vec<Queue> {
    let mut done = Vec::new();
    let mut i = 0;
    while i < srv.ext.agents.waits.len() {
        let w = &srv.ext.agents.waits[i];
        if w.pane != pane || srv.panes.get(&pane).is_none_or(|p| p.generation != w.generation) {
            i += 1;
            continue;
        }
        let outcome = if matches!(w.what, What::Run { .. }) {
            run_output(srv, pane, status)
        } else {
            // what it printed last may match
            check(srv, i, true, false).unwrap_or_else(|| Outcome::Out(format!("exited {}\n", exit_words(status).0), 0))
        };
        done.extend(finish(srv, i, outcome));
    }
    done
}

/// Whether a wait holds a queue that `own` picks (the client's queue waits).
pub fn holds_queue(srv: &Server, own: &dyn Fn(&Queue) -> bool) -> bool {
    srv.ext.agents.waits.iter().any(|w| w.queue.as_ref().is_some_and(own))
}

/// A client has gone: its waits go (the rest of their command lists does not run).
pub fn client_lost(srv: &mut Server, cid: ClientId) {
    srv.ext.agents.waits.retain(|w| w.queue.as_ref().is_none_or(|q| client_of(q) != Some(cid)));
}

/// The server is going: every wait fails, so its client exits with an error (not as if
/// the command had succeeded, as the reply the server sends its clients at the end says).
pub fn server_exiting(srv: &mut Server) {
    for w in std::mem::take(&mut srv.ext.agents.waits) {
        if let Some(q) = w.queue {
            srv.finish_queue(q, Some("server exited".into()));
        }
    }
}

/// The client whose queue `q` is.
fn client_of(q: &Queue) -> Option<ClientId> {
    q.ctx.reply.or(q.ctx.client)
}

/// Each time round the server loop (it wakes for [`deadline`]): idle times and timeouts,
/// waits whose client has gone (dropped, as wait-for drops them; [`client_lost`] drops
/// them at once, this is a safety net), read positions of panes that have gone, and the
/// bell for panes that started waiting.
pub fn tick(srv: &mut Server) {
    let clients = &srv.clients;
    srv.ext.agents.waits.retain(|w| w.queue.as_ref().is_none_or(|q| client_of(q).is_some_and(|c| clients.contains_key(&c))));
    let now = Instant::now();
    if srv.ext.agents.waits.iter().any(|w| wait_deadline(srv, w, now).is_some_and(|d| d <= now)) {
        // a wait that failed (timeout) lets its client's later items go: they run now, as
        // they do when a queue ends in run_queue; with queues pending (one may be a wait's
        // that continues, which they must follow) run_queue runs them after those
        if check_all(srv, None, false, true) && srv.ev.pending.is_empty() {
            srv.drain_clients();
        }
    }
    let live = |srv: &Server, p: &PaneId| srv.panes.contains_key(p);
    let stale: Vec<(Option<PaneId>, PaneId)> = srv.ext.agents.cursors.keys().filter(|(r, p)| !live(srv, p) || r.is_some_and(|r| !live(srv, &r))).copied().collect();
    for k in stale {
        srv.ext.agents.cursors.remove(&k);
    }
    read_screens(srv, now);
    read_records(srv, now);
    if waiting_changed(srv) {
        ring_waiting(srv);
    }
}

/// Whether the panes that wait ([`waits`]) are not those of the last look
/// ([`ring_waiting`]), without making the set.
fn waiting_changed(srv: &Server) -> bool {
    let last = &srv.ext.agents.waiting;
    let mut n = 0;
    for p in srv.panes.values().filter(|p| waits(srv, p)) {
        if !last.contains(&(p.id, p.generation)) {
            return true;
        }
        n += 1;
    }
    n != last.len()
}

/// Panes that started waiting ([`waits`]) since the last look: a bell in their window,
/// through tmux's alerts (monitor-bell, bell-action, visual-bell, the window's bell flag
/// and style).
fn ring_waiting(srv: &mut Server) {
    let now: HashSet<(PaneId, u32)> = srv.panes.values().filter(|p| waits(srv, p)).map(|p| (p.id, p.generation)).collect();
    let new: Vec<PaneId> = now.difference(&srv.ext.agents.waiting).map(|(p, _)| *p).collect();
    srv.ext.agents.waiting = now;
    for pane in new {
        if let Some(wid) = srv.window_of(pane) {
            bell(srv, wid);
        }
    }
}

/// A bell in window `wid`, as a BEL in one of its panes would ring it.
fn bell(srv: &mut Server, wid: WinId) {
    if let Some(w) = srv.windows.get_mut(&wid) {
        w.alerts |= crate::server::ALERT_BELL;
    }
    if srv.opt_window_on(Some(wid), "monitor-bell") {
        srv.alerts_callback(wid);
    }
    srv.mark_window_dirty(wid);
}

/// The item [`finish`] adds after `ai-run -w`'s output: closes the pane, if it is still
/// the one that ran (and its command has exited). True when `cmd` was it.
pub fn queue_item(srv: &mut Server, cmd: &[String]) -> bool {
    if cmd.first() != Some(&*CLOSE) {
        return false;
    }
    let pane: Option<PaneId> = cmd.get(1).and_then(|p| p.parse().ok());
    let generation: Option<u32> = cmd.get(2).and_then(|g| g.parse().ok());
    if let Some(pane) = pane.filter(|p| srv.panes.get(p).is_some_and(|p| Some(p.generation) == generation && p.dead.is_some())) {
        let _ = run(srv, None, &["kill-pane", "-t", &format!("%{pane}")]);
        // the events of the pane closed (window-layout-changed, a window or session gone)
        // now, as a command's after it (groups synchronized): this item is no command the
        // queue checks after, and the server loop may sleep until its next event
        srv.sync_groups();
        srv.detect_changes(None);
    }
    true
}

// ---- commands ------------------------------------------------------------------------------

pub fn command(srv: &mut Server, name: &str, o: &Opts, ctx: &mut Ctx) -> Option<Result<Flow, String>> {
    Some(match name {
        "ai-help" => {
            ctx.out.push_str(HELP);
            Ok(Flow::Next)
        }
        "ai-run" => cmd_run(srv, o, ctx),
        "ai-wait" => cmd_wait(srv, o, ctx),
        "ai-read" => cmd_read(srv, o, ctx),
        "ai-next" => (|| {
            let current = srv.resolve_pane(ctx, None).ok().and_then(|t| t.pane);
            let pane = next_agent(&agent_panes(srv), current).ok_or("ai-next: no agent waits for you or is idle")?;
            if o.has('p') {
                ctx.out.push_str(&format!("%{pane}\n"));
                return Ok(Flow::Next);
            }
            srv.exec(vec!["switch-client".into(), "-t".into(), format!("%{pane}")], ctx)
        })(),
        "ai-ls" => {
            ctx.out.push_str(&if o.has('j') { ls_json(srv) } else { ls_text(srv) });
            Ok(Flow::Next)
        }
        "ai-send" => (|| {
            let pane = target(srv, ctx, o)?;
            may_control(srv, caller(srv, ctx), pane)?;
            let t = format!("%{pane}");
            let mut argv = vec!["send-keys", "-t", t.as_str()];
            if o.has('l') {
                argv.push("-l");
            }
            argv.push("--");
            argv.extend(o.rest.iter().map(String::as_str));
            run(srv, None, &argv).map(|_| Flow::Next)
        })(),
        "ai-kill" => (|| {
            let pane = target(srv, ctx, o)?;
            may_control(srv, caller(srv, ctx), pane)?;
            run(srv, None, &["kill-pane", "-t", &format!("%{pane}")])?;
            Ok(Flow::Next)
        })(),
        _ => return None,
    })
}

/// What a pane made by `ai-run` is called: its -n name, else its command (shortened).
fn label(o: &Opts) -> String {
    let text = o.get('n').map_or_else(|| o.rest.join(" "), str::to_string);
    let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if text.chars().count() > 40 { format!("{}...", text.chars().take(37).collect::<String>()) } else { text }
}

/// `ai-run`: a new pane next to the caller (split from its window: the caller's newest
/// pane made by ai-run there, else the caller's own pane; side by side when that pane is
/// wide), or a new window with -W (or when there is no room for a pane).
fn cmd_run(srv: &mut Server, o: &Opts, ctx: &mut Ctx) -> Result<Flow, String> {
    let wait = o.has('w');
    if o.get('T').is_some() && !wait {
        return Err("ai-run: -T needs -w".into());
    }
    let timeout = seconds(o, 'T')?;
    if wait && !able(srv, ctx) {
        return Err("ai-run: not able to wait".into());
    }
    let caller = caller(srv, ctx);
    let title = format!("\u{1f916} {}", label(o));
    let esc = |s: &str| s.replace('#', "##");
    // -c relative to where ai-run was run (as split-window's -c is to its client's
    // directory: the commands below run without that client)
    let cwd = client_cwd(srv, ctx);
    let dir = match o.get('c') {
        Some(c) if !c.is_empty() && !c.starts_with('~') && !std::path::Path::new(c).is_absolute() => {
            Some(cwd.map_or_else(|| c.to_string(), |w| std::path::Path::new(&w).join(c).to_string_lossy().into_owned()))
        }
        Some(c) => Some(c.to_string()),
        None => cwd,
    }
    .map(|d| esc(&d));
    let mut tail: Vec<&str> = Vec::new();
    if let Some(d) = &dir {
        tail.extend(["-c", d.as_str()]);
    }
    tail.push("--");
    tail.extend(o.rest.iter().map(String::as_str));
    let new_window = |srv: &mut Server| -> Result<String, String> {
        let name = esc(&title);
        let mut argv = vec!["new-window", "-d", "-P", "-F", "#{pane_id}", "-n", name.as_str()];
        argv.extend(&tail);
        run(srv, caller.or(ctx.pane), &argv)
    };
    let out = if o.has('W') {
        new_window(srv)?
    } else {
        // the pane to split
        let base = caller.or_else(|| srv.current(ctx).pane);
        let owned = |srv: &Server, p: PaneId| caller.is_some_and(|c| srv.panes.get(&p).is_some_and(|p| p.options.get("@ai_owner") == Some(format!("%{c}").as_str())));
        let split = base.and_then(|b| {
            let wid = srv.window_of(b)?;
            let newest = srv.windows.get(&wid)?.panes().into_iter().filter(|p| owned(srv, *p)).max();
            Some(newest.unwrap_or(b))
        });
        let (cols, rows) = split.and_then(|p| srv.panes.get(&p)).map_or((80, 24), |p| p.size);
        let dir_flag = if cols >= 120 && u32::from(cols) * 2 >= u32::from(rows) * 5 { "-h" } else { "-v" };
        let t = split.map(|p| format!("%{p}"));
        let mut argv = vec!["split-window", "-d", dir_flag, "-P", "-F", "#{pane_id}"];
        if let Some(t) = &t {
            argv.extend(["-t", t.as_str()]);
        }
        argv.extend(&tail);
        match run(srv, base, &argv) {
            Ok(out) => out,
            Err(e) if e.contains("no space") => new_window(srv)?,
            Err(e) => return Err(e),
        }
    };
    let pane: PaneId = out.trim().strip_prefix('%').and_then(|p| p.parse().ok()).ok_or("ai-run: no pane made")?;
    let Some(p) = srv.panes.get_mut(&pane) else { return Err("ai-run: no pane made".into()) };
    p.options.set("@ai_owner", owner_name(caller));
    // the title says it is an agent's pane; the program in it cannot change it
    p.title = title;
    p.options.set("allow-set-title", "off".into());
    if wait {
        p.options.set("remain-on-exit", "on".into());
    }
    if let Some(wid) = srv.window_of(pane) {
        srv.mark_window_dirty(wid);
    }
    ctx.out.push_str(&format!("%{pane}\n"));
    if !wait {
        return Ok(Flow::Next);
    }
    if timeout == Some(Duration::ZERO) {
        return Err("timeout".into());
    }
    Err(wait_for(srv, pane, What::Run { keep: o.has('k') }, timeout))
}

/// `ai-wait`: until a line matches -p, the pane has no output for -i seconds, or its
/// command exits.
fn cmd_wait(srv: &mut Server, o: &Opts, ctx: &mut Ctx) -> Result<Flow, String> {
    let pane = target(srv, ctx, o)?;
    let re = o.get('p').map(|p| fancy_regex::Regex::new(p).map_err(|e| format!("ai-wait: bad regex: {e}"))).transpose()?;
    let idle = seconds(o, 'i')?;
    let timeout = seconds(o, 'T')?;
    let message = dead_message(srv, pane);
    let p = srv.panes.get(&pane).ok_or("no such pane")?;
    let mut seen = if message { text::Seen::back(p.screen(), 1) } else { text::Seen::now(p.screen()) };
    // what the screen shows now counts (it may have come before the wait)
    if let Some(re) = &re && let Some(line) = text::find(p.screen(), re, &mut seen) {
        ctx.out.push_str(&format!("match: {line}\n"));
        return Ok(Flow::Next);
    }
    if let Some((status, _)) = p.dead {
        ctx.out.push_str(&format!("exited {}\n", exit_words(status).0));
        return Ok(Flow::Next);
    }
    if timeout == Some(Duration::ZERO) {
        return Err("timeout".into());
    }
    if !able(srv, ctx) {
        return Err("ai-wait: not able to wait".into());
    }
    Err(wait_for(srv, pane, What::Wait { re, idle, seen }, timeout))
}

/// `ai-read`: the pane's text (history and screen), or with -s what was output since
/// this caller last read it.
fn cmd_read(srv: &mut Server, o: &Opts, ctx: &mut Ctx) -> Result<Flow, String> {
    let pane = target(srv, ctx, o)?;
    let last = match o.get('S') {
        Some(n) => Some(n.trim().parse::<usize>().ok().filter(|n| *n > 0).ok_or_else(|| format!("-S: not a number of lines: {n}"))?),
        None => None,
    };
    let reader = caller(srv, ctx);
    let p = srv.panes.get(&pane).ok_or("no such pane")?;
    let generation = p.generation;
    let mut l = text::lines(p.screen());
    if dead_message(srv, pane) {
        l.close_gap_before_last();
    }
    let end = l.end();
    if !o.has('s') {
        ctx.out.push_str(&l.text(l.first, end, last));
        return Ok(Flow::Next);
    }
    // the alternate screen (a full-screen program) has no lines of its own to follow:
    // its screen, whole (not the normal screen's history under it)
    if p.screen().alternate_screen() {
        ctx.out.push_str(&l.text(l.screen_top, end, last));
        return Ok(Flow::Next);
    }
    let saved = srv.ext.agents.cursors.get(&(reader, pane)).filter(|r| r.generation == generation);
    let mut from = saved.map_or(l.first, |r| r.next);
    if let Some(r) = saved {
        // a line read before that is different now grew (the line the cursor was on)
        // or was redrawn (a progress display going back up, a clear): read again from
        // there
        let changed = r.shown.iter().enumerate().map(|(k, old)| (r.shown_from + k as u64, old)).filter(|(n, _)| *n >= l.first).find(|(n, old)| {
            let now = l.lines.get((n - l.first) as usize).map_or("", String::as_str);
            now != old.as_str()
        });
        if let Some((n, _)) = changed {
            from = from.min(n);
        }
    }
    if from < l.first {
        ctx.out.push_str(&format!("[... {} lines dropped]\n", l.first - from));
        from = l.first;
    }
    ctx.out.push_str(&l.text(from, end, last));
    let next = end.max(from);
    let shown_from = l.screen_top.min(next);
    let at = |n: u64| ((n - l.first) as usize).min(l.lines.len());
    let shown = l.lines[at(shown_from)..at(next)].to_vec();
    srv.ext.agents.cursors.insert((reader, pane), ReadPos { generation, next, shown_from, shown });
    Ok(Flow::Next)
}

/// One pane for `ai-ls`.
struct Row {
    pane: PaneId,
    target: String,
    session: String,
    window: u32,
    index: usize,
    command: String,
    cwd: String,
    title: String,
    dead: Option<Option<i32>>,
    owner: String,
    allow: bool,
    agent: &'static str,
    state: String,
}

/// Every pane in a window, in session, window and pane order (a window linked into
/// several sessions once, under the first).
fn rows(srv: &Server) -> Vec<Row> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for s in srv.sessions.values() {
        for (idx, wid) in &s.links {
            let Some(w) = srv.windows.get(wid) else { continue };
            let base = srv.opt_window_num(Some(*wid), "pane-base-index").max(0) as usize;
            for (i, pane) in w.panes().into_iter().enumerate() {
                if !seen.insert(pane) {
                    continue;
                }
                let Some(p) = srv.panes.get(&pane) else { continue };
                out.push(Row {
                    pane,
                    target: format!("{}:{idx}.{}", s.name, i + base),
                    session: s.name.clone(),
                    window: *idx,
                    index: i + base,
                    command: srv.expand_for_pane(pane, "#{pane_current_command}"),
                    cwd: srv.expand_for_pane(pane, "#{pane_current_path}"),
                    title: p.title.clone(),
                    dead: p.dead.map(|d| d.0),
                    owner: p.options.get("@ai_owner").unwrap_or("").to_string(),
                    allow: crate::options::is_on(p.options.get("@ai_allow").unwrap_or("")),
                    agent: super::ai_sessions::pane_agent(srv, pane).unwrap_or(""),
                    state: state(srv, pane).unwrap_or_default(),
                });
            }
        }
    }
    out
}

/// `ai-ls`: a header, then a line per pane, tab separated (the directory last).
fn ls_text(srv: &Server) -> String {
    let dash = |s: &str| if s.is_empty() { "-".to_string() } else { s.to_string() };
    let mut out = String::from("PANE\tTARGET\tSTATUS\tOWNER\tAGENT\tSTATE\tCOMMAND\tCWD\n");
    for r in rows(srv) {
        let status = match r.dead {
            None => "alive".to_string(),
            Some(s) => format!("dead:{}", exit_words(s).0.replace(' ', "-")),
        };
        let owner = if r.allow { format!("{}+allow", dash(&r.owner)) } else { dash(&r.owner) };
        out.push_str(&format!("%{}\t{}\t{status}\t{owner}\t{}\t{}\t{}\t{}\n", r.pane, r.target, dash(r.agent), r.state, dash(&r.command), r.cwd));
    }
    out
}

/// `ai-ls -j`: a JSON array, an object per pane, always with the same keys.
fn ls_json(srv: &Server) -> String {
    let js = super::ai_sessions::json_string;
    let rows: Vec<String> = rows(srv)
        .into_iter()
        .map(|r| {
            let (status, signal) = match r.dead {
                Some(Some(s)) => match crate::server::exit_signal(s) {
                    Some(sig) => ("null".to_string(), sig.to_string()),
                    None => (s.to_string(), "null".to_string()),
                },
                Some(None) => ("null".into(), "1".into()),
                None => ("null".into(), "null".into()),
            };
            format!(
                "{{\"pane\":{},\"target\":{},\"session\":{},\"window\":{},\"index\":{},\"command\":{},\"cwd\":{},\"title\":{},\"alive\":{},\"exit_status\":{status},\"exit_signal\":{signal},\"owner\":{},\"allow\":{},\"agent\":{},\"state\":{}}}",
                js(&format!("%{}", r.pane)),
                js(&r.target),
                js(&r.session),
                r.window,
                r.index,
                js(&r.command),
                js(&r.cwd),
                js(&r.title),
                r.dead.is_none(),
                js(&r.owner),
                r.allow,
                js(r.agent),
                js(&r.state),
            )
        })
        .collect();
    if rows.is_empty() { "[]\n".into() } else { format!("[\n{}\n]\n", rows.join(",\n")) }
}

/// `ai-help`.
const HELP: &str = "\
pwsh-tmux commands for AI agents (ext-ai-agents). Run them from inside a pane: the
pane you run them from ($PWSH_TMUX_PANE) is \"the caller\". Times are seconds
(decimals allowed); waits are checked on output, on exit and when -i or -T is up.

ai-run [-kWw] [-c dir] [-n name] [-T secs] command [arg ...]
    Runs the command in a new pane next to the caller (a new window with -W, or when
    there is no room) and prints its id (%N). The pane is the caller's: its title is
    \"\u{1f916} name\" and it has @ai_owner set to the caller (\"outside\" when run
    outside any pane: any such caller may then control it). -c sets the directory
    (default, and the base of a relative -c: the directory you run ai-run in).
    -w  waits for the command to exit, then prints its output (history and screen,
        no colours, wrapped lines joined) and a last line \"[exit N]\" or
        \"[exit signal S]\"; exits with N (128+S) when that is not 0 (an N outside
        0-255, a Windows status: its low byte, or 1). The pane is closed after,
        unless -k.
    -T  with -w: gives up after this long with the error \"timeout\" (the pane is left
        running; its id was printed first).

ai-wait -t pane [-p regex] [-i secs] [-T secs]
    Returns as soon as one of these is true and prints which:
      match: <line>      a line matches the regex (Rust/fancy-regex syntax). Lines
                         looked at: everything on the screen when the wait starts and
                         after, and every line that scrolls off it while waiting.
                         Older history is not looked at (nor a line that more than
                         history-limit lines push out within one read of output).
      idle               no output for -i seconds (counted from the start of the wait
                         at the earliest)
      exited N           the pane's command exited (\"exited signal S\" if a signal
                         ended it or the pane was closed)
    With neither -p nor -i it waits for the exit. -T: error \"timeout\" (exit 1).
    If the server exits meanwhile: error \"server exited\". Ended by SIGTERM or
    SIGHUP (a time limit of your own), it and ai-run -w exit 143 or 129, not 0.

ai-read -t pane [-s] [-S lines]
    Prints the pane's text: history and screen, no colours, wrapped lines joined,
    blank lines at the end left out. -S N: only the last N lines.
    -s  only what is new since this caller last read this pane with -s: new lines,
        and a line read before that has changed since (a line that grew, a
        progress display redrawn in place) with the lines after it. If lines were
        dropped from the history in between, the first line says
        \"[... N lines dropped]\". A full-screen program's screen (alternate screen)
        is printed whole.

ai-ls [-j]
    Every pane: id, session:window.pane, alive or dead (and how it ended), owner
    (@ai_owner, +allow with @ai_allow on), agent (claude, claude-rc, codex, agy), #{ai_state},
    command and directory, tab separated. -j: a JSON array with the keys pane,
    target, session, window, index, command, cwd, title, alive, exit_status,
    exit_signal, owner, allow, agent, state.

ai-next [-p]
    Goes to an agent that waits for you (#{ai_state} waiting), else to one that is
    idle (its turn ended: it may have asked something in its reply), the next one
    after the current pane, round to the first. -p prints its id instead. Bound to
    prefix a.

ai-send -t pane [-l] key ...
    send-keys to a pane: only one of the caller's own panes (made by its ai-run), or
    one the user handed over with `set -p -t <pane> @ai_allow on`. -l sends the keys
    as text. Example: ai-send -t %7 'npm test' Enter
ai-kill -t pane
    Closes a pane, with the same rule as ai-send.

ai-help
    This text.

#{ai_state}, the first of these: waiting when the screen of the agent in the pane
shows a permission prompt, a question with choices or the like, or Claude Code's
session record says it waits; working when the record says busy (Claude Code) or the
screen shows the agent's working line (codex, agy, a Claude Code with no record)
(both also over an @ai_state of working or idle; no hook is needed); the pane's
@ai_state if set (an agent's hooks set it: working, waiting, idle, ...); done (the
pane is dead) or idle. When a pane starts waiting its window rings the bell once. #{ai_agent}: claude, claude-rc, codex, agy or empty. #{ai_agents},
#{ai_working}, #{ai_waiting}, #{ai_idle}: how many agents there are, and in each state.
#{window_ai_state}: the most urgent state of a window's agents, waiting, working or idle
(empty without one). #{ai_waiting_where}: the windows where agents wait, as
session:window.

The owner rule only stops an agent from typing into the user's panes by mistake; it is
not a security boundary (the agent runs as the same user).
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_tables_agree() {
        for ((c, a), u) in COMMANDS.iter().zip(ARG_COUNTS).zip(USAGE) {
            assert!(c.0.starts_with("ai-") && c.1.is_empty());
            assert_eq!((c.0, c.0), (a.0, u.0));
        }
        let mut names: Vec<&str> = COMMANDS.iter().map(|c| c.0).collect();
        names.sort_unstable();
        assert_eq!(names, COMMANDS.iter().map(|c| c.0).collect::<Vec<_>>());
    }

    #[test]
    fn clients_that_wait_are_known_by_their_commands() {
        let waits = |argv: &[&str]| client_waits(&crate::cmdparse::split_commands(&argv.iter().map(|a| a.to_string()).collect::<Vec<_>>()));
        assert!(waits(&["ai-wait", "-t", "%1"]));
        assert!(waits(&["ai-wa", "-t", "%1"]));
        assert!(waits(&["ai-run", "-w", "make"]));
        assert!(waits(&["ai-run", "-kw", "-n", "build", "make"]));
        assert!(waits(&["display", "-p", "x", ";", "ai-run", "-Ww", "make"]));
        assert!(!waits(&["ai-run", "make", "-w"]));
        assert!(!waits(&["ai-run", "-n", "-w", "make"]));
        assert!(!waits(&["ai-read", "-t", "%1"]));
        assert!(!waits(&["wait-for", "x"]));
        assert!(!waits(&[]));
    }

    #[test]
    fn next_agent_waits_first_then_idle_round_from_the_current() {
        let panes = |v: &[(PaneId, &str)]| v.iter().map(|(p, s)| (*p, s.to_string())).collect::<Vec<_>>();
        let list = panes(&[(1, "idle"), (2, "waiting"), (3, "working"), (4, "waiting"), (5, "idle")]);
        assert_eq!(next_agent(&list, None), Some(2));
        assert_eq!(next_agent(&list, Some(2)), Some(4));
        assert_eq!(next_agent(&list, Some(4)), Some(2));
        // a current pane that is no agent's: from the start
        assert_eq!(next_agent(&list, Some(9)), Some(2));
        let list = panes(&[(1, "idle"), (3, "working"), (5, "idle")]);
        assert_eq!(next_agent(&list, Some(1)), Some(5));
        assert_eq!(next_agent(&list, Some(5)), Some(1));
        // the only one: the current pane itself
        assert_eq!(next_agent(&panes(&[(1, "waiting")]), Some(1)), Some(1));
        assert_eq!(next_agent(&panes(&[(3, "working"), (4, "done")]), None), None);
        assert_eq!(next_agent(&[], None), None);
    }

    #[test]
    fn a_window_shows_the_most_urgent_state_of_its_agents() {
        assert_eq!(window_state([]), "");
        assert_eq!(window_state(["idle"]), "idle");
        assert_eq!(window_state(["done"]), "idle");
        assert_eq!(window_state(["other", "working", "idle"]), "working");
        assert_eq!(window_state(["working", "waiting", "idle"]), "waiting");
        assert_eq!(window_state(["waiting", "working"]), "waiting");
    }

    #[test]
    fn waiting_windows_are_named_once_by_session_and_index() {
        // session 1 "main" and its group's later sessions 3 "a-tab" and 4; session 2
        // "bg", with window 10 linked into it too
        let links = [(3, "a-tab", 1, 10), (3, "a-tab", 2, 11), (1, "main", 1, 10), (1, "main", 2, 11), (1, "main", 10, 12), (4, "z", 2, 11), (2, "bg", 0, 10), (2, "bg", 1, 20), (2, "bg", 5, 20)];
        let w = |ids: &[WinId]| places(links, &ids.iter().copied().collect());
        assert_eq!(w(&[]), "");
        assert_eq!(w(&[11]), "main:2");
        assert_eq!(w(&[10]), "main:1");
        assert_eq!(w(&[12, 20, 11, 10]), "bg:1 main:1 main:2 main:10");
    }

    #[test]
    fn exit_statuses_in_words() {
        assert_eq!(exit_words(Some(0)), ("0".into(), 0));
        assert_eq!(exit_words(Some(3)), ("3".into(), 3));
        assert_eq!(exit_words(None), ("signal 1".into(), 129));
        if cfg!(unix) {
            assert_eq!(exit_words(Some(-9)), ("signal 9".into(), 137));
        } else {
            // a Windows status over 255 (0xC000013A): its low byte
            assert_eq!(exit_words(Some(0xC000_013Au32 as i32)).1, 0x3a);
        }
        assert_eq!(exit_words(Some(256)).1, 1);
    }

    #[test]
    fn help_names_every_command() {
        for c in COMMANDS {
            assert!(HELP.contains(c.0), "{}", c.0);
        }
    }
}
