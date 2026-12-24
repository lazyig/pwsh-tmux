//! ext-catppuccin: the catppuccin/tmux theme (v2.3.2, vendored unchanged in
//! `ext/catppuccin`), applied after the startup configuration like a TPM plugin.
//!
//! The theme's files are compiled in and read by `source-file` under
//! `pwsh-tmux-builtin:/catppuccin/` (see `super::builtin_file`), so their own
//! `source -F "#{d:current_file}/..."` lines find each other with no files on disk, on
//! every OS.

use crate::options::{self, Options};
use crate::server::{Pane, PaneId, Server};
use std::collections::HashMap;

/// catppuccin's directory under the builtin root.
const DIR: &str = "pwsh-tmux-builtin:/catppuccin";

/// The theme's files, by their path under the builtin root.
pub const FILES: &[(&str, &str)] = &[
    ("catppuccin/catppuccin_options_tmux.conf", include_str!("../../ext/catppuccin/catppuccin_options_tmux.conf")),
    ("catppuccin/catppuccin_tmux.conf", include_str!("../../ext/catppuccin/catppuccin_tmux.conf")),
    ("catppuccin/themes/catppuccin_frappe_tmux.conf", include_str!("../../ext/catppuccin/themes/catppuccin_frappe_tmux.conf")),
    ("catppuccin/themes/catppuccin_latte_tmux.conf", include_str!("../../ext/catppuccin/themes/catppuccin_latte_tmux.conf")),
    ("catppuccin/themes/catppuccin_macchiato_tmux.conf", include_str!("../../ext/catppuccin/themes/catppuccin_macchiato_tmux.conf")),
    ("catppuccin/themes/catppuccin_mocha_tmux.conf", include_str!("../../ext/catppuccin/themes/catppuccin_mocha_tmux.conf")),
    ("catppuccin/status/application.conf", include_str!("../../ext/catppuccin/status/application.conf")),
    ("catppuccin/status/battery.conf", include_str!("../../ext/catppuccin/status/battery.conf")),
    ("catppuccin/status/clima.conf", include_str!("../../ext/catppuccin/status/clima.conf")),
    ("catppuccin/status/cpu.conf", include_str!("../../ext/catppuccin/status/cpu.conf")),
    ("catppuccin/status/date_time.conf", include_str!("../../ext/catppuccin/status/date_time.conf")),
    ("catppuccin/status/directory.conf", include_str!("../../ext/catppuccin/status/directory.conf")),
    ("catppuccin/status/gitmux.conf", include_str!("../../ext/catppuccin/status/gitmux.conf")),
    ("catppuccin/status/host.conf", include_str!("../../ext/catppuccin/status/host.conf")),
    ("catppuccin/status/kube.conf", include_str!("../../ext/catppuccin/status/kube.conf")),
    ("catppuccin/status/load.conf", include_str!("../../ext/catppuccin/status/load.conf")),
    ("catppuccin/status/pomodoro_plus.conf", include_str!("../../ext/catppuccin/status/pomodoro_plus.conf")),
    ("catppuccin/status/ram.conf", include_str!("../../ext/catppuccin/status/ram.conf")),
    ("catppuccin/status/session.conf", include_str!("../../ext/catppuccin/status/session.conf")),
    ("catppuccin/status/uptime.conf", include_str!("../../ext/catppuccin/status/uptime.conf")),
    ("catppuccin/status/user.conf", include_str!("../../ext/catppuccin/status/user.conf")),
    ("catppuccin/status/weather.conf", include_str!("../../ext/catppuccin/status/weather.conf")),
    ("catppuccin/utils/status_module.conf", include_str!("../../ext/catppuccin/utils/status_module.conf")),
    // pwsh-tmux's own module (ext-ai-agents), next to catppuccin's so that its
    // `#{d:current_file}/../utils/status_module.conf` is catppuccin's
    #[cfg(feature = "ext-ai-agents")]
    ("catppuccin/status/ai.conf", include_str!("../../ext/ai-agents/catppuccin_ai.conf")),
];

