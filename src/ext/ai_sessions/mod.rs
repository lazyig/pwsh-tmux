//! ext-ai-sessions: remembers which AI agent sessions (Claude Code, Codex, Antigravity)
//! run in which tmux session and window, and brings back only those after the server
//! has gone (a reboot, a crash, kill-server).
//!
//! - Every few seconds a helper thread looks at what runs under each pane
//!   ([`detect`]); the server loop turns the answer into a snapshot (session, window,
//!   pane, layout, directory, agent, session id) and writes it when it changed
//!   ([`snapshot`]). An agent that ended drops out of the next snapshot (once two looks
//!   agree, so that panes dying while the machine shuts down do not empty it); while
//!   the server goes away the snapshot is left as it is.
//! - When the server starts, after the configuration and the theme, once it owns its
//!   socket and before the first client's command, the snapshot is restored (`@ai-restore off` turns that
//!   off) and renamed to `<file>.restored`. Once restored, the snapshot is written again
//!   with what was restored: an agent restored stays in it until it is found running or
//!   [`RESTORED_GRACE`] has passed, so a server that goes before its agents start (one
//!   started while the machine shuts down) does not use the snapshot up. Each window gets back its session, index
//!   and name; its agent panes start the default shell and have the agent's resume
//!   command typed into them (`@ai-resume-<agent>`, `@ai-continue-<agent>`), with the
//!   options the agent was started with ([`launch`]).
//! - A pane running Claude Code Remote Control is an agent of its own (`claude-rc`,
//!   [`claude_rc`]): `@ai-restore-claude-rc off` leaves such panes out of a restore, and
//!   a yes/no question the restored command asks, or its question whether to trust the
//!   folder it was recorded in, is answered ([`answer`], [`trust`]).
//! - `ai-list`, `ai-save` and `ai-restore` show, write and restore by hand;
//!   `#{pane_ai_agent}`, `#{pane_ai_session_id}` and `#{pane_ai_args}` tell of a pane's
//!   agent.

mod answer;
mod claude_rc;
mod detect;
mod json;
mod launch;
mod procs;
mod snapshot;
mod trust;

use crate::opts::Opts;
use crate::server::{Ctx, Flow, PaneId, Server, SessId};
use snapshot::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The panes are looked at every this many seconds.
const SCAN_EVERY: u64 = 5;

/// How long an agent this server restored stays in the snapshot without being found
/// running (its resume command may fail; then the next server does not try it forever).
const RESTORED_GRACE: Duration = Duration::from_secs(120);

/// The commands of this extension: (name, alias, flags without value, flags with value).
pub const COMMANDS: [(&str, &str, &str, &str); 3] = [("ai-list", "", "", ""), ("ai-restore", "", "n", ""), ("ai-save", "", "", "")];
/// Their argument counts.
pub const ARG_COUNTS: [(&str, i32, i32); 3] = [("ai-list", 0, 0), ("ai-restore", 0, 0), ("ai-save", 0, 0)];
/// Their usage strings.
pub const USAGE: [(&str, &str); 3] = [("ai-list", ""), ("ai-restore", "[-n]"), ("ai-save", "")];

/// Variables Claude Code sets for the processes it runs, naming the session that runs
/// them. A server started from a Claude Code tool would hand them to every pane, and a
/// claude started there takes itself for that session's child: it saves no transcript
/// and writes no session record, so it could be neither found nor resumed. They are
/// left out of the global environment (user settings such as CLAUDE_CODE_USE_BEDROCK
/// are not among them and stay).
const CLAUDE_SESSION_MARKERS: [&str; 12] = [
    "CLAUDECODE",
    "CLAUDE_CODE_BRIDGE_SESSION_ID",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
];

/// Before the configuration: the global environment loses [`CLAUDE_SESSION_MARKERS`]
/// (a configuration can still set them).
pub fn before_config(srv: &mut Server) {
    for name in CLAUDE_SESSION_MARKERS {
        srv.env.remove(name);
    }
}

