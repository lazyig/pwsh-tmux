//! ext-catppuccin: the compiled-in catppuccin/tmux theme, applied after the startup
//! configuration.
#![cfg(feature = "ext-catppuccin")]

mod common;
use common::*;

/// The status-right the theme sets: with ext-ai-agents its AI agents' module comes first
/// while an agent waits.
const STATUS_RIGHT: &str = if cfg!(feature = "ext-ai-agents") {
    "#{?ai_waiting,#{E:@catppuccin_status_ai},}#{E:@catppuccin_status_application}#{E:@catppuccin_status_session}"
} else {
    "#{E:@catppuccin_status_application}#{E:@catppuccin_status_session}"
};

/// The window tabs' text: a window's given name, else a program's title, else its
/// automatic name.
const WINDOW_TEXT: &str = if cfg!(feature = "ext-ai-agents") {
    " #{E:@pwsh_tmux_ai_window_mark}#{?automatic-rename,#{?pane_program_title,#{pane_program_title},#W},#W}"
} else {
    " #{?automatic-rename,#{?pane_program_title,#{pane_program_title},#W},#W}"
};

/// catppuccin mocha's base and latte's.
const MOCHA_BASE: &str = "#1e1e2e";
const LATTE_BASE: &str = "#eff1f5";

/// The vendored copy of the theme on disk.
fn vendored() -> String {
    format!("{}/ext/catppuccin", env!("CARGO_MANIFEST_DIR")).replace('\\', "/")
}

/// A configuration file with `text`, for -f.
fn config(name: &str, text: &str) -> String {
    let path = std::env::temp_dir().join(format!("pwsh-tmux-ext-ctp-{name}-{}.conf", std::process::id()));
    std::fs::write(&path, text).unwrap();
    path.to_string_lossy().into_owned()
}

fn show(ctx: &Ctx, name: &str) -> String {
    ctx.ok(&["show-options", "-gqv", name]).trim_end_matches('\n').to_string()
}

/// Every global option (server, session, window), as show-options prints them.
fn all_options(ctx: &Ctx) -> String {
    ["-gs", "-g", "-gw"].iter().map(|f| ctx.ok(&["show-options", f])).collect()
}

#[test]
fn theme_applies_without_a_configuration() {
    let ctx = Ctx::with_ext("ctp");
    ctx.ok(&["new-session", "-d", "-s", "a"]);
    assert_eq!(show(&ctx, "@thm_bg"), MOCHA_BASE);
    assert_eq!(show(&ctx, "@catppuccin_flavor"), "mocha");
    assert_eq!(show(&ctx, "@catppuccin_window_status_style"), "rounded");
    assert_eq!(show(&ctx, "status-left"), "");
    assert_eq!(show(&ctx, "status-right"), STATUS_RIGHT);
    assert_eq!(show(&ctx, "status-right-length"), "100");
    assert_eq!(show(&ctx, "status-left-length"), "100");
    // rounded window tabs
    assert!(show(&ctx, "window-status-format").contains('\u{e0b6}'), "{}", show(&ctx, "window-status-format"));
    assert_eq!(show(&ctx, "@catppuccin_window_text"), WINDOW_TEXT);
    assert_eq!(show(&ctx, "@catppuccin_window_current_text"), WINDOW_TEXT);
    // the modules the status line shows were built from the embedded utils file
    let session = show(&ctx, "@catppuccin_status_session");
    assert!(session.contains("#{E:@catppuccin_session_text}") && session.contains("#[fg=#cdd6f4,bg=#313244]"), "{session}");
    // nothing went wrong while loading it
    assert!(!ctx.ok(&["show-messages"]).contains("pwsh-tmux-builtin:"), "{}", ctx.ok(&["show-messages"]));
}

