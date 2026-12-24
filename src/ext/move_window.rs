//! ext-defaults: `move-window-or-new-session`, what `prefix .` runs here instead of
//! tmux's `move-window`: a `-t name:` (or `name:index`) whose session does not exist
//! makes the session, after offering sessions with similar names. Everything else is
//! move-window (cmd-move-window.c), run as that command.

use crate::opts::Opts;
use crate::server::{check_name, clean_name, ClientId, Ctx, Flow, Menu, MenuItem, Server, SessId, WinId};

/// (name, alias, flags without value, flags with value), as the core's table. -abdk
/// are move-window's; -f: also switch the client to where the window went (what the
/// menu's sessions do); -c: make the session without asking (the menu's last item).
pub const COMMANDS: [(&str, &str, &str, &str); 1] = [(NAME, "", "abcdfk", "st")];
pub const ARG_COUNTS: [(&str, i32, i32); 1] = [(NAME, 0, 0)];
pub const USAGE: [(&str, &str); 1] = [(NAME, "[-abcdfk] [-s src-window] [-t dst-window]")];

const NAME: &str = "move-window-or-new-session";

/// The default binding, set before the configuration, which can change it: tmux's
/// `bind -N 'Move the current window' . { command-prompt { move-window -t '%%' } }`
/// with its prompt, running this module's command.
pub fn before_config(srv: &mut Server) {
    srv.bindings.entry("prefix".into()).or_default().insert(".".into(), crate::server::Binding {
        cmd: format!("command-prompt -p '(move-window)' {{ {NAME} -t '%%' }}"),
        repeat: false,
        note: "Move the current window".into(),
    });
}

/// The window being moved.
struct Src {
    sid: SessId,
    idx: u32,
    wid: WinId,
    /// The session's group: switching the client away can destroy the session itself
    /// (destroy-unattached), and the window then leaves the group's other sessions.
    group: Option<u32>,
}

impl Src {
    /// As -s of a command: by ids, which neither quoting nor renumbering changes.
    fn target(&self) -> String {
        format!("${}:@{}", self.sid, self.wid)
    }
}

pub fn command(srv: &mut Server, name: &str, o: &Opts, ctx: &mut Ctx) -> Option<Result<Flow, String>> {
    (name == NAME).then(|| run(srv, o, ctx))
}

fn run(srv: &mut Server, o: &Opts, ctx: &mut Ctx) -> Result<Flow, String> {
    let t = o.get('t');
    let src = srv.resolve_window(ctx, o.get('s'))?;
    let sid = src.sid.ok_or("no current target")?;
    let group = srv.sessions.get(&sid).and_then(|s| s.group);
    let src = Src { sid, idx: src.idx.ok_or("no current target")?, wid: src.wid.ok_or("no current target")?, group };
    let create = o.has('c');
    let follow = create || o.has('f');
    let error = match srv.find_index(ctx, t) {
        Ok((dsid, ..)) if follow => return move_and_follow(srv, o, ctx, &src, dsid),
        // as the command itself, so that its errors and hooks are move-window's
        Ok(_) => return Ok(Flow::Inject(vec![move_window_argv(o, "move-window", o.get('s'), t)], false)),
        Err(e) => e,
    };
    let Some((session, index)) = t.and_then(new_session) else { return Err(error) };
    if srv.get_session(session, t.is_some_and(|t| t.starts_with('='))).is_some() {
        return Err(error);
    }
    if !create {
        let names: Vec<(&str, SessId)> = srv.sessions.values().map(|s| (s.name.as_str(), s.id)).collect();
        let like = similar(session, &names);
        if !like.is_empty() {
            let like: Vec<(String, SessId)> = like.into_iter().map(|(n, id)| (n.to_string(), id)).collect();
            // without a client to ask, a name that may be a typing error makes nothing
            return if offer(srv, o, ctx, &src, session, index, &like) { Ok(Flow::Next) } else { Err(error) };
        }
    }
    create_session(srv, o, ctx, &src, session, index)
}