/// The server state of this extension.
#[derive(Default)]
pub struct State {
    /// The agent in each pane, as last found.
    found: HashMap<PaneId, detect::Found>,
    detector: Option<Arc<Mutex<detect::Detector>>>,
    /// A look is running on the helper thread.
    busy: bool,
    /// When the next look is due (set a second after the first tick).
    next_scan: Option<Instant>,
    /// The entries this server last wrote (None before its first write: an older
    /// snapshot is not replaced by an empty one).
    written: Option<Vec<Entry>>,
    /// The keys (Entry::key) of a look that lacked some of those written: the removal is
    /// written when the next look has the same keys.
    pending: Option<Vec<String>>,
    /// The agent sessions this server restored (Entry::key).
    restored: HashSet<String>,
    /// The entries restored and not yet found running, kept in the snapshot until then
    /// or until the time with each.
    awaited: Vec<(Entry, Instant)>,
    /// claude-rc entries a restore left out (`@ai-restore-claude-rc off`): they stay in
    /// the snapshot, to be restored once it is on again, until a Remote Control server
    /// is found in their directory.
    held: Vec<Entry>,
    /// The restored claude-rc panes whose yes/no questions are still answered.
    answers: HashMap<PaneId, answer::Watch>,
    /// The server is going: nothing more is written.
    exiting: bool,
    /// The server owns its socket ([`server_listening`]).
    listening: bool,
    /// The automatic restore was reached before that: it runs then.
    restore_due: bool,
}

/// What the helper thread sends back: the agents found (None if the look failed).
pub enum Event {
    Found(Option<Vec<detect::Found>>),
}

/// The snapshot file of this server (None when there is no home or state directory).
fn file() -> Option<PathBuf> {
    static FILE: std::sync::LazyLock<Option<PathBuf>> = std::sync::LazyLock::new(|| Some(snapshot::file(&snapshot::state_dir()?, &snapshot::own_label())));
    FILE.clone()
}

fn detector(srv: &mut Server) -> Arc<Mutex<detect::Detector>> {
    srv.ext.ai.detector.get_or_insert_with(|| Arc::new(Mutex::new(detect::Detector::new(detect::Dirs::from_env())))).clone()
}

/// The live panes, for a look.
fn pane_requests(srv: &Server) -> Vec<detect::PaneReq> {
    srv.panes
        .values()
        .filter(|p| p.dead.is_none())
        .map(|p| {
            let path = p.current_dir();
            detect::PaneReq { id: p.id, generation: p.generation, pid: p.pid, path: if path.is_empty() { p.start_path.clone() } else { path } }
        })
        .collect()
}

/// Every [`SCAN_EVERY`] seconds a look on the helper thread (the first a second after
/// the server loop starts; the next at least SCAN_EVERY - 1 seconds after a slow look
/// ended).
pub fn tick(srv: &mut Server) {
    if srv.ext.ai.exiting {
        return;
    }
    answer::tick(srv);
    let st = &mut srv.ext.ai;
    if st.busy {
        return;
    }
    let now = Instant::now();
    if now < *st.next_scan.get_or_insert(now + Duration::from_secs(1)) {
        return;
    }
    st.next_scan = Some(now + Duration::from_secs(SCAN_EVERY));
    let req = pane_requests(srv);
    let det = detector(srv);
    let tx = srv.tx.clone();
    let spawned = std::thread::Builder::new().name("ai-sessions".into()).spawn(move || {
        // always answer, so that a failed look does not stop the next ones
        let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| det.lock().unwrap_or_else(|e| e.into_inner()).scan(&req))).ok();
        let _ = tx.send(crate::server::Event::Ext(super::Event::Ai(Event::Found(found))));
    });
    srv.ext.ai.busy = spawned.is_ok();
}

/// When [`tick`] next has work: a look (not while one runs) or a restored pane's screen
/// to read. None while the server is going.
pub fn deadline(srv: &Server) -> Option<Instant> {
    let st = &srv.ext.ai;
    if st.exiting {
        return None;
    }
    let scan = if st.busy { None } else { st.next_scan };
    scan.into_iter().chain(st.answers.values().filter_map(answer::Watch::due)).min()
}

/// Output was parsed into `pane`.
pub fn pane_output(srv: &mut Server, pane: PaneId) {
    if let Some(w) = srv.ext.ai.answers.get_mut(&pane) {
        w.output(Instant::now());
    }
}

