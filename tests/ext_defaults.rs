//! ext-defaults: option defaults that differ from tmux's (mouse on, base-index 1), under
//! the startup configuration's settings.
#![cfg(feature = "ext-defaults")]

mod common;
use common::*;

/// A configuration file with `text`, for -f.
fn config(name: &str, text: &str) -> String {
    let path = std::env::temp_dir().join(format!("pwsh-tmux-ext-defaults-{name}-{}.conf", std::process::id()));
    std::fs::write(&path, text).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn windows_start_at_one_and_the_mouse_is_on() {
    // no configuration (the empty test home): the first window of the first session,
    // made by the client's command after the configuration, is 1
    let ctx = Ctx::with_ext("ext-defaults");
    ctx.ok(&["new-session", "-d", "-s", "a"]);
    assert_eq!(ctx.fmt("a", "#{window_index}"), "1");
    assert_eq!(ctx.ok(&["show-options", "-gv", "mouse"]), "on\n");
    assert_eq!(ctx.ok(&["show-options", "-gv", "base-index"]), "1\n");
    // panes keep tmux's numbering
    assert_eq!(ctx.ok(&["show-options", "-gv", "pane-base-index"]), "0\n");
    ctx.ok(&["new-window", "-d", "-t", "a"]);
    assert_eq!(ctx.ok(&["list-windows", "-t", "a", "-F", "#{window_index}"]), "1\n2\n");
}

#[test]
fn the_configuration_overrides_them() {
    let ctx = Ctx::with_ext("ext-defaults-cfg");
    let f = config("zero", "set -g base-index 0\nset -g mouse off\n");
    ctx.ok(&["-f", &f, "new-session", "-d", "-s", "a"]);
    assert_eq!(ctx.fmt("a", "#{window_index}"), "0");
    assert_eq!(ctx.ok(&["show-options", "-gv", "mouse"]), "off\n");
    let _ = std::fs::remove_file(f);
}

#[test]
fn no_ext_keeps_tmux_defaults() {
    // Ctx::new: PWSH_TMUX_NO_EXT=1, as for every other test
    let ctx = Ctx::new("ext-defaults-off");
    ctx.ok(&["new-session", "-d", "-s", "a"]);
    assert_eq!(ctx.fmt("a", "#{window_index}"), "0");
    assert_eq!(ctx.ok(&["show-options", "-gv", "base-index"]), "0\n");
}