/// The session name and window index of a -t that names a session which may be made:
/// `name:` or `name:index` (`=` before the name is dropped), or a bare `name` that found
/// neither a window nor a session (cmd_find_get_window tries both). Not a `$` id, a
/// pattern, a window token or number, or a name new-session refuses.
fn new_session(target: &str) -> Option<(&str, Option<u32>)> {
    let Some((session, window)) = target.split_once(':') else {
        // a bare word: an index, a token (!, ^, $, +, -, {last}...), an id or a pane are
        // window targets, not names
        let bare = !target.trim().is_empty()
            && !target.starts_with(['=', '!', '^', '$', '@', '%', '+', '-', '{', '~'])
            && !target.contains('.')
            && !target.bytes().all(|b| b.is_ascii_digit());
        return (bare && !target.contains(['*', '?']) && check_name(target)).then_some((target, None));
    };
    let session = session.strip_prefix('=').unwrap_or(session);
    // no pane (find_index's "can't specify pane here")
    let (window, pane) = window.split_once('.').unwrap_or((window, ""));
    if !pane.is_empty() {
        return None;
    }
    let window = window.strip_prefix('=').unwrap_or(window);
    let index = match window {
        "" => None,
        w if w.bytes().all(|b| b.is_ascii_digit()) => Some(w.parse::<i32>().ok()? as u32),
        _ => return None,
    };
    let usable = !session.is_empty() && !session.starts_with('$') && !session.contains(['*', '?']) && check_name(session);
    usable.then_some((session, index))
}

/// link-window or move-window with this command's flags.
fn move_window_argv(o: &Opts, command: &str, s: Option<&str>, t: Option<&str>) -> Vec<String> {
    let mut argv = vec![command.to_string()];
    argv.extend(['a', 'b', 'd', 'k'].into_iter().filter(|&f| o.has(f)).map(|f| format!("-{f}")));
    for (flag, value) in [("-s", s), ("-t", t)] {
        if let Some(value) = value {
            argv.extend([flag.to_string(), value.to_string()]);
        }
    }
    argv
}

/// The client the command acts for, if one is attached.
fn client(srv: &Server, ctx: &Ctx) -> Option<ClientId> {
    srv.resolve_client(ctx, None).ok().filter(|c| srv.clients.get(c).is_some_and(|c| c.attached))
}

/// move-window into session `dsid`, then the client goes there too (not with -d).
fn move_and_follow(srv: &mut Server, o: &Opts, ctx: &mut Ctx, src: &Src, dsid: SessId) -> Result<Flow, String> {
    let cid = client(srv, ctx).filter(|_| !o.has('d'));
    // Into another session the window is linked first and leaves its own after the
    // client: the move of a session's last window would otherwise detach the client with
    // the session.
    let other = dsid != src.sid;
    let command = if other { "link-window" } else { "move-window" };
    let source = src.target();
    srv.exec(move_window_argv(o, command, Some(o.get('s').unwrap_or(&source)), o.get('t')), ctx)?;
    if let Some(cid) = cid {
        srv.switch_client(cid, dsid);
    }
    if other {
        leave(srv, src);
    }
    if let Some((idx, name)) = landed(srv, dsid, src.wid) {
        message(srv, ctx, &format!("moved window {idx} to session '{name}'"));
    }
    Ok(Flow::Next)
}

/// server_unlink_window: the window leaves the session it was moved from.
/// When the client's switch destroyed that session (destroy-unattached, as code-server's
/// grouped tab sessions set), the window leaves another session of its group instead,
/// as the group would otherwise keep it.
fn leave(srv: &mut Server, src: &Src) {
    let holds = |s: &crate::server::Session| s.links.get(&src.idx) == Some(&src.wid);
    let sid = match srv.sessions.get(&src.sid) {
        Some(s) => holds(s).then_some(src.sid),
        None => src.group.and_then(|g| srv.sessions.values().filter(|s| s.group == Some(g) && holds(s)).min_by_key(|s| s.created).map(|s| s.id)),
    };
    if let Some(sid) = sid {
        srv.unlink(sid, src.idx);
        srv.mark_group_dirty(sid);
    }
}

