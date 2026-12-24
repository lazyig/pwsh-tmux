//! Opt-in extensions beyond tmux, compiled in only with the `ext-*` cargo features (see
//! EXTENSIONS.md). The default build has none of them and behaves as tmux 3.8.
//!
//! The server core calls into this module at a few hook points and knows nothing else
//! about the extensions. Without features every hook below is an empty function (or an
//! empty table) that the compiler removes, so the default build runs exactly the code it
//! runs without this module. The hooks, in the order a server meets them:
//!
//! | hook | called from | for |
//! |---|---|---|
//! | [`before_startup_config`] | `server::run`, before `load_config` | ext-defaults (options, `prefix .`), the key of `ai-next` |
//! | [`config_end_items`] | `Server::load_config`, before cfg_done | items after the config |
//! | [`queue_item`] | `Server::run_queue_inner` | runs those items (theme, restore, `ai-run -w`'s close) |
//! | [`prompt_marks`] | `procinfo::interactive` (Windows) | ext-defaults: OSC 133 A in PowerShell's prompt |
//! | [`server_listening`] | `server::run`, once the socket is the server's | the restore waits for it |
//! | [`builtin_file`] | `source-file` in `server/cmds.rs` | embedded read-only files |
//! | [`COMMANDS`], [`ARG_COUNTS`], [`USAGE`], [`command`] | the command table and dispatcher in `server/cmds.rs` | `move-window-or-new-session`, `ai-*` commands |
//! | [`format_var`] | `VarCtx::get` in `server/vars.rs` | extra format variables |
//! | [`tick`], [`deadline`] | `Server::timers`, `Server::next_timeout` | periodic work, when it is due |
//! | [`park_queue`] | `Server::run_queue_inner`, an `ext-wait` error | a command that waits (`ai-wait`, `ai-run -w`) |
//! | [`pane_output`] | `Server::pane_data`, after the output is parsed | wakes waits on that pane; ext-ai-sessions: a restored `claude rc`'s screen is to be read |
//! | [`pane_read`] | `Server::pane_data`, after the read's title and name are applied | ext-catppuccin: the title left from before a program |
//! | [`pane_exited`] | `Server::pane_exited`, before the pane is handled | wakes waits on that pane (continued after it is handled) |
//! | [`holds_queue`] | `Server::client_blocked` | a client's queue waits in `ai-wait`, `ai-run -w` |
//! | [`client_lost`] | `Server::client_gone`, after wait-for's | drops the client's waits |
//! | [`Event`], [`handle_event`] | `server::Event::Ext`, `Server::handle` | results of helper threads |
//! | [`State`] | the `Server::ext` field | the extensions' server state |
//! | [`server_exiting`] | `server::run`, before the panes are killed | shutdown (snapshot; failing waits) |
//! | [`client_waits`] | `client::main`, in the client process | the exit status of a wait a signal ends |
//!
//! Every hook is also off at run time when the server's environment has
//! `PWSH_TMUX_NO_EXT=1` ([`enabled`]); the integration tests set it so the tmux
//! behaviour they check is the same in `--features ext` builds.

#![cfg_attr(not(any(feature = "ext-defaults", feature = "ext-catppuccin", feature = "ext-ai-sessions")), allow(dead_code))]

use crate::opts::Opts;
use crate::server::{ClientId, Ctx, Flow, PaneId, Queue, Server, SessId, WinId};

#[cfg(feature = "ext-ai-agents")]
mod ai_agents;
#[cfg(feature = "ext-ai-sessions")]
mod ai_sessions;
#[cfg(feature = "ext-catppuccin")]
mod catppuccin;
#[cfg(feature = "ext-defaults")]
mod defaults;
#[cfg(feature = "ext-defaults")]
mod move_window;

/// The cargo features compiled in, as `-V` lists them.
const FEATURES: &[&str] = &[
    #[cfg(feature = "ext-defaults")]
    "ext-defaults",
    #[cfg(feature = "ext-catppuccin")]
    "ext-catppuccin",
    #[cfg(feature = "ext-ai-sessions")]
    "ext-ai-sessions",
    #[cfg(feature = "ext-ai-agents")]
    "ext-ai-agents",
];