pub fn handle(srv: &mut Server, ev: Event) {
    match ev {
        Event::Found(found) => {
            srv.ext.ai.busy = false;
            let after = Instant::now() + Duration::from_secs(SCAN_EVERY - 1);
            srv.ext.ai.next_scan = srv.ext.ai.next_scan.map(|t| t.max(after));
            if srv.ext.ai.exiting {
                return;
            }
            if let Some(found) = found {
                set_found(srv, found);
                if let Err(e) = save(srv, false) {
                    crate::server::log(&format!("ai-sessions: {e}"));
                }
            }
        }
    }
}

/// Keeps what was found in panes that are still the ones looked at.
fn set_found(srv: &mut Server, found: Vec<detect::Found>) {
    let live = |f: &detect::Found| srv.panes.get(&f.pane).is_some_and(|p| p.generation == f.generation && p.dead.is_none());
    let found: HashMap<PaneId, detect::Found> = found.into_iter().filter(live).map(|f| (f.pane, f)).collect();
    // a Remote Control server running with its session is past its questions (one on
    // the screen now is still answered)
    let running: Vec<PaneId> = found.values().filter(|f| f.agent == snapshot::Agent::ClaudeRc && f.session_id.is_some()).map(|f| f.pane).collect();
    for pane in running {
        answer::finish(srv, pane);
    }
    srv.ext.ai.found = found;
}

/// The server is going away: the snapshot stays as it is.
pub fn server_exiting(srv: &mut Server) {
    srv.ext.ai.exiting = true;
}

/// The current entries, in session, window and pane order.
fn entries(srv: &Server) -> Vec<Entry> {
    let mut out = Vec::new();
    for f in srv.ext.ai.found.values() {
        let Some(p) = srv.panes.get(&f.pane).filter(|p| p.generation == f.generation && p.dead.is_none()) else { continue };
        let Some(wid) = srv.window_of(p.id) else { continue };
        let Some(w) = srv.windows.get(&wid) else { continue };
        // the window's oldest session (a group's first), at its first index there
        let Some((sid, idx)) = srv.sessions.iter().filter_map(|(sid, s)| s.links.iter().find(|(_, w)| **w == wid).map(|(i, _)| (*sid, *i))).min() else {
            continue;
        };
        let panes = w.panes();
        let base = srv.opt_window_num(Some(wid), "pane-base-index").max(0) as usize;
        out.push(Entry {
            session: srv.sessions[&sid].name.clone(),
            window_index: idx,
            window_name: w.name.clone(),
            automatic_rename: srv.opt_window(Some(wid), "automatic-rename") == "on",
            pane_index: (panes.iter().position(|x| *x == p.id).unwrap_or(0) + base) as u32,
            window_layout: srv.window_layout(wid, false, None).unwrap_or_default(),
            window_panes: panes.len() as u32,
            cwd: f.cwd.clone(),
            agent: f.agent,
            session_id: f.session_id.clone(),
            args: f.args.clone(),
        });
    }
    out.sort_by(|a, b| (&a.session, a.window_index, a.pane_index).cmp(&(&b.session, b.window_index, b.pane_index)));
    out
}

/// Writes the snapshot if it changed (always with `force`). Without `force` it is not
/// written while the server has no sessions (it is going), nor emptied by a server that
/// has not written one yet, and an agent that is gone is left out only once two looks
/// agree. Some(file) when it was written.
fn save(srv: &mut Server, force: bool) -> Result<Option<PathBuf>, String> {
    let entries = entries(srv);
    let no_sessions = srv.sessions.is_empty();
    let st = &mut srv.ext.ai;
    let entries = with_awaited(entries, &mut st.awaited, Instant::now());
    let entries = with_held(entries, &mut st.held);
    if !force {
        if no_sessions || st.written.as_ref() == Some(&entries) {
            st.pending = None;
            return Ok(None);
        }
        if st.written.is_none() && entries.is_empty() {
            return Ok(None);
        }
        // (only which agents run is compared: a layout or name that changes between the
        // two looks does not hold the removal back)
        let keys: Vec<String> = entries.iter().map(Entry::key).collect();
        let gone = st.written.as_ref().is_some_and(|old| old.iter().any(|o| !keys.contains(&o.key())));
        if gone && st.pending.as_ref() != Some(&keys) {
            st.pending = Some(keys);
            return Ok(None);
        }
    }
    let path = file().ok_or("no directory for the snapshot (HOME or LOCALAPPDATA)")?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    snapshot::write_atomic(&path, &snapshot::to_json(&entries, now)).map_err(|e| format!("{}: {e}", path.display()))?;
    st.written = Some(entries);
    st.pending = None;
    Ok(Some(path))
}