#[test]
fn a_tab_shows_a_given_name_else_a_programs_title_else_the_automatic_name() {
    let ctx = Ctx::with_ext("ctp-tabs");
    let shell = ctx.ok(&["new-session", "-d", "-s", "a", "-P", "-F", "#{window_id}"]).trim().to_string();
    let mut program = vec!["new-window", "-d", "-t", "a:", "-P", "-F", "#{window_id}"];
    program.extend(shell_argv("sleep 600", "Start-Sleep 600"));
    let program = ctx.ok(&program).trim().to_string();
    let named = ctx.ok(&["new-window", "-d", "-t", "a:", "-n", "notes", "-P", "-F", "#{window_id}"]).trim().to_string();
    let tab = |w: &str| ctx.fmt(w, "#{E:@catppuccin_window_text}");
    ctx.wait_shell_ready(&shell);
    for w in [&shell, &program, &named] {
        ctx.ok(&["select-pane", "-t", w, "-T", "✳ Fix the tests"]);
    }
    // the shell at its prompt: its automatic name, whatever title it set
    let name = ctx.fmt(&shell, "#W");
    assert!(!name.is_empty());
    assert_eq!(tab(&shell), format!(" {name}"));
    assert_eq!(ctx.fmt(&shell, "[#{pane_program_title}]"), "[]");
    // a program's title
    assert_eq!(tab(&program), " ✳ Fix the tests");
    // a name given to the window
    assert_eq!(tab(&named), " notes");
    // given later, and automatic again
    ctx.ok(&["rename-window", "-t", &program, "build"]);
    assert_eq!(tab(&program), " build");
    ctx.ok(&["set-option", "-w", "-t", &program, "automatic-rename", "on"]);
    assert_eq!(tab(&program), " ✳ Fix the tests");
    // without the extensions the variable is not there
    let plain = Ctx::new("ctp-tabs-plain");
    plain.ok(&["new-session", "-d", "-s", "a"]);
    assert_eq!(plain.fmt("a", "[#{pane_program_title}]"), "[]");
}

/// A title an APC string set (a kitty graphics query leaves one) is not a program's: the
/// tab keeps the window's name until a program sets a title.
#[cfg(unix)]
#[test]
fn an_apc_title_is_not_a_programs() {
    let ctx = Ctx::with_ext("ctp-apc");
    ctx.ok(&["new-session", "-d", "-s", "a"]);
    let script = "printf '\\033]2;A task\\007'; while [ ! -e \"$1\" ]; do sleep 0.1; done; printf '\\033_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\\033\\\\'; while [ ! -e \"$2\" ]; do sleep 0.1; done; printf '\\033]2;Next task\\007'; sleep 600";
    let steps: Vec<String> = ["apc", "osc"].iter().map(|s| std::env::temp_dir().join(format!("pwsh-tmux-ext-ctp-apc-{s}-{}", std::process::id())).to_string_lossy().into_owned()).collect();
    for s in &steps {
        let _ = std::fs::remove_file(s);
    }
    ctx.ok(&["new-window", "-d", "-t", "a:5", "--", "sh", "-c", script, "sh", &steps[0], &steps[1]]);
    let title = || ctx.fmt("a:5", "[#{pane_program_title}]");
    wait_for("the title", || title() == "[A task]");
    std::fs::write(&steps[0], "").unwrap();
    wait_for("the APC title", || ctx.fmt("a:5", "#T").starts_with("Gi=31"));
    assert_eq!(title(), "[]");
    assert!(!ctx.fmt("a:5", "#{E:@catppuccin_window_text}").contains("Gi=31"));
    std::fs::write(&steps[1], "").unwrap();
    wait_for("the next title", || title() == "[Next task]");
    for s in &steps {
        let _ = std::fs::remove_file(s);
    }
}