/// What `-V` adds after the version: " (+ext-a +ext-b)", empty without extensions.
/// (`#{version}` stays the tmux release, 3.8.)
pub fn version_suffix() -> String {
    if FEATURES.is_empty() {
        return String::new();
    }
    format!(" ({})", FEATURES.iter().map(|f| format!("+{f}")).collect::<Vec<_>>().join(" "))
}

/// The environment variable that turns every extension off at run time (read by the
/// server when it starts).
pub const NO_EXT_ENV: &str = "PWSH_TMUX_NO_EXT";

/// Whether the extensions compiled in are on: `PWSH_TMUX_NO_EXT` set to anything but
/// empty or `0` turns them off for the server's lifetime.
pub fn enabled() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os(NO_EXT_ENV).is_none_or(|v| v.is_empty() || v == "0"));
    *ON
}

/// Whether a user option that switches an extension off (`@pwsh_tmux_theme`,
/// `@ai-restore`) says off: off, none, no, false or 0, in any case.
#[cfg_attr(not(any(feature = "ext-catppuccin", feature = "ext-ai-sessions")), allow(dead_code))]
pub(crate) fn is_off(v: Option<&str>) -> bool {
    v.is_some_and(|v| ["off", "no", "false", "0", "none"].contains(&v.trim().to_ascii_lowercase().as_str()))
}

// ---- startup -------------------------------------------------------------------------

/// Before the startup configuration is read: built-in option defaults that differ from
/// tmux's (ext-defaults), set like tmux's own defaults so the configuration overrides
/// them.
pub fn before_startup_config(_srv: &mut Server) {
    #[cfg(feature = "ext-defaults")]
    if enabled() {
        defaults::apply(_srv);
        move_window::before_config(_srv);
    }
    #[cfg(feature = "ext-ai-sessions")]
    if enabled() {
        ai_sessions::before_config(_srv);
    }
    #[cfg(feature = "ext-ai-agents")]
    if enabled() {
        ai_agents::before_config(_srv);
    }
}

/// The queue item that runs [`after_startup_config`] once the startup configuration's
/// commands have run (a marker like the core's, so no command can be typed to forge it).
static AFTER_CONFIG: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| crate::server::internal_mark("ext-after-config"));

/// Items `load_config` queues after the startup configuration's files and before
/// cfg_done, so they run after every command of the configuration (also those a
/// `run-shell` held back) and before the first client's command, like TPM's `run` at
/// the end of a configuration.
pub fn config_end_items() -> Vec<Vec<String>> {
    if cfg!(any(feature = "ext-catppuccin", feature = "ext-ai-sessions")) && enabled() {
        vec![vec![AFTER_CONFIG.clone()]]
    } else {
        Vec::new()
    }
}

/// A queue item for the extensions: the commands to run in its place (in the same
/// queue, with its context), or None when the item is not one of [`config_end_items`].
pub fn queue_item(_srv: &mut Server, _cmd: &[String]) -> Option<Vec<Vec<String>>> {
    #[cfg(any(feature = "ext-catppuccin", feature = "ext-ai-sessions"))]
    if _cmd.first() == Some(&*AFTER_CONFIG) {
        return Some(after_startup_config(_srv));
    }
    #[cfg(feature = "ext-ai-sessions")]
    if ai_sessions::queue_item(_srv, _cmd) {
        return Some(Vec::new());
    }
    #[cfg(feature = "ext-ai-agents")]
    if ai_agents::queue_item(_srv, _cmd) {
        return Some(Vec::new());
    }
    None
}

/// After the startup configuration: the theme (ext-catppuccin), then (ext-ai-sessions)
/// the AI sessions of the last server are restored, before the first client's command
/// runs.
#[cfg(any(feature = "ext-catppuccin", feature = "ext-ai-sessions"))]
fn after_startup_config(_srv: &mut Server) -> Vec<Vec<String>> {
    #[allow(unused_mut)]
    let mut cmds = Vec::new();
    #[cfg(feature = "ext-catppuccin")]
    cmds.extend(catppuccin::after_config(_srv));
    // the automatic restore, after the theme's commands (so a restored session's status
    // line is themed from the start)
    #[cfg(feature = "ext-ai-sessions")]
    cmds.extend(ai_sessions::after_config());
    cmds
}