/// `entries` (sorted as [`entries`] sorts them) with the restored ones not found running
/// yet; `awaited` loses those found and those whose time is up.
fn with_awaited(mut entries: Vec<Entry>, awaited: &mut Vec<(Entry, Instant)>, now: Instant) -> Vec<Entry> {
    let keys: HashSet<String> = entries.iter().map(Entry::key).collect();
    awaited.retain(|(e, until)| now < *until && !keys.contains(&e.key()));
    if awaited.is_empty() {
        return entries;
    }
    entries.extend(awaited.iter().map(|(e, _)| e.clone()));
    entries.sort_by(|a, b| (&a.session, a.window_index, a.pane_index).cmp(&(&b.session, b.window_index, b.pane_index)));
    entries
}

/// `entries` (sorted as [`entries`] sorts them) with the held ones; `held` loses those
/// whose session, or directory, a Remote Control server in `entries` has.
fn with_held(mut entries: Vec<Entry>, held: &mut Vec<Entry>) -> Vec<Entry> {
    let rc = |e: &Entry, h: &Entry| e.agent == h.agent && (e.cwd == h.cwd || e.key() == h.key());
    held.retain(|h| !entries.iter().any(|e| rc(e, h)));
    if held.is_empty() {
        return entries;
    }
    entries.extend(held.iter().cloned());
    entries.sort_by(|a, b| (&a.session, a.window_index, a.pane_index).cmp(&(&b.session, b.window_index, b.pane_index)));
    entries
}

// ---- restore -------------------------------------------------------------------------------

/// The marker item queued after the configuration (and the theme): the automatic
/// restore.
static RESTORE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| crate::server::internal_mark("ext-ai-restore"));

/// The items to run after the startup configuration.
pub fn after_config() -> Vec<Vec<String>> {
    vec![vec![RESTORE.clone()]]
}

/// Runs [`after_config`]'s item: true when `cmd` was it. The restore waits until the
/// server owns its socket ([`server_listening`]): a server that loses the race to start
/// (or cannot listen) must not use up the snapshot. Either way it runs before the first
/// client's command, which can only come once the server listens.
pub fn queue_item(srv: &mut Server, cmd: &[String]) -> bool {
    if cmd.first() != Some(&*RESTORE) {
        return false;
    }
    if srv.ext.ai.listening {
        auto_restore(srv);
    } else {
        srv.ext.ai.restore_due = true;
    }
    true
}

/// The server owns its socket: the automatic restore, if the configuration has been run.
pub fn server_listening(srv: &mut Server) {
    srv.ext.ai.listening = true;
    if std::mem::take(&mut srv.ext.ai.restore_due) {
        auto_restore(srv);
    }
}

/// Whether a user option says off.
fn off(v: Option<&str>) -> bool {
    super::is_off(v)
}

/// Whether `@ai-restore-claude-rc` leaves claude-rc entries out of a restore.
fn rc_restore_off(srv: &Server) -> bool {
    off(srv.opts_session.get("@ai-restore-claude-rc")) || off(srv.opts_server.get("@ai-restore-claude-rc"))
}