// ---- what the theme sets ---------------------------------------------------------------
// The defaults below are the whole of pwsh-tmux's own choices; everything else is
// catppuccin's. They are modelled on a macOS setup (mocha, rounded windows, an empty
// status-left and the application and session modules on the right).

/// A window's tab text: the name a window was given (`rename-window`, `new-window -n`:
/// automatic-rename is off), else the title a program in its active pane set
/// ([`program_title`], such as Claude Code's task), else its automatic name.
/// catppuccin's own is #T, the pane title, which does not change when the window is
/// renamed and is the host name, or the shell's own title, while nothing else set one.
/// With ext-ai-agents the mark of an agent in the window comes before it
/// (`@pwsh_tmux_ai_window_mark`, set by the `ai` module's file).
#[cfg(feature = "ext-ai-agents")]
const WINDOW_TEXT: &str = " #{E:@pwsh_tmux_ai_window_mark}#{?automatic-rename,#{?pane_program_title,#{pane_program_title},#W},#W}";
#[cfg(not(feature = "ext-ai-agents"))]
const WINDOW_TEXT: &str = " #{?automatic-rename,#{?pane_program_title,#{pane_program_title},#W},#W}";

/// Theme options set before catppuccin's option file, each only if the configuration
/// left it unset (`set -ogq`).
const OPTION_DEFAULTS: &[(&str, &str)] = &[
    ("@catppuccin_flavor", "mocha"),
    ("@catppuccin_window_status_style", "rounded"),
    ("@catppuccin_window_text", WINDOW_TEXT),
    ("@catppuccin_window_current_text", WINDOW_TEXT),
];

/// What the theme keeps of each pane, to tell a title the running program set from one
/// left from before it.
#[derive(Default)]
pub struct State {
    seen: HashMap<PaneId, Seen>,
}

#[derive(Default)]
struct Seen {
    /// Counts the titles set (also one set again the same, and one set by a command).
    sets: u64,
    /// The title when last counted.
    title: String,
    /// The count while the shell was last at its prompt: a title not set since is left
    /// from before the program running now (its prompt's, or one a program that ended
    /// left).
    at_prompt: Option<u64>,
    /// The pane's OSC 133 prompt marks counted when last seen.
    prompts: u64,
}

/// Whether the pane's shell (a pane started with no command) is at its prompt: it is
/// the pty's foreground process group (Unix), or the last lookup found no program under
/// it (Windows, about once a second).
fn at_prompt(p: &Pane) -> bool {
    let shell = p.track.argv.is_empty() && p.dead.is_none();
    #[cfg(unix)]
    {
        shell && p.pid.is_some_and(|pid| p.fg_pgrp() == Some(pid as i32))
    }
    #[cfg(not(unix))]
    {
        shell && !p.runs_child
    }
}

/// `#{pane_program_title}`: the pane's title while a program other than its shell runs
/// and has set one ([`program_title`]), else empty. A title not set since its shell was
/// last at its prompt is left from before (the shell's own, or one a program that ended
/// left): it is not the running program's. Nor is one an APC string set.
pub fn format_var(srv: &Server, name: &str, pane: Option<PaneId>) -> Option<String> {
    if name != "pane_program_title" {
        return None;
    }
    let title = pane.and_then(|id| Some((id, srv.panes.get(&id)?))).and_then(|(id, p)| {
        // (a title set by a command, select-pane -T, since the last read is new)
        let left = srv.ext.catppuccin.seen.get(&id).is_some_and(|s| s.title == p.title && s.at_prompt == Some(s.sets));
        // (one an APC string set, such as a kitty graphics query, is not a title a program
        // gave itself)
        let apc = p.parser.callbacks().apc_title.as_ref() == Some(&p.title);
        program_title(&p.title, &srv.host, &p.track.shell, at_prompt(p) || left || apc).map(str::to_string)
    });
    Some(title.unwrap_or_default())
}

