//! ext-catppuccin: the catppuccin/tmux theme (v2.3.2, vendored unchanged in
//! `ext/catppuccin`), applied after the startup configuration like a TPM plugin.
//!
//! The theme's files are compiled in and read by `source-file` under
//! `pwsh-tmux-builtin:/catppuccin/` (see `super::builtin_file`), so their own
//! `source -F "#{d:current_file}/..."` lines find each other with no files on disk, on
//! every OS.

use crate::options::{self, Options};
use crate::server::Server;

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

/// Theme options set before catppuccin's option file, each only if the configuration
/// left it unset (`set -ogq`).
const OPTION_DEFAULTS: &[(&str, &str)] = &[
    ("@catppuccin_flavor", "mocha"),
    ("@catppuccin_window_status_style", "rounded"),
];

/// On Windows also these: catppuccin's window text is #T, the pane title, which there is
/// the full path of powershell.exe; the window name reads better. (On Unix #T stays: it
/// shows what a program titles its terminal, such as Claude Code's task.)
const WINDOWS_OPTION_DEFAULTS: &[(&str, &str)] = &[
    ("@catppuccin_window_text", " #W"),
    ("@catppuccin_window_current_text", " #W"),
];

/// Status line options set after the theme, each only while it still has tmux's
/// default value (a configuration that set it keeps its own). With ext-ai-agents the
/// right side starts with the AI agents' module while the server has agents.
const STATUS_DEFAULTS: &[(&str, &str)] = &[
    ("status-left", ""),
    #[cfg(feature = "ext-ai-agents")]
    ("status-right", "#{?ai_agents,#{E:@catppuccin_status_ai},}#{E:@catppuccin_status_application}#{E:@catppuccin_status_session}"),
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
    theme_commands(&srv.opts_session, cfg!(windows))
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
/// and the status line's), with `windows` for the Windows defaults.
fn theme_commands(global: &Options, windows: bool) -> Vec<Vec<String>> {
    if super::is_off(global.get("@pwsh_tmux_theme")) {
        return Vec::new();
    }
    let argv = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<String>>();
    let mut cmds = Vec::new();
    let extra: &[(&str, &str)] = if windows { WINDOWS_OPTION_DEFAULTS } else { &[] };
    for (name, value) in OPTION_DEFAULTS.iter().chain(extra) {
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
        let cmds = theme_commands(&global, false);
        assert_eq!(set(&cmds, "status-left").as_deref(), Some(""));
        assert_eq!(set(&cmds, "@catppuccin_flavor").as_deref(), Some("mocha"));
        assert!(cmds.iter().any(|c| c[0] == "source-file" && c[1] == "pwsh-tmux-builtin:/catppuccin/catppuccin_tmux.conf"));
        assert_eq!(set(&cmds, "@catppuccin_window_text"), None);
        assert_eq!(set(&theme_commands(&global, true), "@catppuccin_window_text").as_deref(), Some(" #W"));
        global.set("status-left", "mine".into());
        let cmds = theme_commands(&global, false);
        assert_eq!(set(&cmds, "status-left"), None);
        assert!(set(&cmds, "status-right").is_some());
        global.set("@pwsh_tmux_theme", "none".into());
        assert!(theme_commands(&global, false).is_empty());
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