/// The automatic restore at server start: the snapshot is renamed to `.restored` first
/// (a server that dies while restoring does not restore it again), then restored, then
/// written again with what was restored.
fn auto_restore(srv: &mut Server) {
    if off(srv.opts_session.get("@ai-restore")) || off(srv.opts_server.get("@ai-restore")) {
        return;
    }
    let Some(path) = file() else { return };
    let backup = snapshot::restored_file(&path);
    let text = match snapshot::read_snapshot(&path) {
        Ok(Some(t)) => t,
        Ok(None) => {
            // (the last snapshot restored is still there for ai-restore)
            if std::fs::symlink_metadata(&backup).is_ok_and(|m| m.is_file()) {
                srv.add_message(&format!("ai-sessions: no snapshot, ai-restore restores the last one restored: {}", backup.display()));
            }
            return;
        }
        Err(e) => {
            srv.add_message(&format!("ai-sessions: not restored, {}: {e}", path.display()));
            return;
        }
    };
    if let Err(e) = std::fs::rename(&path, &backup) {
        srv.add_message(&format!("ai-sessions: not restored, {} cannot be renamed: {e}", path.display()));
        return;
    }
    match snapshot::from_json(&text) {
        Ok((entries, refused)) => {
            let (done, errors) = restore(srv, &entries, false);
            let mut msg = format!("ai-sessions: typed resume commands into {} of {} panes from {}", done.len(), entries.len() + refused, backup.display());
            if refused > 0 {
                msg.push_str(&format!(" ({refused} refused)"));
            }
            srv.add_message(&msg);
            for e in errors {
                srv.add_message(&format!("ai-sessions: {e}"));
            }
            // (held entries are written also when nothing was restored, and no session
            // is there yet)
            let held = !srv.ext.ai.held.is_empty();
            if !done.is_empty() || held {
                if let Err(e) = save(srv, held) {
                    srv.add_message(&format!("ai-sessions: {e}"));
                }
            }
        }
        Err(e) => srv.add_message(&format!("ai-sessions: {}: {e}", backup.display())),
    }
}

/// Restores `entries`, skipping agent sessions that run in this server or that it
/// restored already. With `dry_run` nothing is done. The lines of what was (or would
/// be) restored, and errors.
fn restore(srv: &mut Server, entries: &[Entry], dry_run: bool) -> (Vec<String>, Vec<String>) {
    let running: HashSet<String> = entries_now(srv).iter().map(Entry::key).collect();
    let mut windows: BTreeMap<(String, u32), Vec<&Entry>> = BTreeMap::new();
    // (an agent session is restored once, also when the file names it in two windows)
    let mut seen: HashSet<String> = HashSet::new();
    let mut sorted: Vec<&Entry> = entries.iter().collect();
    sorted.sort_by(|a, b| (&a.session, a.window_index, a.pane_index).cmp(&(&b.session, b.window_index, b.pane_index)));
    for e in sorted {
        let key = e.key();
        if running.contains(&key) || srv.ext.ai.restored.contains(&key) || !seen.insert(key) {
            continue;
        }
        if e.agent == snapshot::Agent::ClaudeRc && rc_restore_off(srv) {
            if !dry_run {
                srv.add_message(&format!(
                    "ai-sessions: not restored, @ai-restore-claude-rc is off: {}:{}.{} {} {} {}",
                    e.session,
                    e.window_index,
                    e.pane_index,
                    e.agent.name(),
                    e.session_id.as_deref().unwrap_or("-"),
                    e.cwd
                ));
                if !srv.ext.ai.held.iter().any(|h| h.key() == e.key()) {
                    srv.ext.ai.held.push(e.clone());
                }
            }
            continue;
        }
        windows.entry((e.session.clone(), e.window_index)).or_default().push(e);
    }
    let (mut done, mut errors) = (Vec::new(), Vec::new());
    for (_, mut group) in windows {
        group.sort_by_key(|e| e.pane_index);
        let option = |name: &str| srv.opts_session.get(name).map(str::to_string);
        let commands: Vec<(&Entry, String)> = group.iter().filter_map(|e| Some((*e, snapshot::resume_command(e.agent, e.session_id.as_deref(), &e.args, option)?))).collect();
        if commands.is_empty() {
            continue;
        }
        let line = |e: &Entry, cmd: &str| format!("{}:{}.{} {} {} {}: {cmd}", e.session, e.window_index, e.pane_index, e.agent.name(), e.session_id.as_deref().unwrap_or("-"), e.cwd);
        if dry_run {
            done.extend(commands.iter().map(|(e, c)| line(e, c)));
            continue;
        }
        match restore_window(srv, &commands) {
            Ok(panes) => {
                let now = Instant::now();
                let until = now + RESTORED_GRACE;
                for ((e, c), pane) in commands.iter().zip(panes) {
                    if e.agent == snapshot::Agent::ClaudeRc {
                        answer::watch(srv, pane, &e.cwd, now);
                    }
                    srv.ext.ai.held.retain(|h| h.key() != e.key());
                    srv.ext.ai.restored.insert(e.key());
                    srv.ext.ai.awaited.push(((*e).clone(), until));
                    done.push(line(e, c));
                }
            }
            Err(err) => errors.push(format!("{}:{}: {err}", group[0].session, group[0].window_index)),
        }
    }
    (done, errors)
}