/// A title a program set and left when it ended is not the next program's (Unix: the
/// shell is seen at its prompt as the pty's foreground process group; on Windows the
/// PowerShell prompt marks of ext-defaults tell it).
#[cfg(unix)]
#[test]
fn a_title_left_by_a_program_that_ended_is_not_the_next_ones() {
    let ctx = Ctx::with_ext("ctp-left");
    ctx.ok(&["new-session", "-d", "-s", "a"]);
    ctx.wait_shell_ready("a");
    ctx.ok(&["send-keys", "-t", "a", "-l", "printf '\\033]2;Old task\\033\\\\'"]);
    ctx.ok(&["send-keys", "-t", "a", "Enter"]);
    wait_for("the title", || ctx.fmt("a", "#T") == "Old task");
    // the shell reads keys again: it is at its prompt with that title
    ctx.wait_shell_ready("a");
    ctx.ok(&["send-keys", "-t", "a", "-l", "sleep 600"]);
    ctx.ok(&["send-keys", "-t", "a", "Enter"]);
    wait_for("sleep to run", || ctx.fmt("a", "#{pane_current_command}") == "sleep");
    assert_eq!(ctx.fmt("a", "#T"), "Old task");
    assert_eq!(ctx.fmt("a", "[#{pane_program_title}]"), "[]");
    assert_ne!(ctx.fmt("a", "#{E:@catppuccin_window_text}"), " Old task");
    // a title set while it runs is its own
    ctx.ok(&["select-pane", "-t", "a", "-T", "New task"]);
    assert_eq!(ctx.fmt("a", "[#{pane_program_title}]"), "[New task]");
    assert_eq!(ctx.fmt("a", "#{E:@catppuccin_window_text}"), " New task");
    ctx.ok(&["send-keys", "-t", "a", "C-c"]);
    wait_for("the prompt", || ctx.fmt("a", "#{pane_current_command}") != "sleep");
    // one the shell sets for the command it runs next (as zsh's preexec does: printf is
    // the shell's own), also the same as the title left from before
    for title in ["Next task", "Next task"] {
        ctx.wait_shell_ready("a");
        let line = format!("printf '\\033]2;{title}\\033\\\\'; sleep 600");
        ctx.ok(&["send-keys", "-t", "a", "-l", &line]);
        ctx.ok(&["send-keys", "-t", "a", "Enter"]);
        wait_for("sleep to run", || ctx.fmt("a", "#{pane_current_command}") == "sleep");
        assert_eq!(ctx.fmt("a", "[#{pane_program_title}]"), format!("[{title}]"));
        ctx.ok(&["send-keys", "-t", "a", "C-c"]);
        wait_for("the prompt", || ctx.fmt("a", "#{pane_current_command}") != "sleep");
    }
}

#[test]
fn theme_is_the_same_as_sourcing_the_files() {
    // the built-in files against the same release sourced from disk with the extensions off
    let builtin = Ctx::with_ext("ctp-builtin");
    builtin.ok(&["new-session", "-d", "-s", "a"]);
    let dir = vendored();
    // pwsh-tmux's AI agents' module, next to a copy of catppuccin's utils as it is built in
    let ai = test_temp("ctp-ai-module");
    let ai_module = if cfg!(feature = "ext-ai-agents") {
        std::fs::create_dir_all(ai.join("status")).unwrap();
        std::fs::create_dir_all(ai.join("utils")).unwrap();
        std::fs::copy(format!("{}/ext/ai-agents/catppuccin_ai.conf", env!("CARGO_MANIFEST_DIR")), ai.join("status/ai.conf")).unwrap();
        std::fs::copy(format!("{dir}/utils/status_module.conf"), ai.join("utils/status_module.conf")).unwrap();
        format!("source {}/status/ai.conf\n", ai.to_string_lossy().replace('\\', "/"))
    } else {
        String::new()
    };
    let f = config(
        "disk",
        &format!(
            "set -g mouse on\nset -g base-index 1\nset -ogq @catppuccin_flavor mocha\nset -ogq @catppuccin_window_status_style rounded\nset -ogq @catppuccin_window_text \"{WINDOW_TEXT}\"\nset -ogq @catppuccin_window_current_text \"{WINDOW_TEXT}\"\nsource {dir}/catppuccin_options_tmux.conf\nsource {dir}/catppuccin_tmux.conf\n{ai_module}set -g status-left \"\"\nset -g status-right \"{STATUS_RIGHT}\"\nset -g status-left-length 100\nset -g status-right-length 100\n"
        ),
    );
    let disk = Ctx::new("ctp-disk");
    disk.ok(&["-f", &f, "new-session", "-d", "-s", "a"]);
    let (a, b) = (all_options(&builtin), all_options(&disk));
    // (the ext build may have more defaults than mouse and base-index: compare the theme)
    let theme = |s: &str| s.lines().filter(|l| !l.starts_with("mouse ") && !l.starts_with("base-index ")).map(String::from).collect::<Vec<_>>();
    assert_eq!(theme(&a), theme(&b));
    assert_eq!(builtin.fmt("a", "#{E:status-format[0]}"), disk.fmt("a", "#{E:status-format[0]}"));
    let _ = std::fs::remove_file(f);
}