/// The index of the window in a session, and the session's name.
fn landed(srv: &Server, sid: SessId, wid: WinId) -> Option<(u32, String)> {
    let s = srv.sessions.get(&sid)?;
    let idx = if s.links.get(&s.active) == Some(&wid) { s.active } else { *s.links.iter().find(|(_, w)| **w == wid)?.0 };
    Some((idx, s.name.clone()))
}

fn message(srv: &mut Server, ctx: &Ctx, text: &str) {
    if let Some(cid) = client(srv, ctx) {
        srv.set_message(cid, text);
    }
}

/// A new session holding the moved window alone, at `index` or base-index, started in
/// its active pane's directory. (No window of its own is made first, so no shell starts
/// only to be closed.)
fn create_session(srv: &mut Server, o: &Opts, ctx: &mut Ctx, src: &Src, name: &str, index: Option<u32>) -> Result<Flow, String> {
    let name = clean_name(name);
    let Some(w) = srv.windows.get(&src.wid) else { return Err("no current target".into()) };
    let (cols, rows) = (w.sx, w.sy.saturating_add(srv.status_lines(None)));
    let pane = w.active;
    let cwd = srv.expand(srv.target_for_pane(pane), None, "#{pane_current_path}");
    let cid = client(srv, ctx).filter(|_| !o.has('d'));
    let sid = srv.add_window_session(ctx, name.clone(), cols, rows, Some(cwd).filter(|c| !c.is_empty()), src.wid, index)?;
    if let Some(cid) = cid {
        srv.switch_client(cid, sid);
    }
    leave(srv, src);
    srv.update_session_size(sid);
    if let Some((idx, _)) = landed(srv, sid, src.wid) {
        message(srv, ctx, &format!("created session '{name}' and moved window {idx} there"));
    }
    Ok(Flow::Next)
}

/// The menu of the sessions with names like `name`, and of making it. False where there
/// is no client that can show it.
#[allow(clippy::too_many_arguments)]
fn offer(srv: &mut Server, o: &Opts, ctx: &Ctx, src: &Src, name: &str, index: Option<u32>, like: &[(String, SessId)]) -> bool {
    let Some(cid) = client(srv, ctx).filter(|c| !srv.is_control(*c)) else { return false };
    let flags: String = ['a', 'b', 'd', 'k'].into_iter().filter(|&f| o.has(f)).map(|f| format!(" -{f}")).collect();
    let index = index.map(|i| i.to_string()).unwrap_or_default();
    // a command of an item: not a format (the menu is built here, not by display-menu)
    let item = |name: String, key: String, choice: &str, target: String| MenuItem {
        name,
        key,
        cmd: format!("{NAME} {choice}{flags} -s {} -t {}", crate::cmdparse::quote(&src.target()), crate::cmdparse::quote(&target)),
    };
    // names are drawn as formats are: # is written ##
    let shown = |n: &str| n.replace('#', "##");
    let mut items: Vec<MenuItem> = like.iter().take(9).zip(1..).map(|((n, id), key)| item(shown(n), key.to_string(), "-f", format!("${id}:{index}"))).collect();
    items.push(MenuItem { name: String::new(), key: String::new(), cmd: String::new() });
    items.push(item(format!("Create session '{}'", shown(name)), "n".into(), "-c", format!("={name}:{index}")));
    let title = format!("#[align=centre] no session '{}' ", shown(name));
    let tt = srv.current(&Ctx { client: Some(cid), ..ctx.clone() });
    let (w, h) = Menu::box_size(&title, &items);
    let Some((x, y)) = srv.menu_position(cid, tt, None, Some("C"), Some("C"), w, h) else { return false };
    let Some(wid) = tt.wid.filter(|w| srv.windows.contains_key(w)) else { return false };
    let (wsx, wsy) = srv.windows.get(&wid).map_or((0, 0), |w| (w.sx, w.sy));
    if w > wsx || h > wsy {
        return false;
    }
    let x = x.min(wsx - w);
    let y = y.saturating_sub(srv.client_window_top(cid)).min(wsy - h);
    srv.set_window_menu(wid, Some(Menu::at(title, items, x, y, tt.pane, true, false, Some(0))));
    true
}