/// The server owns its socket (after `listen`, before it serves the first client): work
/// that must not be done by a server that loses the race to start (ext-ai-sessions: the
/// automatic restore, queued by [`after_startup_config`], waits for this).
pub fn server_listening(_srv: &mut Server) {
    #[cfg(feature = "ext-ai-sessions")]
    if enabled() {
        ai_sessions::server_listening(_srv);
    }
}

/// Whether the PowerShell prompt wrapper (Windows, `procinfo::interactive`) also marks
/// where each prompt starts with OSC 133 A (ext-defaults), as shells with shell
/// integration do: tmux's next-prompt and previous-prompt then find PowerShell's prompts.
/// (`PWSH_TMUX_NO_HOOK=1` turns the whole wrapper off.)
pub fn prompt_marks() -> bool {
    cfg!(feature = "ext-defaults") && enabled()
}

// ---- embedded files ------------------------------------------------------------------

/// The root of the read-only files compiled into the binary, which `source-file` reads
/// like files on disk: `#{current_file}` inside one is its path under this root, so
/// `#{d:current_file}/...` names the files next to it.
#[cfg_attr(not(feature = "ext-catppuccin"), allow(dead_code))]
pub const BUILTIN_ROOT: &str = "pwsh-tmux-builtin:/";

/// `source-file` for a path under [`BUILTIN_ROOT`]: Some((its normalised path, its
/// text)), Some(Err) when no such file is compiled in, None for any other path (also
/// when the extensions are off), which is read from disk as usual.
pub fn builtin_file(_path: &str) -> Option<Result<(String, &'static str), ()>> {
    #[cfg(feature = "ext-catppuccin")]
    if enabled() {
        let rest = _path.strip_prefix(BUILTIN_ROOT)?;
        let name = normalise(rest);
        let text = catppuccin::FILES.iter().find(|(n, _)| *n == name).map(|(_, t)| *t);
        return Some(text.map(|t| (format!("{BUILTIN_ROOT}{name}"), t)).ok_or(()));
    }
    None
}