#[test]
fn theme_renders_on_the_status_line() {
    let ctx = Ctx::with_ext("ctp-render");
    let t = Term::attach(&ctx, &["new-session", "-s", "a"], 100, 20);
    // the rounded window tab and the session module's text on the last row
    t.wait_screen("themed status line", |_| {
        let row = t.row(19);
        row.contains('\u{e0b6}') && row.trim_end().ends_with(" a")
    });
}

/// Where `what` is on the row: its column, and the foreground of its first cell.
#[cfg(feature = "ext-ai-agents")]
fn cell(t: &Term, row: u16, what: &str) -> Option<(u16, String)> {
    let p = t.screen.lock().unwrap();
    let s = p.screen();
    let cols = s.size().1.get();
    let text = |c: u16| s.cell(row, c).map_or(" ", |c| if c.contents().is_empty() { " " } else { c.contents() });
    let at = (0..cols).find(|&c| {
        let tail: String = (c..cols).map(text).collect();
        tail.starts_with(what)
    })?;
    Some((at, format!("{:?}", s.cell(row, at)?.fgcolor())))
}

/// The AI agents' module: shown while an agent waits for the user, with where (each
/// window once, a group's under its first session), peach.
#[cfg(feature = "ext-ai-agents")]
#[test]
fn the_ai_module_says_where_agents_wait() {
    let ctx = Ctx::with_ext("ctp-ai");
    let t = Term::attach(&ctx, &["new-session", "-s", "a"], 120, 20);
    t.wait_screen("themed status line", |_| t.row(19).trim_end().ends_with(" a"));
    ctx.ok(&["new-window", "-d", "-t", "a:5"]);
    ctx.ok(&["new-session", "-d", "-s", "bg"]);
    ctx.ok(&["new-window", "-d", "-t", "bg:3"]);
    // a session grouped with a, named before it
    ctx.ok(&["new-session", "-d", "-t", "a", "-s", "0tab"]);
    // no agent waits: no module
    ctx.ok(&["set", "-p", "-t", "a:5", "@ai_state", "working"]);
    ctx.ok(&["set", "-p", "-t", "bg:3", "@ai_state", "idle"]);
    assert_eq!(ctx.fmt("a", "[#{ai_waiting_where}]"), "[]");
    let icon = '\u{f06a9}';
    assert!(!t.row(19).contains(icon), "{}", t.row(19));
    ctx.ok(&["set", "-p", "-t", "bg:3", "@ai_state", "waiting"]);
    t.wait_screen("one waits", |_| t.row(19).contains(" bg:3") && t.row(19).contains(icon));
    ctx.ok(&["set", "-p", "-t", "a:5", "@ai_state", "waiting"]);
    t.wait_screen("two wait", |_| t.row(19).contains(" a:5 bg:3"));
    assert_eq!(ctx.fmt("0tab", "#{ai_waiting_where}"), "a:5 bg:3");
    assert!(!t.row(19).contains("waiting") && !t.row(19).contains("0tab:"), "{}", t.row(19));
    // peach (mocha's #fab387)
    assert!(ctx.fmt("a", "#{E:@catppuccin_status_ai}").contains("#fab387"), "{}", ctx.fmt("a", "#{E:@catppuccin_status_ai}"));
    ctx.ok(&["set", "-p", "-t", "a:5", "@ai_state", "idle"]);
    ctx.ok(&["set", "-pu", "-t", "bg:3", "@ai_state"]);
    t.wait_screen("no module", |_| !t.row(19).contains(icon) && !t.row(19).contains("a:5"));
}