/// The entries of what runs now (the agents last found).
fn entries_now(srv: &Server) -> Vec<Entry> {
    entries(srv)
}

/// Runs a command as the configuration would (no client), and the pane it made.
fn run(srv: &mut Server, argv: &[&str]) -> Result<Option<PaneId>, String> {
    let before: HashSet<PaneId> = srv.panes.keys().copied().collect();
    srv.exec(argv.iter().map(|s| s.to_string()).collect(), &mut Ctx::default())?;
    let mut new: Vec<PaneId> = srv.panes.keys().copied().filter(|p| !before.contains(p)).collect();
    new.sort_unstable();
    Ok(new.pop())
}

/// The session named `name`.
fn session_named(srv: &Server, name: &str) -> Option<SessId> {
    srv.sessions.values().find(|s| s.name == name).map(|s| s.id)
}

/// One window of agents: its session (made if missing), the window at its index (the
/// next free one if that is taken) with its name, a pane per agent (each starting the
/// default shell in its directory), the layout, and each agent's command typed in.
/// Names and directories are passed as arguments (`#` doubled: -s, -n and -c are
/// formats), never through a shell.
fn restore_window(srv: &mut Server, commands: &[(&Entry, String)]) -> Result<Vec<PaneId>, String> {
    let first = commands[0].0;
    let esc = |s: &str| s.replace('#', "##");
    let window_of = |srv: &Server, sid: SessId, pane: PaneId| {
        let wid = srv.window_of(pane)?;
        srv.sessions.get(&sid)?.links.iter().find(|(_, w)| **w == wid).map(|(i, _)| *i)
    };
    let mut new_window: Vec<&str> = Vec::new();
    let name = esc(&first.window_name);
    if !first.window_name.is_empty() {
        new_window.extend(["-n", name.as_str()]);
    }
    let cwd = esc(&first.cwd);
    new_window.extend(["-c", cwd.as_str()]);
    let pane = match session_named(srv, &first.session) {
        None => {
            let session = esc(&first.session);
            let mut argv = vec!["new-session", "-d", "-s", session.as_str()];
            argv.extend(&new_window);
            let pane = run(srv, &argv)?.ok_or("no pane made")?;
            let sid = session_named(srv, &first.session).ok_or("session not made")?;
            let wanted = first.window_index;
            if window_of(srv, sid, pane) != Some(wanted) {
                // (a new session has only this window: the index is free)
                run(srv, &["move-window", "-s", &format!("%{pane}"), "-t", &format!("${sid}:{wanted}")])?;
            }
            pane
        }
        Some(sid) => {
            let links = &srv.sessions[&sid].links;
            let idx = (first.window_index..=u32::MAX).find(|i| !links.contains_key(i)).ok_or("no free window index")?;
            let target = format!("${sid}:{idx}");
            let mut argv = vec!["new-window", "-d", "-t", target.as_str()];
            argv.extend(&new_window);
            run(srv, &argv)?.ok_or("no pane made")?
        }
    };
    if first.automatic_rename && !first.window_name.is_empty() {
        run(srv, &["set-option", "-w", "-t", &format!("%{pane}"), "automatic-rename", "on"])?;
    }
    let mut panes = vec![pane];
    for (e, _) in &commands[1..] {
        let cwd = esc(&e.cwd);
        let prev = format!("%{}", panes[panes.len() - 1]);
        let new = run(srv, &["split-window", "-d", "-t", &prev, "-c", &cwd])?.ok_or("no pane made")?;
        panes.push(new);
    }
    if panes.len() > 1 {
        let target = format!("%{pane}");
        let saved = (panes.len() as u32 == first.window_panes && !first.window_layout.is_empty()).then_some(first.window_layout.as_str());
        if saved.is_none_or(|l| run(srv, &["select-layout", "-t", &target, l]).is_err()) {
            run(srv, &["select-layout", "-t", &target, "tiled"])?;
        }
    }
    for (p, (_, cmd)) in panes.iter().zip(commands) {
        let target = format!("%{p}");
        run(srv, &["send-keys", "-t", &target, "-l", cmd])?;
        run(srv, &["send-keys", "-t", &target, "Enter"])?;
    }
    Ok(panes)
}