/// A path under [`BUILTIN_ROOT`] without `.`, `..` and repeated separators (`\` is a
/// separator too, as #{d:} splits at it on Windows). `..` stops at the root.
#[cfg_attr(not(feature = "ext-catppuccin"), allow(dead_code))]
fn normalise(rest: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for p in rest.split(['/', '\\']) {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

// ---- commands ------------------------------------------------------------------------

/// The `ai-*` commands' part of [`COMMANDS`].
const AI_COMMANDS: &[(&str, &str, &str, &str)] = {
    #[cfg(feature = "ext-ai-agents")]
    {
        const ALL: [(&str, &str, &str, &str); ai_sessions::COMMANDS.len() + ai_agents::COMMANDS.len()] = concat(&ai_sessions::COMMANDS, &ai_agents::COMMANDS);
        &ALL
    }
    #[cfg(all(feature = "ext-ai-sessions", not(feature = "ext-ai-agents")))]
    {
        &ai_sessions::COMMANDS
    }
    #[cfg(not(feature = "ext-ai-sessions"))]
    {
        &[]
    }
};

const AI_ARG_COUNTS: &[(&str, i32, i32)] = {
    #[cfg(feature = "ext-ai-agents")]
    {
        const ALL: [(&str, i32, i32); ai_sessions::ARG_COUNTS.len() + ai_agents::ARG_COUNTS.len()] = concat(&ai_sessions::ARG_COUNTS, &ai_agents::ARG_COUNTS);
        &ALL
    }
    #[cfg(all(feature = "ext-ai-sessions", not(feature = "ext-ai-agents")))]
    {
        &ai_sessions::ARG_COUNTS
    }
    #[cfg(not(feature = "ext-ai-sessions"))]
    {
        &[]
    }
};

const AI_USAGE: &[(&str, &str)] = {
    #[cfg(feature = "ext-ai-agents")]
    {
        const ALL: [(&str, &str); ai_sessions::USAGE.len() + ai_agents::USAGE.len()] = concat(&ai_sessions::USAGE, &ai_agents::USAGE);
        &ALL
    }
    #[cfg(all(feature = "ext-ai-sessions", not(feature = "ext-ai-agents")))]
    {
        &ai_sessions::USAGE
    }
    #[cfg(not(feature = "ext-ai-sessions"))]
    {
        &[]
    }
};

/// Commands the extensions add, in the core's table format (name, alias, flags without
/// value, flags with value). tmux has none of their names; the default build has none,
/// so its list-commands is tmux's. They are appended to the core table at compile time
/// (see `server/cmds.rs`), so lookup, flag parsing and list-commands treat them as any
/// command; [`command`] runs them.
pub const COMMANDS: &[(&str, &str, &str, &str)] = {
    #[cfg(feature = "ext-defaults")]
    {
        const ALL: [(&str, &str, &str, &str); move_window::COMMANDS.len() + AI_COMMANDS.len()] = concat(&move_window::COMMANDS, AI_COMMANDS);
        &ALL
    }
    #[cfg(not(feature = "ext-defaults"))]
    {
        AI_COMMANDS
    }
};

/// Argument counts of [`COMMANDS`] (min, max; -1 is no limit), as the core's ARG_COUNTS.
pub const ARG_COUNTS: &[(&str, i32, i32)] = {
    #[cfg(feature = "ext-defaults")]
    {
        const ALL: [(&str, i32, i32); move_window::ARG_COUNTS.len() + AI_ARG_COUNTS.len()] = concat(&move_window::ARG_COUNTS, AI_ARG_COUNTS);
        &ALL
    }
    #[cfg(not(feature = "ext-defaults"))]
    {
        AI_ARG_COUNTS
    }
};

/// Usage strings of [`COMMANDS`] for list-commands, as the core's USAGE.
pub const USAGE: &[(&str, &str)] = {
    #[cfg(feature = "ext-defaults")]
    {
        const ALL: [(&str, &str); move_window::USAGE.len() + AI_USAGE.len()] = concat(&move_window::USAGE, AI_USAGE);
        &ALL
    }
    #[cfg(not(feature = "ext-defaults"))]
    {
        AI_USAGE
    }
};

/// Runs one of [`COMMANDS`] (`name` is its full name, its flags parsed). None for a
/// name that is not an extension command. They fail while [`enabled`] is false.
pub fn command(_srv: &mut Server, _name: &str, _o: &Opts, _ctx: &mut Ctx) -> Option<Result<Flow, String>> {
    if !COMMANDS.iter().any(|c| c.0 == _name) {
        return None;
    }
    if !enabled() {
        return Some(Err(format!("{_name}: extensions are turned off ({NO_EXT_ENV})")));
    }
    #[cfg(feature = "ext-defaults")]
    if let Some(r) = move_window::command(_srv, _name, _o, _ctx) {
        return Some(r);
    }
    #[cfg(feature = "ext-ai-sessions")]
    if let Some(r) = ai_sessions::command(_srv, _name, _o, _ctx) {
        return Some(r);
    }
    #[cfg(feature = "ext-ai-agents")]
    if let Some(r) = ai_agents::command(_srv, _name, _o, _ctx) {
        return Some(r);
    }
    None
}

/// Appends `b` to `a` at compile time (the command tables). `N` must be the sum of the
/// lengths and `a` must not be empty.
pub const fn concat<T: Copy, const N: usize>(a: &[T], b: &[T]) -> [T; N] {
    assert!(a.len() + b.len() == N);
    let mut out = [a[0]; N];
    let mut i = 0;
    while i < b.len() {
        out[a.len() + i] = b[i];
        i += 1;
    }
    let mut i = 0;
    while i < a.len() {
        out[i] = a[i];
        i += 1;
    }
    out
}

// ---- formats, timers, events ---------------------------------------------------------

/// A format variable the core does not know (asked before options of the same name).
/// `sid`, `wid` and `pane` are the target with format_defaults applied.
pub fn format_var(_srv: &Server, _name: &str, _client: Option<ClientId>, _sid: Option<SessId>, _wid: Option<WinId>, _pane: Option<PaneId>) -> Option<String> {
    #[cfg(feature = "ext-catppuccin")]
    if enabled() {
        if let Some(v) = catppuccin::format_var(_srv, _name, _pane) {
            return Some(v);
        }
    }
    #[cfg(feature = "ext-ai-sessions")]
    if enabled() {
        let v = ai_sessions::format_var(_srv, _name, _pane);
        #[cfg(feature = "ext-ai-agents")]
        let v = v.or_else(|| ai_agents::format_var(_srv, _name, _wid, _pane));
        return v;
    }
    None
}

/// Each time round the server loop (Server::timers), for work that is due by now (see
/// [`deadline`]). Must not block: slow work goes to a helper thread that answers with an
/// [`Event`].
pub fn tick(_srv: &mut Server) {
    #[cfg(feature = "ext-ai-sessions")]
    if enabled() {
        ai_sessions::tick(_srv);
    }
    #[cfg(feature = "ext-ai-agents")]
    if enabled() {
        ai_agents::tick(_srv);
    }
}

/// A command of the extensions returned `Err("\0ext-wait\0<token>")` (after the
/// queue's hook state was saved in it): the extension keeps the queue and continues it
/// later (pushes it to the pending queues, or finishes it with an error). The queue
/// comes back when no extension knows the token (the core then fails it as an internal
/// error); without extensions no command returns the marker.
pub fn park_queue(_srv: &mut Server, _token: &str, q: Queue) -> Option<Queue> {
    #[cfg(feature = "ext-ai-agents")]
    if enabled() {
        return ai_agents::park(_srv, _token, q);
    }
    Some(q)
}

/// Output was parsed into a pane (not called for an empty read). Must be cheap: it
/// only looks at the pane when something waits for it.
pub fn pane_output(_srv: &mut Server, _pane: PaneId) {
    #[cfg(feature = "ext-ai-sessions")]
    if enabled() {
        ai_sessions::pane_output(_srv, _pane);
    }
    #[cfg(feature = "ext-ai-agents")]
    if enabled() {
        ai_agents::pane_output(_srv, _pane);
    }
}

/// Output was read into a pane and its title and name applied (not called for an empty
/// read); `title_set`: the read set a title (also one the same as before). Must be cheap.
pub fn pane_read(_srv: &mut Server, _pane: PaneId, _title_set: bool) {
    #[cfg(feature = "ext-catppuccin")]
    if enabled() {
        catppuccin::pane_read(_srv, _pane, _title_set);
    }
}

/// A pane's command exited (`status` as `Pane::dead` has it), before remain-on-exit's
/// message is written or the pane is closed. The queues of the waits this ends: the
/// core continues them once the pane is handled (after its pane-died or pane-exited
/// hooks, as new-pane -W).
pub fn pane_exited(_srv: &mut Server, _pane: PaneId, _status: Option<i32>) -> Vec<Queue> {
    #[cfg(feature = "ext-ai-agents")]
    if enabled() {
        return ai_agents::pane_exited(_srv, _pane, _status);
    }
    Vec::new()
}

/// Whether a queue the extensions keep waiting is one `own` picks (`client_blocked`: the
/// client's queue waits, CMDQ_WAITING).
pub fn holds_queue(_srv: &Server, _own: &dyn Fn(&Queue) -> bool) -> bool {
    #[cfg(feature = "ext-ai-agents")]
    if ai_agents::holds_queue(_srv, _own) {
        return true;
    }
    false
}

/// Client side: whether a command client running the command list `_cmds` waits in an
/// extension command (`ai-wait`, `ai-run -w`). Ended by SIGTERM or SIGHUP, such a client
/// exits with 128 + the signal, not with tmux's 0 for a command client: a program that
/// kills it on a timeout of its own must not take that for success. (Unix only: a
/// Windows client gets no such signal.)
#[cfg_attr(not(unix), allow(dead_code))]
pub fn client_waits(_cmds: &[Vec<String>]) -> bool {
    #[cfg(feature = "ext-ai-agents")]
    if ai_agents::client_waits(_cmds) {
        return true;
    }
    false
}

/// A client has gone: the waits of its queues go too (as wait-for's
/// cmd_wait_for_client_lost).
pub fn client_lost(_srv: &mut Server, _client: ClientId) {
    #[cfg(feature = "ext-ai-agents")]
    ai_agents::client_lost(_srv, _client);
}

/// When [`tick`] next has work to do, so the server loop wakes for it (None: nothing
/// is scheduled). The loop sleeps until then: nothing else wakes it while it has no
/// events (no once-a-second tick).
pub fn deadline(_srv: &Server) -> Option<std::time::Instant> {
    #[allow(unused_mut)]
    let mut next: Option<std::time::Instant> = None;
    #[cfg(feature = "ext-ai-sessions")]
    if enabled() {
        next = ai_sessions::deadline(_srv);
    }
    #[cfg(feature = "ext-ai-agents")]
    if enabled() && let Some(d) = ai_agents::deadline(_srv) {
        next = Some(next.map_or(d, |n| n.min(d)));
    }
    next
}

/// What the extensions' helper threads send back to the server loop
/// (`server::Event::Ext`). Uninhabited without extensions that use it.
pub enum Event {
    /// ext-ai-sessions: the agents found in the panes.
    #[cfg(feature = "ext-ai-sessions")]
    Ai(ai_sessions::Event),
}

/// Handles an [`Event`] on the server loop.
pub fn handle_event(_srv: &mut Server, ev: Event) {
    match ev {
        #[cfg(feature = "ext-ai-sessions")]
        Event::Ai(ev) => ai_sessions::handle(_srv, ev),
    }
}

/// The extensions' part of the server state (`Server::ext`).
#[derive(Default)]
pub struct State {
    /// ext-catppuccin: the titles left from before the programs the panes run.
    #[cfg(feature = "ext-catppuccin")]
    pub(crate) catppuccin: catppuccin::State,
    /// ext-ai-sessions: the agents found and the snapshot written.
    #[cfg(feature = "ext-ai-sessions")]
    pub(crate) ai: ai_sessions::State,
    /// ext-ai-agents: the waits, read positions and alerts of the `ai-*` pane commands.
    #[cfg(feature = "ext-ai-agents")]
    pub(crate) agents: ai_agents::State,
}

/// The server is going (kill-server, its last session gone, a signal): before its panes
/// are killed.
pub fn server_exiting(_srv: &mut Server) {
    #[cfg(feature = "ext-ai-sessions")]
    ai_sessions::server_exiting(_srv);
    #[cfg(feature = "ext-ai-agents")]
    ai_agents::server_exiting(_srv);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_paths_normalise() {
        assert_eq!(normalise("catppuccin/status/../utils/status_module.conf"), "catppuccin/utils/status_module.conf");
        assert_eq!(normalise("./catppuccin//themes/./x.conf"), "catppuccin/themes/x.conf");
        assert_eq!(normalise("../../catppuccin\\utils\\a.conf"), "catppuccin/utils/a.conf");
    }

    #[test]
    fn concat_tables() {
        const A: &[u8] = &[1, 2];
        const B: &[u8] = &[3];
        const C: [u8; 3] = concat(A, B);
        assert_eq!(C, [1, 2, 3]);
        const D: [u8; 2] = concat(A, &[]);
        assert_eq!(D, [1, 2]);
    }

    #[test]
    fn version_suffix_lists_features() {
        let s = version_suffix();
        assert_eq!(s.is_empty(), FEATURES.is_empty());
        for f in FEATURES {
            assert!(s.contains(&format!("+{f}")), "{s}");
        }
    }
}