/// After a read (`title_set`: it set a title): counts the title, and notes the count
/// while the shell is at its prompt.
///
/// On Unix that is a read while the shell is the pty's foreground process group, as it
/// was before the read: a title the read set may be the next command's (zsh's preexec
/// sets one before the command takes the terminal), and is not counted as the prompt's
/// until a later read (the keys typed at the next prompt echo). On every platform also a
/// read with an OSC 133 A prompt mark (Windows PowerShell's with ext-defaults, or any
/// shell's that sends them), as it is after the read: the prompt is drawn after what the
/// program that ended set.
pub fn pane_read(srv: &mut Server, id: PaneId, title_set: bool) {
    let Some(p) = srv.panes.get(&id) else { return };
    if !p.track.argv.is_empty() {
        return;
    }
    let prompts = p.parser.callbacks().osc.prompts;
    let shell = cfg!(unix) && at_prompt(p);
    let n = srv.panes.len();
    let state = &mut srv.ext.catppuccin.seen;
    let s = state.entry(id).or_default();
    let before = s.sets;
    if title_set || s.title != p.title {
        s.sets += 1;
        s.title.clone_from(&p.title);
    }
    if shell {
        s.at_prompt = Some(before);
    }
    if prompts != s.prompts {
        s.prompts = prompts;
        s.at_prompt = Some(s.sets);
    }
    // (panes that have gone)
    if state.len() > n {
        state.retain(|id, _| srv.panes.contains_key(id));
    }
}

/// The title a program set, for a window's tab: none while the shell is at its prompt
/// or the title is left from before (`hide`; what a shell sets, such as `user@host:~/dir`,
/// says less than the window's name), none while the title is still a pane's first one,
/// the host name, or the console's own, the shell's path (Windows:
/// `C:\...\powershell.exe`, also after `Administrator: `).
fn program_title<'a>(title: &'a str, host: &str, shell: &str, hide: bool) -> Option<&'a str> {
    let stem = |s: &str| {
        let file = s.rsplit(['\\', '/']).next().unwrap_or(s).to_ascii_lowercase();
        file.strip_suffix(".exe").map(str::to_string).unwrap_or(file)
    };
    let console = title.contains('\\') && !shell.is_empty() && stem(title) == stem(shell);
    (!hide && !title.is_empty() && title != host && !console).then_some(title)
}

/// Status line options set after the theme, each only while it still has tmux's
/// default value (a configuration that set it keeps its own). With ext-ai-agents the
/// right side starts with the AI agents' module while an agent waits for the user.
const STATUS_DEFAULTS: &[(&str, &str)] = &[
    ("status-left", ""),
    #[cfg(feature = "ext-ai-agents")]
    ("status-right", "#{?ai_waiting,#{E:@catppuccin_status_ai},}#{E:@catppuccin_status_application}#{E:@catppuccin_status_session}"),
    #[cfg(not(feature = "ext-ai-agents"))]
    ("status-right", "#{E:@catppuccin_status_application}#{E:@catppuccin_status_session}"),
    ("status-left-length", "100"),
    ("status-right-length", "100"),
];

/// Window options a theme of its own sets: a configuration that changed one from tmux's
/// default keeps its window tabs, and gets no theme.
const OWN_THEME_WINDOW_OPTIONS: &[&str] = &["window-status-format", "window-status-current-format"];

/// The commands that apply the theme after the startup configuration, or none when the
/// configuration turned it off (`@pwsh_tmux_theme none`) or has a theme of its own (see
/// [`has_own_theme`]).
pub fn after_config(srv: &Server) -> Vec<Vec<String>> {
    // (`set -s @pwsh_tmux_theme none` counts too)
    if super::is_off(srv.opts_server.get("@pwsh_tmux_theme")) || has_own_theme(&[&srv.opts_server, &srv.opts_session, &srv.opts_window]) {
        return Vec::new();
    }
    theme_commands(&srv.opts_session)
}