// ---- commands and formats ------------------------------------------------------------------

/// Runs `ai-list`, `ai-save` or `ai-restore`.
pub fn command(srv: &mut Server, name: &str, o: &Opts, ctx: &mut Ctx) -> Option<Result<Flow, String>> {
    let path = file();
    let shown = path.as_ref().map_or_else(|| "(none)".to_string(), |p| p.display().to_string());
    Some(match name {
        "ai-list" => {
            let mut out = format!("snapshot: {shown}\n");
            for e in entries(srv) {
                out.push_str(&format!("{}:{}.{} {} {} {}", e.session, e.window_index, e.pane_index, e.agent.name(), e.session_id.as_deref().unwrap_or("-"), e.cwd));
                for word in &e.args {
                    out.push(' ');
                    out.push_str(word);
                }
                out.push('\n');
            }
            ctx.out.push_str(&out);
            Ok(Flow::Next)
        }
        "ai-save" => {
            // a look now, unless the helper thread is looking (the server loop never waits
            // for it): then what was found last is written
            let req = pane_requests(srv);
            let det = detector(srv);
            let found = match det.try_lock() {
                Ok(mut d) => Some(d.scan(&req)),
                Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner().scan(&req)),
                Err(std::sync::TryLockError::WouldBlock) => None,
            };
            if let Some(found) = found {
                set_found(srv, found);
            }
            save(srv, true).map(|_| Flow::Next)
        }
        "ai-restore" => {
            let Some(path) = path else { return Some(Err("no directory for the snapshot (HOME or LOCALAPPDATA)".into())) };
            let backup = snapshot::restored_file(&path);
            // (errors name the file read: the snapshot, or the backup when there is none)
            let (read, text) = match snapshot::read_snapshot(&path) {
                Ok(None) => (backup.display().to_string(), snapshot::read_snapshot(&backup)),
                t => (shown.clone(), t),
            };
            let text = match text {
                Ok(Some(t)) => t,
                Ok(None) => return Some(Err(format!("no snapshot: {shown}"))),
                Err(e) => return Some(Err(format!("{read}: {e}"))),
            };
            let (entries, _) = match snapshot::from_json(&text) {
                Ok(v) => v,
                Err(e) => return Some(Err(format!("{read}: {e}"))),
            };
            let (done, errors) = restore(srv, &entries, o.has('n'));
            if o.has('n') {
                for l in done {
                    ctx.out.push_str(&l);
                    ctx.out.push_str("\n");
                }
            }
            if errors.is_empty() { Ok(Flow::Next) } else { Err(errors.join("\n")) }
        }
        _ => return None,
    })
}

/// The agent last found in a pane (claude, claude-rc, codex or agy), for ext-ai-agents.
#[cfg_attr(not(feature = "ext-ai-agents"), allow(dead_code))]
pub(crate) fn pane_agent(srv: &Server, pane: PaneId) -> Option<&'static str> {
    srv.ext.ai.found.get(&pane).filter(|f| srv.panes.get(&f.pane).is_some_and(|p| p.generation == f.generation)).map(|f| f.agent.name())
}

/// Whether the screen of a pane running Claude Code asks to trust its folder, and when a
/// screen that had output is to be read (at most every so often), for ext-ai-agents.
#[cfg_attr(not(feature = "ext-ai-agents"), allow(unused_imports))]
pub(crate) use self::{answer::next_read, trust::asks as asks_trust};