/// The window tabs mark the windows where an agent waits or works, current or not, and
/// the rest of the tab keeps its colour.
#[cfg(feature = "ext-ai-agents")]
#[test]
fn window_tabs_mark_where_agents_wait_and_work() {
    const WAITS: &str = "\u{f02d7} ";
    const WORKS: &str = "\u{f051f} ";
    for style in ["rounded", "basic"] {
        let ctx = Ctx::with_ext(&format!("ctp-mark-{style}"));
        let f = config(&format!("mark-{style}"), &format!("set -g @catppuccin_window_status_style {style}\n"));
        let t = Term::attach(&ctx, &["-f", &f, "new-session", "-s", "a", "-n", "one"], 120, 20);
        t.wait_screen("themed status line", |_| t.row(19).trim_end().ends_with(" a"));
        // (so that only a change redraws the status line)
        ctx.ok(&["set", "-g", "status-interval", "0"]);
        ctx.ok(&["new-window", "-d", "-t", "a:2", "-n", "two"]);
        ctx.ok(&["split-window", "-d", "-t", "a:2"]);
        t.wait_screen("both tabs", |_| t.row(19).contains("one") && t.row(19).contains("two"));
        let plain = |name: &str| cell(&t, 19, name).unwrap().1;
        let (one, two) = (plain("one"), plain("two"));
        let panes: Vec<String> = ctx.ok(&["list-panes", "-t", "a:2", "-F", "#{pane_id}"]).lines().map(str::to_string).collect();
        let state = || ctx.fmt("a:2", "[#{window_ai_state}]");
        assert_eq!(state(), "[]");
        ctx.ok(&["set", "-p", "-t", &panes[0], "@ai_state", "idle"]);
        assert_eq!(state(), "[idle]");
        ctx.ok(&["set", "-p", "-t", &panes[1], "@ai_state", "working"]);
        assert_eq!(state(), "[working]");
        t.wait_screen("the working mark", |_| t.row(19).contains(&format!("{WORKS}two")));
        let working = cell(&t, 19, WORKS).unwrap().1;
        assert_eq!(plain("two"), two, "{style}");
        // the current window, waiting over another pane's working
        ctx.ok(&["set", "-p", "-t", "a:1", "@ai_state", "waiting"]);
        t.wait_screen("the waiting mark", |_| t.row(19).contains(&format!("{WAITS}one")));
        let waiting = cell(&t, 19, WAITS).unwrap().1;
        assert_eq!(plain("one"), one, "{style}");
        assert!(waiting != working && waiting != one && working != two, "{waiting} {working} {one}");
        ctx.ok(&["set", "-p", "-t", &panes[0], "@ai_state", "waiting"]);
        assert_eq!(state(), "[waiting]");
        t.wait_screen("the other window waits", |_| t.row(19).contains(&format!("{WAITS}two")));
        assert_eq!(ctx.ok(&["list-windows", "-t", "a", "-F", "#{window_ai_state}"]), "waiting\nwaiting\n");
        // idle and done: no mark
        for p in &panes {
            ctx.ok(&["set", "-p", "-t", p, "@ai_state", "done"]);
        }
        assert_eq!(state(), "[idle]");
        ctx.ok(&["set", "-pu", "-t", "a:1", "@ai_state"]);
        t.wait_screen("no marks", |_| !t.row(19).contains('\u{f02d7}') && !t.row(19).contains('\u{f051f}'));
        // a window text of one's own takes the mark with the option
        ctx.ok(&["set", "-p", "-t", "a:1", "@ai_state", "waiting"]);
        assert!(ctx.fmt("a:1", "#{E:@pwsh_tmux_ai_window_mark}").contains(WAITS));
        let _ = std::fs::remove_file(f);
    }
}

#[test]
fn configuration_choices_are_kept() {
    let ctx = Ctx::with_ext("ctp-choices");
    let f = config("choices", "set -g @catppuccin_flavor latte\nset -g status-left mine\nset -g @catppuccin_window_status_style basic\n");
    ctx.ok(&["-f", &f, "new-session", "-d", "-s", "a"]);
    assert_eq!(show(&ctx, "@thm_bg"), LATTE_BASE);
    assert_eq!(show(&ctx, "status-left"), "mine");
    // the rest of the status line is still the theme's
    assert_eq!(show(&ctx, "status-left-length"), "100");
    assert_eq!(show(&ctx, "status-right"), STATUS_RIGHT);
    assert!(!show(&ctx, "window-status-format").contains('\u{e0b6}'));
    let _ = std::fs::remove_file(f);
}