/// Whether the configuration has a theme of its own: it set a catppuccin palette option
/// (`@thm_*`, by loading catppuccin itself or by hand) in any of the global `options`, or
/// changed the window tab formats from tmux's defaults.
fn has_own_theme(options: &[&Options]) -> bool {
    let palette = options.iter().any(|o| o.0.keys().any(|k| k.starts_with("@thm_")));
    let tabs = options.iter().any(|o| {
        OWN_THEME_WINDOW_OPTIONS.iter().any(|name| {
            let default = options::def(name).map(|d| d.default);
            o.get(name).is_some_and(|v| Some(v) != default)
        })
    });
    palette || tabs
}

/// [`after_config`] for the global session options (where `set -g` puts user options
/// and the status line's).
fn theme_commands(global: &Options) -> Vec<Vec<String>> {
    if super::is_off(global.get("@pwsh_tmux_theme")) {
        return Vec::new();
    }
    let argv = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<String>>();
    let mut cmds = Vec::new();
    for (name, value) in OPTION_DEFAULTS {
        cmds.push(argv(&["set-option", "-ogq", name, value]));
    }
    // what catppuccin.tmux (its TPM entry point) does
    for file in ["catppuccin_options_tmux.conf", "catppuccin_tmux.conf"] {
        cmds.push(argv(&["source-file", &format!("{DIR}/{file}")]));
    }
    // and the AI agents' module, as a module of catppuccin's own
    if cfg!(feature = "ext-ai-agents") {
        cmds.push(argv(&["source-file", &format!("{DIR}/status/ai.conf")]));
    }
    // (catppuccin sets none of these, so they can be checked now)
    for (name, value) in STATUS_DEFAULTS {
        let default = options::def(name).map(|d| d.default);
        if default.is_some() && global.get(name) == default {
            cmds.push(argv(&["set-option", "-g", name, value]));
        }
    }
    cmds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_the_release() {
        // catppuccin's, and pwsh-tmux's own AI agents' module
        let own = usize::from(cfg!(feature = "ext-ai-agents"));
        assert_eq!(FILES.len(), 2 + 4 + 16 + 1 + own);
        for (name, text) in FILES {
            assert!(name.starts_with("catppuccin/") && !text.is_empty(), "{name}");
        }
        // every file the theme sources is compiled in
        let main = FILES.iter().find(|f| f.0 == "catppuccin/catppuccin_tmux.conf").unwrap().1;
        for line in main.lines().filter_map(|l| l.trim().strip_prefix("source -F \"#{d:current_file}/")) {
            let path = line.trim_end_matches('"');
            if path.contains("#{") {
                continue;
            }
            assert!(FILES.iter().any(|f| f.0 == format!("catppuccin/{path}")), "{path}");
        }
        assert!(FILES.iter().any(|f| f.0 == "catppuccin/themes/catppuccin_mocha_tmux.conf"));
        assert!(FILES.iter().any(|f| f.0 == "catppuccin/utils/status_module.conf"));
        assert_eq!(DIR, format!("{}catppuccin", super::super::BUILTIN_ROOT));
    }

    #[test]
    fn builtin_lookup_resolves_relative_paths() {
        let found = super::super::builtin_file("pwsh-tmux-builtin:/catppuccin/status/../utils/status_module.conf");
        let (name, text) = found.unwrap().unwrap();
        assert_eq!(name, "pwsh-tmux-builtin:/catppuccin/utils/status_module.conf");
        assert!(text.contains("@_ctp_connect_style"));
        assert!(super::super::builtin_file("pwsh-tmux-builtin:/catppuccin/nope.conf").unwrap().is_err());
        assert!(super::super::builtin_file("/etc/catppuccin_tmux.conf").is_none());
    }

    #[test]
    fn status_defaults_only_replace_tmux_defaults() {
        // the set-option of `name`: its value
        let set = |cmds: &[Vec<String>], name: &str| cmds.iter().find(|c| c[0] == "set-option" && c.get(2).map(String::as_str) == Some(name)).map(|c| c[3].clone());
        let mut global = Options::defaults(options::Scope::Session);
        let cmds = theme_commands(&global);
        assert_eq!(set(&cmds, "status-left").as_deref(), Some(""));
        assert_eq!(set(&cmds, "@catppuccin_flavor").as_deref(), Some("mocha"));
        assert!(cmds.iter().any(|c| c[0] == "source-file" && c[1] == "pwsh-tmux-builtin:/catppuccin/catppuccin_tmux.conf"));
        assert_eq!(set(&cmds, "@catppuccin_window_text").as_deref(), Some(WINDOW_TEXT));
        assert_eq!(set(&cmds, "@catppuccin_window_current_text").as_deref(), Some(WINDOW_TEXT));
        global.set("status-left", "mine".into());
        let cmds = theme_commands(&global);
        assert_eq!(set(&cmds, "status-left"), None);
        assert!(set(&cmds, "status-right").is_some());
        global.set("@pwsh_tmux_theme", "none".into());
        assert!(theme_commands(&global).is_empty());
    }

    #[test]
    fn a_program_title_is_one_a_program_set() {
        let t = |title, at_prompt| program_title(title, "box", "/bin/zsh", at_prompt);
        assert_eq!(t("✳ Fix the tests", false), Some("✳ Fix the tests"));
        assert_eq!(t("vim notes.txt", false), Some("vim notes.txt"));
        // the shell at its prompt, whatever it set
        assert_eq!(t("me@box:~/src", true), None);
        // still the first title, or none
        assert_eq!(t("box", false), None);
        assert_eq!(t("", false), None);
        // the console's own title on Windows: the shell's path
        let w = |title| program_title(title, "BOX", "powershell.exe", false);
        assert_eq!(w(r"C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe"), None);
        assert_eq!(w(r"Administrator: C:\WINDOWS\System32\WindowsPowerShell\v1.0\PowerShell.EXE"), None);
        assert_eq!(program_title(r"C:\Program Files\PowerShell\7\pwsh.exe", "BOX", r"C:\Program Files\PowerShell\7\pwsh.exe", false), None);
        assert_eq!(w(r"C:\tools\python.exe"), Some(r"C:\tools\python.exe"));
        assert_eq!(w("✳ Fix the tests"), Some("✳ Fix the tests"));
    }

    #[test]
    fn a_theme_of_its_own_is_left_alone() {
        let server = Options::defaults(options::Scope::Server);
        let session = Options::defaults(options::Scope::Session);
        let window = Options::defaults(options::Scope::Window);
        assert!(!has_own_theme(&[&server, &session, &window]));
        // catppuccin loaded by the configuration, or a palette set by hand (no @thm_bg)
        for (name, value) in [("@thm_bg", "#1e1e2e"), ("@thm_mauve", "#cba6f7")] {
            for i in 0..3 {
                let mut sets = [server.clone(), session.clone(), window.clone()];
                sets[i].set(name, value.into());
                assert!(has_own_theme(&[&sets[0], &sets[1], &sets[2]]), "{name} in {i}");
            }
        }
        // its own window tabs
        for name in OWN_THEME_WINDOW_OPTIONS {
            let mut w = window.clone();
            w.set(name, "#I #W".into());
            assert!(has_own_theme(&[&server, &session, &w]), "{name}");
            // set again to tmux's default: no theme of its own
            w.set(name, options::def(name).unwrap().default.to_string());
            assert!(!has_own_theme(&[&server, &session, &w]), "{name}");
        }
        // other user options and the status line alone are not a theme
        let mut s = session.clone();
        s.set("@catppuccin_flavor", "latte".into());
        s.set("@thmx", "1".into());
        s.set("status-left", "mine".into());
        assert!(!has_own_theme(&[&server, &s, &window]));
    }
}