/// `s` as a JSON string, quotes included.
#[cfg_attr(not(feature = "ext-ai-agents"), allow(dead_code))]
pub(crate) fn json_string(s: &str) -> String {
    json::string(s)
}

/// `#{pane_ai_agent}` (claude, claude-rc, codex, agy or empty), `#{pane_ai_session_id}` and
/// `#{pane_ai_args}` (the options kept of its command line).
pub fn format_var(srv: &Server, name: &str, pane: Option<PaneId>) -> Option<String> {
    let found = || pane.and_then(|p| srv.ext.ai.found.get(&p)).filter(|f| srv.panes.get(&f.pane).is_some_and(|p| p.generation == f.generation));
    match name {
        "pane_ai_agent" => Some(found().map(|f| f.agent.name().to_string()).unwrap_or_default()),
        "pane_ai_session_id" => Some(found().and_then(|f| f.session_id.clone()).unwrap_or_default()),
        "pane_ai_args" => Some(found().map(|f| f.args.join(" ")).unwrap_or_default()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_tables_agree() {
        for (c, a, u) in COMMANDS.iter().zip(ARG_COUNTS).zip(USAGE).map(|((c, a), u)| (c, a, u)) {
            assert!(c.0.starts_with("ai-") && c.1.is_empty());
            assert_eq!((c.0, c.0), (a.0, u.0));
        }
    }

    #[test]
    fn restored_agents_stay_until_found_or_their_time_is_up() {
        let e = |window_index: u32, id: &str| Entry {
            session: "work".into(),
            window_index,
            window_name: "w".into(),
            automatic_rename: false,
            pane_index: 0,
            window_layout: String::new(),
            window_panes: 1,
            cwd: "/p".into(),
            agent: snapshot::Agent::Claude,
            session_id: Some(id.into()),
            args: Vec::new(),
        };
        let now = Instant::now();
        let later = now + RESTORED_GRACE;
        let mut awaited = vec![(e(3, "a"), later), (e(1, "b"), later)];
        // nothing found yet (the agents are starting): both stay, in window order
        assert_eq!(with_awaited(Vec::new(), &mut awaited, now), vec![e(1, "b"), e(3, "a")]);
        // b found running (in another window now): it is no longer awaited, a still is
        assert_eq!(with_awaited(vec![e(5, "b")], &mut awaited, now), vec![e(3, "a"), e(5, "b")]);
        assert_eq!(awaited, vec![(e(3, "a"), later)]);
        // a never started: once its time is up it is left out
        assert_eq!(with_awaited(vec![e(5, "b")], &mut awaited, later), vec![e(5, "b")]);
        assert!(awaited.is_empty());
    }

    #[test]
    fn held_entries_stay_until_a_server_runs_in_their_directory() {
        let e = |agent, cwd: &str, id: &str| Entry {
            session: "work".into(),
            window_index: 1,
            window_name: "w".into(),
            automatic_rename: false,
            pane_index: 0,
            window_layout: String::new(),
            window_panes: 1,
            cwd: cwd.into(),
            agent,
            session_id: Some(id.into()),
            args: Vec::new(),
        };
        use snapshot::Agent::{Claude, ClaudeRc};
        let mut held = vec![e(ClaudeRc, "/p", "session_1")];
        assert_eq!(with_held(Vec::new(), &mut held), vec![e(ClaudeRc, "/p", "session_1")]);
        // another agent in the directory, or a server elsewhere, does not replace it
        assert_eq!(with_held(vec![e(Claude, "/p", "x"), e(ClaudeRc, "/q", "session_2")], &mut held).len(), 3);
        assert_eq!(with_held(vec![e(ClaudeRc, "/p", "session_3")], &mut held), vec![e(ClaudeRc, "/p", "session_3")]);
        assert!(held.is_empty());
    }

    #[test]
    fn options_say_off() {
        for v in ["off", "OFF", " no", "false", "0", "none"] {
            assert!(off(Some(v)), "{v}");
        }
        for v in [None, Some("on"), Some(""), Some("1")] {
            assert!(!off(v), "{v:?}");
        }
    }
}