/// The sessions whose name is like `name`, the closest first: the same but for case, one
/// the start of the other (of 2 characters or more), or at most 2 edits apart (names of
/// 3 characters or more).
fn similar<'a, T: Copy>(name: &str, sessions: &[(&'a str, T)]) -> Vec<(&'a str, T)> {
    let want: Vec<char> = name.to_lowercase().chars().collect();
    let mut found: Vec<((usize, usize, &str), T)> = sessions
        .iter()
        .filter_map(|&(n, t)| closeness(&want, &n.to_lowercase().chars().collect::<Vec<_>>()).map(|(a, b)| ((a, b, n), t)))
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.into_iter().map(|((_, _, n), t)| (n, t)).collect()
}

/// How like two names in lower case are, less being closer: 0 the same, 1 one edit, 2 one
/// the start of the other, 3 two edits; then the difference in length. None: unlike.
fn closeness(a: &[char], b: &[char]) -> Option<(usize, usize)> {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let more = long.len() - short.len();
    if a == b {
        return Some((0, 0));
    }
    let edits = (short.len() >= 3 && more <= 2).then(|| distance(a, b));
    match edits {
        Some(1) => Some((1, more)),
        _ if short.len() >= 2 && long.starts_with(short) => Some((2, more)),
        Some(2) => Some((3, more)),
        _ => None,
    }
}

/// Damerau-Levenshtein distance (optimal string alignment: a swap of two neighbours is
/// one edit).
fn distance(a: &[char], b: &[char]) -> usize {
    let mut before: Vec<usize> = Vec::new();
    let mut last: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut row = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let same = usize::from(a[i - 1] != b[j - 1]);
            row[j] = (last[j] + 1).min(row[j - 1] + 1).min(last[j - 1] + same);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                row[j] = row[j].min(before[j - 2] + 1);
            }
        }
        before = std::mem::replace(&mut last, row);
    }
    last[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn like<'a>(name: &str, names: &[&'a str]) -> Vec<&'a str> {
        let names: Vec<(&str, ())> = names.iter().map(|n| (*n, ())).collect();
        similar(name, &names).into_iter().map(|n| n.0).collect()
    }

    #[test]
    fn edit_distance() {
        let d = |a: &str, b: &str| distance(&a.chars().collect::<Vec<_>>(), &b.chars().collect::<Vec<_>>());
        assert_eq!(d("project", "project"), 0);
        assert_eq!(d("projet", "project"), 1);
        assert_eq!(d("porject", "project"), 1);
        assert_eq!(d("prjet", "project"), 2);
        assert_eq!(d("", "abc"), 3);
        assert_eq!(d("kitten", "sitting"), 3);
    }

    #[test]
    fn similar_names_closest_first() {
        let names = ["projects-old", "Projet", "project", "prod", "other", "pr", "proje"];
        assert_eq!(like("projet", &names), ["Projet", "proje", "project", "pr"]);
        assert_eq!(like("proj", &names), ["prod", "proje", "Projet", "pr", "project", "projects-old"]);
    }

    #[test]
    fn short_names_are_not_alike() {
        // no distance rule under 3 characters, no start of a name under 2
        assert_eq!(like("ab", &["cd", "a", "xb", "abc"]), ["abc"]);
        assert!(like("1", &["0", "2", "10"]).is_empty());
        assert!(like("work", &["play", "0"]).is_empty());
        assert_eq!(like("Web", &["web"]), ["web"]);
    }

    #[test]
    fn targets_that_may_make_a_session() {
        assert_eq!(new_session("new:"), Some(("new", None)));
        assert_eq!(new_session("=my session:3"), Some(("my session", Some(3))));
        assert_eq!(new_session("a#'\"b:"), Some(("a#'\"b", None)));
        assert_eq!(new_session("new"), Some(("new", None)));
        for t in ["3", ":3", "=new", "!", "^", "$", "+1", "-", "{last}", "@3", "%1", "new.1", "a*", ""," ", "~x", "=:", "$9:", "a*:", "new:name", "new:+1", "new:99999999999", "new:.1", "a\x01:"] {
            assert_eq!(new_session(t), None, "{t:?}");
        }
    }
}