#[test]
fn theme_none_turns_it_off() {
    let ctx = Ctx::with_ext("ctp-none");
    let f = config("none", "set -g @pwsh_tmux_theme none\n");
    ctx.ok(&["-f", &f, "new-session", "-d", "-s", "a"]);
    assert_eq!(show(&ctx, "@thm_bg"), "");
    assert_eq!(show(&ctx, "status-left"), "[#{session_name}] ");
    assert_eq!(show(&ctx, "window-status-format"), "#I:#W#{?window_flags,#{window_flags}, }");
    let _ = std::fs::remove_file(f);
}

#[test]
fn a_configuration_that_loads_catppuccin_itself_is_left_alone() {
    // (as a configuration that sources its own copy: its palette is set)
    let ctx = Ctx::with_ext("ctp-own");
    let f = config("own", "set -g @thm_bg '#000000'\n");
    ctx.ok(&["-f", &f, "new-session", "-d", "-s", "a"]);
    assert_eq!(show(&ctx, "@thm_bg"), "#000000");
    assert_eq!(show(&ctx, "@catppuccin_flavor"), "");
    assert_eq!(show(&ctx, "status-left"), "[#{session_name}] ");
    let _ = std::fs::remove_file(f);
}

#[test]
fn a_palette_set_by_hand_is_left_alone() {
    // (a configuration with a theme of its own: catppuccin's colours as @thm_* options,
    // but no @thm_bg and tmux's window tabs)
    let ctx = Ctx::with_ext("ctp-palette");
    let f = config("palette", "set -g @thm_base '#1e1e2e'\nset -g @thm_mauve '#cba6f7'\nset -g status-left 'mine'\n");
    ctx.ok(&["-f", &f, "new-session", "-d", "-s", "a"]);
    assert_eq!(show(&ctx, "@thm_mauve"), "#cba6f7");
    assert_eq!(show(&ctx, "@catppuccin_flavor"), "");
    assert_eq!(show(&ctx, "window-status-format"), "#I:#W#{?window_flags,#{window_flags}, }");
    assert_eq!(show(&ctx, "status-right-length"), "40");
    let _ = std::fs::remove_file(f);
}

#[test]
fn own_window_tabs_are_left_alone() {
    let ctx = Ctx::with_ext("ctp-tabs");
    let f = config("tabs", "set -wg window-status-current-format '#[bold]#I #W'\n");
    ctx.ok(&["-f", &f, "new-session", "-d", "-s", "a"]);
    assert_eq!(show(&ctx, "window-status-current-format"), "#[bold]#I #W");
    assert_eq!(show(&ctx, "window-status-format"), "#I:#W#{?window_flags,#{window_flags}, }");
    assert_eq!(show(&ctx, "@thm_bg"), "");
    assert_eq!(show(&ctx, "status-left"), "[#{session_name}] ");
    let _ = std::fs::remove_file(f);
}

#[test]
fn no_ext_has_no_theme_and_no_builtin_files() {
    let ctx = Ctx::new("ctp-off");
    ctx.ok(&["new-session", "-d", "-s", "a"]);
    assert_eq!(show(&ctx, "@thm_bg"), "");
    assert_eq!(show(&ctx, "status-left"), "[#{session_name}] ");
    assert!(ctx.fails(&["source-file", "pwsh-tmux-builtin:/catppuccin/catppuccin_tmux.conf"]).contains("No such file or directory"));
}

#[test]
fn builtin_files_can_be_sourced() {
    let ctx = Ctx::with_ext("ctp-source");
    let f = config("source", "set -g @pwsh_tmux_theme none\n");
    ctx.ok(&["-f", &f, "new-session", "-d", "-s", "a"]);
    assert_eq!(show(&ctx, "@thm_bg"), "");
    // a theme file read by hand, relative parts and all
    ctx.ok(&["source-file", "pwsh-tmux-builtin:/catppuccin/status/../themes/catppuccin_frappe_tmux.conf"]);
    assert_eq!(show(&ctx, "@thm_bg"), "#303446");
    assert!(ctx.fails(&["source-file", "pwsh-tmux-builtin:/catppuccin/nope.conf"]).contains("No such file or directory: pwsh-tmux-builtin:/catppuccin/nope.conf"));
    ctx.ok(&["source-file", "-q", "pwsh-tmux-builtin:/catppuccin/nope.conf"]);
    let _ = std::fs::remove_file(f);
}
