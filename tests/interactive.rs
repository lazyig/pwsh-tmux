//! Attached-client behaviour: keys, prompts, modes, overlays and the mouse.

mod common;
use common::*;
use std::time::Duration;

fn start(ctx: &Ctx, name: &str) -> Term {
    let t = Term::attach(ctx, &["new-session", "-s", name], 100, 30);
    t.wait_screen("status line", |s| s.contains(&format!("[{name}]")));
    ctx.wait_prompt(name);
    t
}

/// Gives the session's pane a title of its own that a program cannot change: the title a
/// console starts with depends on who runs the test (on Windows an elevated session has
/// "Administrator: " or "관리자: " before it, wide characters that shift every column
/// of a row that shows the title: the status line, a pane border), and a shell sets it
/// when it starts (OSC 0/2).
fn fix_title(ctx: &Ctx, target: &str) {
    ctx.ok(&["set", "-g", "allow-set-title", "off"]);
    ctx.ok(&["select-pane", "-t", target, "-T", "title"]);
}

#[test]
fn readonly_terminal_blocks_keys_paste_mouse_and_shared_resize() {
    let ctx = Ctx::new("readonly-input");
    ctx.ok(&["new-session", "-d", "-s", "ro", "-x", "100", "-y", "30"]);
    ctx.wait_prompt("ro");
    ctx.ok(&["split-window", "-h", "-t", "ro"]);
    ctx.ok(&["set-option", "-g", "mouse", "on"]);
    let before = ctx.fmt("ro", "#{pane_id}:#{session_windows}");
    let mut t = Term::attach(&ctx, &["attach-session", "-r", "-t", "ro"], 60, 20);
    t.wait_screen("readonly attach", |s| s.contains("[ro]"));
    t.send(b"echo READONLY_TYPED\r");
    t.send(b"\x1b[200~echo READONLY_PASTED\r\x1b[201~");
    t.send(b"\x1b[777~");
    t.prefix(b"c");
    t.prefix(b"%");
    t.mouse(0, 1, 1, false);
    t.mouse(0, 1, 1, true);
    // A writable input/output barrier ensures these checks run after the input.
    // -J: the echoed command line may wrap in the half-width pane (a shell's ESC k title
    // used to leave a second copy of it on the screen).
    // (send-keys itself is refused: its target client, the current one, is read-only)
    assert_eq!(ctx.fails(&["send-keys", "-t", "ro", "x"]).trim(), "client is read-only");
    ctx.ok(&["set-buffer", "-b", "barrier", "echo WRITABLE_BARRIER\n"]);
    ctx.ok(&["paste-buffer", "-d", "-b", "barrier", "-t", "ro"]);
    // (zsh redraws a line it wrapped with CR EL at the start of the next row, which in
    // tmux 3.8 ends the wrap, so -J may leave the echoed command cut wherever the prompt
    // (its length depends on the shell and directory) puts the end of the row: join rows)
    wait_for("writable input barrier", || ctx.ok(&["capture-pane", "-p", "-t", "ro"]).replace('\n', "").matches("WRITABLE_BARRIER").count() >= 2);
    let capture = ctx.ok(&["capture-pane", "-p", "-t", "ro", "-S", "-"]);
    assert!(!capture.contains("READONLY_TYPED") && !capture.contains("READONLY_PASTED"), "{capture}");
    assert_eq!(ctx.fmt("ro", "#{pane_id}:#{session_windows}"), before);
    // the only client attached sizes the window though it is read-only and ignore-size
    // (ignore_client_size)
    assert_eq!(ctx.fmt("ro", "#{window_width}x#{window_height}"), "60x19");
    assert_eq!(ctx.fmt("ro", "#{window_panes}"), "2");
    t.prefix(b"d");
    t.wait_exit();
}

#[test]
fn keys_sent_with_the_key_that_opens_a_prompt_go_to_it() {
    // regress/key-batch.sh (tmux 3.8a, issue 5782): one write of C-b , text Enter
    let ctx = Ctx::new("keybatch");
    let t = start(&ctx, "b");
    ctx.ok(&["set", "-g", "automatic-rename", "off"]);
    ctx.ok(&["rename-window", "-t", "b", "original"]);
    t.send(b"\x02,name\r");
    wait_for("renamed", || ctx.fmt("b", "#W") == "originalname");
}

#[test]
fn prompt_rename_and_status() {
    let ctx = Ctx::new("prompt");
    let t = start(&ctx, "p");
    // C-b : runs a command
    t.prefix(b":");
    wait_for("prompt", || t.row(29).starts_with(':'));
    t.send(b"rename-window from-prompt\r");
    wait_for("rename via prompt", || ctx.fmt("p", "#W") == "from-prompt");
    t.wait_screen("status shows name", |s| s.contains("0:from-prompt*"));
    // C-b , prompts with the current name pre-filled; C-u clears it
    t.prefix(b",");
    wait_for("rename-window prompt", || t.row(29).starts_with("(rename-window)"));
    t.send(b"\x15renamed\r");
    wait_for("rename via ,", || ctx.fmt("p", "#W") == "renamed");
    // C-b $ renames the session
    t.prefix(b"$");
    wait_for("rename-session prompt", || t.row(29).starts_with("(rename-session)"));
    t.send(b"\x15sess2\r");
    wait_for("session rename", || ctx.ok(&["ls", "-F", "#S"]).trim() == "sess2");
    // Escape cancels a prompt
    t.prefix(b":");
    wait_for("prompt to cancel", || t.row(29).starts_with(':'));
    t.send(b"kill-server");
    t.send(b"\x1b");
    std::thread::sleep(Duration::from_millis(200));
    ctx.ok(&["has-session", "-t", "sess2"]);
    // confirm-before: n keeps, y kills
    ctx.ok(&["split-window", "-t", "sess2"]);
    t.prefix(b"x");
    t.wait_screen("confirm", |s| s.contains("kill-pane 1? (y/n)"));
    t.send(b"n");
    t.wait_screen("confirm closed", |s| !s.contains("kill-pane 1? (y/n)"));
    assert_eq!(ctx.fmt("sess2", "#{window_panes}"), "2");
    t.prefix(b"x");
    t.wait_screen("confirm again", |s| s.contains("kill-pane 1? (y/n)"));
    t.send(b"y");
    wait_for("pane killed", || ctx.fmt("sess2", "#{window_panes}") == "1");
    // display-message shows on the status line
    ctx.ok(&["set", "-g", "display-time", "5000"]);
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    ctx.ok(&["display-message", "-c", &client, "hello-msg"]);
    t.wait_screen("message", |s| s.contains("hello-msg"));
}

#[test]
fn incremental_copy_search_updates_before_enter_and_can_cancel() {
    let ctx = Ctx::new("isearch");
    let t = start(&ctx, "s");
    t.send(b"echo incremental-needle-321\r");
    wait_for("search fixture", || ctx.capture("s").matches("incremental-needle-321").count() >= 2);
    t.prefix(b"[");
    wait_for("copy mode", || ctx.fmt("s", "#{pane_in_mode}") == "1");
    let origin = ctx.fmt("s", "#{copy_cursor_x},#{copy_cursor_y}");
    t.send(b"\x12");
    t.send(b"incremental-needle");
    wait_for("preview before enter", || ctx.fmt("s", "#{copy_cursor_x},#{copy_cursor_y}") != origin);
    let preview = ctx.fmt("s", "#{copy_cursor_x},#{copy_cursor_y}");
    t.send(b"\x07");
    wait_for("cancel keeps preview cursor", || ctx.fmt("s", "#{copy_cursor_x},#{copy_cursor_y}") == preview);
    ctx.ok(&["send-keys", "-X", "-t", "s", "history-bottom"]);
    let bottom = ctx.fmt("s", "#{copy_cursor_x},#{copy_cursor_y}");
    t.send(b"\x12");
    t.send(b"incremental-needle");
    wait_for("preview again", || ctx.fmt("s", "#{copy_cursor_x},#{copy_cursor_y}") != bottom);
    let preview = ctx.fmt("s", "#{copy_cursor_x},#{copy_cursor_y}");
    t.send(b"\r");
    assert_eq!(ctx.fmt("s", "#{copy_cursor_x},#{copy_cursor_y}"), preview);
    t.send(b"q");
    wait_for("leave copy mode", || ctx.fmt("s", "#{pane_in_mode}") == "0");
    t.prefix(b"d");
}

#[test]
fn copy_mode_keys_and_paste() {
    let ctx = Ctx::new("copykeys");
    let t = start(&ctx, "c");
    ctx.ok(&["set", "-g", "mode-keys", "vi"]);
    t.send(b"echo alpha-beta-gamma\r");
    wait_for("output", || ctx.capture("c").matches("alpha-beta-gamma").count() >= 2);
    t.prefix(b"[");
    wait_for("copy mode", || ctx.fmt("c", "#{pane_in_mode}") == "1");
    t.wait_screen("indicator", |s| s.contains("[0/"));
    // (the search text typed with the key that opens its prompt goes into it)
    t.send(b"?alpha-beta\r");
    t.send(b" ");
    t.send(b"e");
    t.send(b"\r");
    wait_for("left copy mode", || ctx.fmt("c", "#{pane_in_mode}") == "0");
    assert_eq!(ctx.ok(&["show-buffer"]), "alpha");
    // OSC 52 was sent to the outer terminal
    // with an empty selection parameter, as window_copy_copy_buffer sends it
    assert!(t.sent_text().contains("\x1b]52;;YWxwaGE="));
    // C-b ] pastes it
    t.send(b"\x15echo ");
    t.prefix(b"]");
    t.send(b"-pasted\r");
    wait_for("pasted", || ctx.capture("c").contains("alpha-pasted"));
    // PageUp binding enters copy mode scrolled
    t.prefix(b"\x1b[5~");
    wait_for("copy mode again", || ctx.fmt("c", "#{pane_in_mode}") == "1");
    t.send(b"q");
    wait_for("quit", || ctx.fmt("c", "#{pane_in_mode}") == "0");
}

#[test]
fn copy_mode_count_then_rebound_or_unbound_key() {
    // the key after a repeat count goes through the copy-mode table (tmux closes the
    // numeric prompt and dispatches the key with the count as its prefix)
    let ctx = Ctx::new("copycount");
    let t = start(&ctx, "n");
    ctx.ok(&["set", "-g", "mode-keys", "vi"]);
    t.send(sh("clear; seq 1 60\r", "clear; 1..60\r").as_bytes());
    wait_for("output", || sixty_printed(&ctx, "n"));
    ctx.ok(&["bind", "-T", "copy-mode-vi", "J", "send", "-X", "cursor-down"]);
    ctx.ok(&["unbind", "-T", "copy-mode-vi", "K"]);
    t.prefix(b"[");
    wait_for("copy mode", || ctx.fmt("n", "#{pane_in_mode}") == "1");
    ctx.ok(&["send-keys", "-X", "-t", "n", "history-top"]);
    // (each key in a read of its own: a count's prompt does not get the keys read with
    // the key that opened it)
    for k in [b"1", b"2", b"J"] {
        t.send(k);
    }
    wait_for("rebound J moves the cursor", || ctx.fmt("n", "#{copy_cursor_y} #{scroll_position}").starts_with("12 "));
    let before = ctx.fmt("n", "#{copy_cursor_y} #{scroll_position}");
    t.send(b"3");
    t.send(b"K");
    t.send(b"j");
    wait_for("unbound K does nothing, j moves 3", || ctx.fmt("n", "#{copy_cursor_y}") == "15");
    assert!(before.ends_with(&ctx.fmt("n", "#{scroll_position}")));
    t.send(b"q");
    wait_for("quit", || ctx.fmt("n", "#{pane_in_mode}") == "0");
}

#[test]
fn copy_mode_repeat_count_shows_the_numeric_pane_prompt() {
    // the digit bindings are command-prompt -NP -p (repeat): the count is drawn on the
    // pane's last line and given to the next key's command (send-keys -N)
    let ctx = Ctx::new("copyrepeat");
    let t = start(&ctx, "r");
    ctx.ok(&["set", "-g", "mode-keys", "vi"]);
    t.send(sh("clear; seq 1 60\r", "clear; 1..60\r").as_bytes());
    wait_for("output", || sixty_printed(&ctx, "r"));
    t.prefix(b"[");
    wait_for("copy mode", || ctx.fmt("r", "#{pane_in_mode}") == "1");
    let y: usize = ctx.fmt("r", "#{copy_cursor_y}").parse().unwrap();
    t.send(b"3");
    t.wait_screen("(repeat) 3", |s| s.lines().any(|l| l.trim_end() == "(repeat) 3"));
    t.send(b"2");
    t.wait_screen("(repeat) 32", |s| s.lines().any(|l| l.trim_end() == "(repeat) 32"));
    t.send(b"k");
    t.wait_screen("prompt closed", |s| !s.contains("(repeat)"));
    wait_for("k moved 32 lines", || ctx.fmt("r", "#{copy_cursor_y} #{scroll_position}") == format!("0 {}", 32 - y));
    t.send(b"q");
    wait_for("quit", || ctx.fmt("r", "#{pane_in_mode}") == "0");
}

#[test]
fn attach_resizes_only_the_current_window() {
    // recalculate_size sets WINDOW_RESIZE; the size is applied when the window is the
    // current window of an attached session (server_client_check_window_resize)
    let ctx = Ctx::new("attachsize");
    ctx.ok(&["new-session", "-d", "-s", "z", "-x", "120", "-y", "30"]);
    ctx.ok(&["new-window", "-d", "-t", "z:1"]);
    ctx.ok(&["new-window", "-d", "-t", "z:2"]);
    let t = Term::attach(&ctx, &["attach", "-t", "z"], 70, 15);
    t.wait_screen("status line", |s| s.contains("[z]"));
    wait_for("current window resized", || ctx.fmt("z:0", "#{window_width}x#{window_height}") == "70x14");
    assert_eq!(ctx.ok(&["list-windows", "-t", "z", "-F", "#{window_index} #{window_width}x#{window_height}"]).trim_end(), "0 70x14\n1 120x30\n2 120x30");
    ctx.ok(&["select-window", "-t", "z:1"]);
    wait_for("selected window resized", || ctx.fmt("z:1", "#{window_width}x#{window_height}") == "70x14");
    assert_eq!(ctx.fmt("z:2", "#{window_width}x#{window_height}"), "120x30");
    drop(t);
}

#[test]
fn window_sizes_are_chosen_per_window() {
    // recalculate_size: each window from the clients whose session has it; with
    // aggressive-resize only those whose current window it is; latest takes the
    // window's own latest client (w->latest) and leaves the size when it has none
    let ctx = Ctx::new("perwinsize");
    ctx.ok(&["new-session", "-d", "-s", "s", "-x", "120", "-y", "30"]);
    ctx.ok(&["new-window", "-d", "-t", "s:1"]);
    ctx.ok(&["new-window", "-d", "-t", "s:2"]);
    ctx.ok(&["new-session", "-d", "-s", "g", "-t", "s"]);
    ctx.ok(&["set", "-g", "status", "off"]);
    let size = |t: &str| ctx.fmt(t, "#{window_width}x#{window_height}");
    let a = Term::attach(&ctx, &["attach", "-t", "s"], 90, 20);
    wait_for("s:0 sized for a", || size("s:0") == "90x20");
    ctx.ok(&["select-window", "-t", "g:2"]);
    ctx.ok(&["set", "-g", "aggressive-resize", "on"]);
    let b = Term::attach(&ctx, &["attach", "-t", "g"], 50, 10);
    wait_for("g:2 sized for b", || size("s:2") == "50x10");
    assert_eq!(size("s:0"), "90x20");
    // the option changes recalculate: both clients have window 2 again
    ctx.ok(&["set", "-g", "window-size", "largest"]);
    ctx.ok(&["set", "-g", "aggressive-resize", "off"]);
    wait_for("s:2 largest", || size("s:2") == "90x20");
    // latest with two clients and no latest client for window 1: it keeps the size it
    // was given while only a was attached
    ctx.ok(&["set", "-g", "window-size", "latest"]);
    ctx.ok(&["select-window", "-t", "s:1"]);
    wait_for("s:1 shown", || size("s:1") == "90x20");
    drop(b);
    drop(a);
}

#[test]
fn tree_panes_and_clock() {
    let ctx = Ctx::new("tree");
    let t = start(&ctx, "one");
    ctx.ok(&["new-session", "-d", "-s", "two"]);
    // choose-tree -s, pick the other session
    t.prefix(b"s");
    t.wait_screen("tree", |s| s.contains("one: 1 windows") && s.contains("two: 1 windows"));
    t.send(b"\x1b[B");
    t.send(b"\r");
    wait_for("switched", || ctx.ok(&["list-clients", "-F", "#{client_session}"]).trim() == "two");
    t.wait_screen("status two", |s| s.contains("[two]"));
    // switch back with C-b L (last session)
    t.prefix(b"L");
    wait_for("switched back", || ctx.ok(&["list-clients", "-F", "#{client_session}"]).trim() == "one");
    // display-panes then a digit selects that pane
    ctx.ok(&["split-window", "-h", "-t", "one"]);
    ctx.ok(&["set", "-g", "display-panes-time", "5000"]);
    assert_eq!(ctx.fmt("one", "#P"), "1");
    t.prefix(b"q");
    std::thread::sleep(Duration::from_millis(200));
    t.send(b"0");
    wait_for("display-panes select", || ctx.fmt("one", "#P") == "0");
    // clock mode
    t.prefix(b"t");
    wait_for("clock", || ctx.fmt("one", "#{pane_mode}") == "clock-mode");
    t.send(b"q");
    wait_for("clock off", || ctx.fmt("one", "#{pane_in_mode}") == "0");
    // zoom shows Z in the status flags
    t.prefix(b"z");
    t.wait_screen("zoom flag", |s| s.contains("*Z"));
    t.prefix(b"z");
    // synchronize-panes: typing goes to both panes
    ctx.ok(&["setw", "-t", "one", "synchronize-panes", "on"]);
    ctx.wait_prompt("one.1");
    t.send(b"echo sync-123\r");
    wait_for("sync both", || ctx.capture("one.0").contains("sync-123") && ctx.capture("one.1").contains("sync-123"));
}

#[test]
fn mouse_menu_and_popup() {
    let ctx = Ctx::new("mouse");
    let t = start(&ctx, "m");
    ctx.ok(&["set", "-g", "mouse", "on"]);
    t.wait_screen("mouse mode on", |_| t.raw_text().contains("\x1b[?1006h"));
    ctx.ok(&["split-window", "-h", "-t", "m"]);
    assert_eq!(ctx.fmt("m", "#P"), "1");
    // click in the left pane selects it
    t.mouse(0, 5, 5, false);
    t.mouse(0, 5, 5, true);
    wait_for("click select", || ctx.fmt("m", "#P") == "0");
    // drag the border to resize
    let w0: i32 = ctx.fmt("m.0", "#{pane_width}").parse().unwrap();
    t.mouse(0, w0 as u16, 10, false);
    t.mouse(32, w0 as u16 + 6, 10, false);
    t.mouse(0, w0 as u16 + 6, 10, true);
    wait_for("border drag", || ctx.fmt("m.0", "#{pane_width}").parse::<i32>().unwrap() == w0 + 6);
    // wheel up enters copy mode, with -e
    t.mouse(64, 5, 5, false);
    wait_for("wheel copy mode", || ctx.fmt("m.0", "#{pane_in_mode}") == "1");
    t.send(b"q");
    // click on the status line selects a window
    ctx.ok(&["new-window", "-t", "m"]);
    assert_eq!(ctx.fmt("m", "#I"), "1");
    t.wait_screen("two windows", |s| s.contains("1:"));
    let status = t.row(29);
    let col = status.find("0:").unwrap() as u16;
    t.mouse(0, col, 29, false);
    t.mouse(0, col, 29, true);
    wait_for("status click", || ctx.fmt("m", "#I") == "0");
    // pane menu via C-b >, Escape closes it
    t.prefix(b">");
    t.wait_screen("menu", |s| s.contains("Horizontal Split"));
    t.send(b"\x1b");
    t.wait_screen("menu closed", |s| !s.contains("Horizontal Split"));
    // menu item key runs its command
    t.prefix(b">");
    t.wait_screen("menu", |s| s.contains("Horizontal Split"));
    t.send(b"z");
    wait_for("zoom from menu", || ctx.fmt("m", "#{window_zoomed_flag}") == "1");
    ctx.ok(&["resize-pane", "-Z", "-t", "m"]);
    // popup runs a command and closes when it exits
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    let mut popup = ctx.command().args(["display-popup", "-c", &client, "-w", "40", "-h", "10", "-T", "pop", "-E", "echo in-popup; sleep 2"]).spawn().unwrap();
    t.wait_screen("popup", |s| s.contains("in-popup") && s.contains("pop"));
    assert!(popup.try_wait().unwrap().is_none(), "popup CLI waits for close");
    t.wait_screen("popup closed", |s| !s.contains("in-popup"));
    assert!(popup.wait().unwrap().success());
}

#[test]
fn detach_attach_and_nesting() {
    let ctx = Ctx::new("detach");
    let mut t = start(&ctx, "d");
    t.prefix(b"d");
    // a detached client exits 0 (MSG_DETACH leaves client_exitval alone)
    let status = t.wait_exit_status();
    assert_eq!((status.exit_code(), status.signal()), (0, None));
    // the reader can still be taking the last output when the client has exited
    wait_for("the detach message", || t.raw_text().contains("[detached (from session d)]"));
    assert!(!ctx.ok(&["ls"]).contains("attached"));
    // the alternate screen is entered and left with terminfo's smcup and rmcup, which for
    // xterm-256color push and pop the window title (tty_start_tty, tty_stop_tty)
    #[cfg(unix)]
    if std::process::Command::new("infocmp").args(["-1", "xterm-256color"]).output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("smcup=\\E[?1049h\\E[22;0;0t")) {
        let raw = t.raw_text();
        assert!(raw.contains("\x1b[?1049h\x1b[22;0;0t"), "{raw:?}");
        assert!(raw.contains("\x1b[?1049l\x1b[23;0;0t\x1b[?2031l"), "{raw:?}");
    }
    // attach again, then a second client with -d detaches the first
    let mut a = Term::attach(&ctx, &["attach", "-t", "d"], 90, 25);
    a.wait_screen("attached", |s| s.contains("[d]"));
    assert!(ctx.ok(&["ls"]).contains("(attached)"));
    let b = Term::attach(&ctx, &["attach", "-d", "-t", "d"], 80, 24);
    b.wait_screen("second attached", |s| s.contains("[d]"));
    assert_eq!(a.wait_exit_status().exit_code(), 0);
    assert_eq!(ctx.ok(&["list-clients"]).lines().count(), 1);
    // attaching from inside a pane of this server ($PWSH_TMUX names its pid) is refused
    let label = format!("x,{},0", ctx.fmt("d", "#{pid}"));
    let inner = ctx.command().args(["attach", "-t", "d"]).env("PWSH_TMUX", label).env("PWSH_TMUX_PANE", "%0").output().unwrap();
    assert!(!inner.status.success());
    assert!(String::from_utf8_lossy(&inner.stderr).contains("nested"));
    // kill-server ends the client: "[server exited]" and 1 (MSG_SHUTDOWN)
    drop(b);
    let mut c = Term::attach(&ctx, &["attach"], 80, 24);
    c.wait_screen("attached", |s| s.contains("[d]"));
    ctx.ok(&["kill-server"]);
    let status = c.wait_exit_status();
    c.wait("server exited", || c.raw_text().contains("[server exited]"));
    assert_eq!((status.exit_code(), status.signal()), (1, None));
}

/// tty_start_tty clears the terminal with terminfo's clear after smcup: screen-256color's
/// is \e[H\e[J, not xterm's \e[H\e[2J.
#[cfg(unix)]
#[test]
fn attach_clears_with_terminfo_clear() {
    let info = std::process::Command::new("infocmp").args(["-1", "screen-256color"]).output();
    if !info.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("\tclear=\\E[H\\E[J,")) {
        return;
    }
    let ctx = Ctx::new("attachclear");
    ctx.ok(&["new-session", "-d", "-s", "c"]);
    let mut cb = portable_pty::CommandBuilder::new(binary());
    cb.args(["attach", "-t", "c"]);
    isolate_pty(&mut cb);
    cb.env("PWSH_TMUX_SOCKET", &ctx.socket);
    cb.env("TERM", "screen-256color");
    let t = Term::spawn(cb, 80, 24);
    t.wait_screen("attached", |s| s.contains("[c]"));
    let raw = t.raw_text();
    assert!(raw.starts_with("\x1b[?1049h\x1b[H\x1b[J\x1b"), "{raw:?}");
}

/// The client's exit status follows its exit reason as tmux 3.8's does (client.c): a
/// session that goes ends its clients with "[exited]" and the client's retval, 0 here.
#[test]
fn exited_session_ends_the_client_with_0() {
    let ctx = Ctx::new("exited");
    let mut t = start(&ctx, "e");
    ctx.ok(&["kill-session", "-t", "e"]);
    let status = t.wait_exit_status();
    t.wait("exited", || t.raw_text().contains("[exited]"));
    assert_eq!((status.exit_code(), status.signal()), (0, None));
}

/// SIGTERM (client_signal): an attached client leaves with "[terminated]" and 1 and is
/// detached; a command client waiting on the server just ends, with 0, and a control
/// client prints %exit. tmux catches it whatever the client inherited.
#[cfg(unix)]
#[test]
fn sigterm_ends_clients_like_tmux() {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let ctx = Ctx::new("sigterm");
    ctx.ok(&["new-session", "-d", "-s", "s"]);
    let mut t = Term::attach(&ctx, &["attach", "-t", "s"], 80, 24);
    t.wait_screen("attached", |s| s.contains("[s]"));
    let pid = t.child.process_id().unwrap().to_string();
    Command::new("kill").args(["-TERM", &pid]).status().unwrap();
    let status = t.wait_exit_status();
    assert_eq!((status.exit_code(), status.signal()), (1, None));
    t.wait("terminated", || t.raw_text().contains("[terminated]"));
    wait_for("detached", || ctx.ok(&["list-clients"]).is_empty());
    ctx.ok(&["has-session", "-t", "s"]);

    for (args, printed) in [(&["wait-for", "never"][..], ""), (&["-C", "attach", "-t", "s"][..], "%exit\n")] {
        let mut c = Command::new(binary());
        isolate(&mut c).env("PWSH_TMUX_SOCKET", &ctx.socket).args(args);
        // ignored from before exec, so no SIGTERM can arrive while it still kills
        // SAFETY: signal(2) is async-signal-safe
        unsafe {
            c.pre_exec(|| {
                libc::signal(libc::SIGTERM, libc::SIG_IGN);
                Ok(())
            });
        }
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let pid = child.id().to_string();
        // a SIGTERM before the client has caught it is ignored: send it until it goes
        // (wait between them: once caught, one is enough)
        let start = std::time::Instant::now();
        while child.try_wait().unwrap().is_none() {
            assert!(start.elapsed() < Duration::from_secs(20), "{args:?} did not exit on SIGTERM");
            Command::new("kill").args(["-TERM", &pid]).status().unwrap();
            for _ in 0..100 {
                if child.try_wait().unwrap().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(if printed.is_empty() { stdout.is_empty() } else { stdout.ends_with(printed) }, "{args:?} printed {stdout:?}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{args:?}");
    }
}

/// SIGTERM ends a client blocked writing to a terminal that has stopped reading, where
/// the connection the handler shuts down goes unseen: a second later, with the status it
/// would have left with (1 when attached). tmux's client never writes to the terminal.
#[cfg(target_os = "linux")]
#[test]
fn sigterm_ends_a_client_stuck_on_its_terminal() {
    use portable_pty::{native_pty_system, CommandBuilder, PtySize};
    use std::time::Instant;
    let ctx = Ctx::new("sigterm-stuck");
    // output enough to fill a terminal that is not read
    ctx.ok(&["new-session", "-d", "-s", "s", "-x", "200", "-y", "50", "while :; do seq 1 2000; sleep 0.05; done"]);
    let pair = native_pty_system().openpty(PtySize { rows: 50, cols: 200, pixel_width: 0, pixel_height: 0 }).unwrap();
    let mut cb = CommandBuilder::new(binary());
    cb.args(["attach", "-t", "s"]);
    isolate_pty(&mut cb);
    cb.env("PWSH_TMUX_SOCKET", &ctx.socket);
    cb.env("TERM", "xterm-256color");
    let mut child = pair.slave.spawn_command(cb).unwrap();
    drop(pair.slave);
    // nothing reads the terminal (pair.master): wait until the client is blocked writing
    // to it (its main thread in write(2) to stdout)
    let pid = child.process_id().unwrap();
    let writing = || std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/syscall")).ok()
        .is_some_and(|s| s.split(' ').take(2).eq([libc::SYS_write.to_string().as_str(), "0x1"]));
    wait_for("the client to block writing to its terminal", || {
        std::thread::sleep(Duration::from_millis(200));
        writing() && { std::thread::sleep(Duration::from_millis(300)); writing() }
    });
    let sent = Instant::now();
    std::process::Command::new("kill").args(["-TERM", &pid.to_string()]).status().unwrap();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(sent.elapsed() < Duration::from_secs(10), "the client did not exit on SIGTERM");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!((status.exit_code(), status.signal()), (1, None));
    // the server saw it go
    wait_for("detached", || ctx.ok(&["list-clients"]).is_empty());
    drop(pair.master);
}

/// A server that dies without telling its clients (CLIENT_EXIT_LOST_SERVER): each
/// leaves with 1 and "server exited unexpectedly", in brackets when attached, after
/// %exit for a control client and on stderr for a command client.
#[cfg(unix)]
#[test]
fn server_gone_without_a_word_ends_clients_with_1() {
    use std::process::{Command, Stdio};
    let ctx = Ctx::new("lost-server");
    ctx.ok(&["new-session", "-d", "-s", "l"]);
    let server = ctx.fmt("l", "#{pid}");
    // a killed server leaves its socket behind (kill-server at the end finds no server)
    let socket = ctx.fmt("l", "#{socket_path}");
    let mut t = Term::attach(&ctx, &["attach", "-t", "l"], 80, 24);
    t.wait_screen("attached", |s| s.contains("[l]"));
    let control = ctx.command().args(["-C", "attach", "-t", "l"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    wait_for("control client", || ctx.ok(&["list-clients"]).lines().count() == 2);
    // once @ready is set the client is waiting on the server
    let waiting = ctx.command().args(["set", "-g", "@ready", "1", ";", "wait-for", "never"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    wait_for("waiting client", || ctx.cmd(&["show", "-gv", "@ready"]).1.trim() == "1");
    Command::new("kill").args(["-KILL", &server]).status().unwrap();

    let status = t.wait_exit_status();
    assert_eq!((status.exit_code(), status.signal()), (1, None));
    t.wait("server exited unexpectedly", || t.raw_text().contains("[server exited unexpectedly]"));
    let out = waiting.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&out.stderr), "server exited unexpectedly\n");
    let out = control.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.ends_with("%exit server exited unexpectedly\n"), "{stdout:?}");
    let _ = std::fs::remove_file(&socket);
}

#[test]
fn terminal_closed_under_client() {
    let ctx = Ctx::new("hangup");
    let mut t = start(&ctx, "h");
    t.hangup();
    // the client exits (no busy loop on a dead console) and the session stays, detached
    let status = t.wait_exit_status();
    wait_for("detached", || !ctx.ok(&["ls"]).contains("attached"));
    ctx.ok(&["has-session", "-t", "h"]);
    // Unix: SIGHUP, which tmux's client takes as a lost terminal (client_signal)
    if cfg!(unix) {
        assert_eq!((status.exit_code(), status.signal()), (1, None));
        t.wait("lost tty", || t.raw_text().contains("[lost tty]"));
    }
}

/// `sh -c` running the binary under test with SIGHUP ignored, as nohup or some
/// launchers leave it. (Only for a pty client, which is hung up once it is attached: sh
/// has run the trap by then.)
#[cfg(unix)]
fn hup_ignored(args: &[&str]) -> Vec<std::ffi::OsString> {
    let mut argv: Vec<std::ffi::OsString> = vec!["-c".into(), "trap '' HUP; exec \"$0\" \"$@\"".into(), binary()];
    argv.extend(args.iter().map(|a| a.into()));
    argv
}

/// tmux's client catches SIGHUP whatever it inherited (proc_set_signals): an attached
/// client leaves with "[lost tty]" and is detached, a command client waiting on the
/// server just ends, and a control client prints %exit.
#[cfg(unix)]
#[test]
fn sighup_ends_clients_that_inherited_it_ignored() {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let ctx = Ctx::new("hup-ignored");
    ctx.ok(&["new-session", "-d", "-s", "h"]);
    let mut cb = portable_pty::CommandBuilder::new("sh");
    cb.args(hup_ignored(&["attach", "-t", "h"]));
    isolate_pty(&mut cb);
    cb.env("PWSH_TMUX_SOCKET", &ctx.socket);
    cb.env("TERM", "xterm-256color");
    let mut t = Term::spawn(cb, 80, 24);
    t.wait_screen("attached", |s| s.contains("[h]"));
    t.hangup();
    let status = t.wait_exit_status();
    assert_eq!((status.exit_code(), status.signal()), (1, None));
    t.wait("lost tty", || t.raw_text().contains("[lost tty]"));
    wait_for("detached", || ctx.ok(&["list-clients"]).is_empty());
    ctx.ok(&["has-session", "-t", "h"]);

    for (args, printed) in [(&["wait-for", "never"][..], ""), (&["-C", "attach", "-t", "h"][..], "%exit\n")] {
        let mut c = Command::new(binary());
        isolate(&mut c).env("PWSH_TMUX_SOCKET", &ctx.socket).args(args);
        // ignored from before exec, so no SIGHUP can arrive while it still kills
        // SAFETY: signal(2) is async-signal-safe
        unsafe {
            c.pre_exec(|| {
                libc::signal(libc::SIGHUP, libc::SIG_IGN);
                Ok(())
            });
        }
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let pid = child.id().to_string();
        // a SIGHUP before the client has caught it is ignored: send it until it goes
        let start = std::time::Instant::now();
        while child.try_wait().unwrap().is_none() {
            assert!(start.elapsed() < Duration::from_secs(20), "{args:?} did not exit on SIGHUP");
            Command::new("kill").args(["-HUP", &pid]).status().unwrap();
            std::thread::sleep(Duration::from_millis(100));
        }
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(if printed.is_empty() { stdout.is_empty() } else { stdout.ends_with(printed) }, "{args:?} printed {stdout:?}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{args:?}");
    }
}

#[test]
fn terminal_features_and_extended_keys() {
    let ctx = Ctx::new("features");
    ctx.ok(&["new-session", "-d", "-s", "f"]);
    ctx.ok(&["set", "-g", "status-style", "bg=#ff0000,fg=#00ff00"]);
    // xterm-256color without COLORTERM: truecolor is mapped to the 256-colour palette
    let t = Term::attach(&ctx, &["attach", "-t", "f"], 80, 24);
    t.wait_screen("status", |s| s.contains("[f]"));
    let feats = ctx.ok(&["list-clients", "-F", "#{client_termfeatures}"]);
    // terminfo colors#256 is not the 256 feature (tmux adds that from DA replies or -2)
    assert!(!feats.contains("256") && feats.contains("clipboard") && !feats.contains("RGB"), "{feats}");
    assert_eq!(ctx.ok(&["list-clients", "-F", "#{client_colours}"]).trim(), "16");
    wait_for("256-colour status", || t.raw_text().contains("48;5;196"));
    assert!(!t.raw_text().contains("48;2;255;0;0"));
    drop(t);
    // -T adds features: RGB keeps truecolor, sync wraps frames, extkeys lets extended-keys ask
    ctx.ok(&["set", "-s", "extended-keys", "always"]);
    let t = Term::attach(&ctx, &["-T", "RGB,sync,extkeys", "attach", "-t", "f"], 80, 24);
    t.wait_screen("status", |s| s.contains("[f]"));
    wait_for("truecolor status", || t.raw_text().contains("48;2;255;0;0"));
    assert!(t.raw_text().contains("\x1b[?2026h"), "synchronized output");
    assert!(t.raw_text().contains("\x1b[>4;2m"), "modifyOtherKeys requested");
}

#[test]
fn style_options_are_expanded_as_formats() {
    // 3.8: a style option with #{ is expanded for the client before it is parsed, so the
    // comma inside the conditional does not split the style.
    let ctx = Ctx::new("styleformat");
    ctx.ok(&["new-session", "-d", "-s", "sf"]);
    ctx.ok(&["set", "-g", "status-style", "bg=#{?#{==:#{session_name},sf},colour196,colour21}"]);
    ctx.ok(&["set", "-g", "window-status-current-style", "fg=#{@wfg}"]);
    ctx.ok(&["set", "-w", "-t", "sf:0", "@wfg", "colour46"]);
    let t = Term::attach(&ctx, &["attach", "-t", "sf"], 80, 24);
    t.wait_screen("status", |s| s.contains("[sf]"));
    wait_for("status-style from a format", || t.raw_text().contains("48;5;196"));
    wait_for("window style from a window option", || t.raw_text().contains("38;5;46"));
    assert!(!t.raw_text().contains("48;5;21m"));
}

#[test]
fn progress_bar_preserves_dark_truecolor_background_on_blank_cells() {
    let ctx = Ctx::new("progress-colors");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ui_fixture.py");
    let python = if cfg!(windows) { "python" } else { "python3" };
    ctx.ok(&["new-session", "-d", "-s", "colors", python,
        fixture.to_str().unwrap(), "--ascii", "--progress-colors"]);
    let mut cb = portable_pty::CommandBuilder::new(binary());
    common::isolate_pty(&mut cb);
    cb.args(["attach-session", "-t", "colors"]);
    cb.env("PWSH_TMUX_SOCKET", &ctx.socket);
    cb.env_remove("PWSH_TMUX");
    cb.env_remove("PWSH_TMUX_PANE");
    cb.env_remove("COLORTERM");
    cb.env("TERM", if cfg!(windows) { "dumb" } else { "xterm-direct" });
    let t = Term::spawn(cb, 100, 30);
    t.wait_screen("usage progress bar", |s| s.contains("2% used"));
    let screen = t.screen.lock().unwrap();
    let bar = screen.screen().cell(8, 10).unwrap();
    // a blank (written, or erased with the background colour by ConPTY)
    assert!(matches!(bar.contents(), "" | " "), "{:?}", bar.contents());
    assert_eq!(bar.bgcolor(), vt100::Color::Rgb(82, 82, 112));
    let filled = screen.screen().cell(8, 0).unwrap();
    assert_eq!(filled.fgcolor(), vt100::Color::Rgb(180, 180, 255));
    assert_eq!(filled.bgcolor(), vt100::Color::Rgb(82, 82, 112));
    assert!(ctx.ok(&["list-clients", "-F", "#{client_termfeatures}"]).contains("RGB"));
}

#[test]
fn current_target_sorted_switch_and_prompt_flags() {
    let ctx = Ctx::new("cur-target");
    ctx.ok(&["new-session", "-d", "-s", "c"]);
    ctx.ok(&["new-session", "-d", "-s", "b"]);
    let t = start(&ctx, "a");
    // {current} / @ name the attached client's window
    ctx.ok(&["bind-key", "-n", "F5", "set-option", "-t", "{current}", "@cur", "yes"]);
    t.send(b"\x1b[15~");
    wait_for("{current}", || ctx.ok(&["show-options", "-qv", "-t", "a", "@cur"]).trim() == "yes");
    ctx.ok(&["bind-key", "-n", "F6", "rename-window", "-t", "@", "via-at"]);
    t.send(b"\x1b[17~");
    wait_for("@ target", || ctx.fmt("a", "#W") == "via-at");
    // switch-client -n by name (the default) and by -O index (creation order: c, b, a)
    ctx.ok(&["bind-key", "-n", "F7", "switch-client", "-n"]);
    ctx.ok(&["bind-key", "-n", "F8", "switch-client", "-n", "-O", "index"]);
    let session = || ctx.ok(&["list-clients", "-F", "#{session_name}"]).trim().to_string();
    t.send(b"\x1b[18~");
    wait_for("next by name", || session() == "b");
    t.send(b"\x1b[19~");
    wait_for("next by index", || session() == "a");
    // command-prompt -l: one prompt and input, commas included
    ctx.ok(&["bind-key", "-n", "F9", "command-prompt", "-l", "-p", "one,two", "-I", "x,y", "set -g @got '%1'"]);
    t.send(b"\x1b[20~");
    wait_for("literal prompt", || t.row(29).starts_with("one,two"));
    t.send(b"\r");
    wait_for("literal input", || ctx.ok(&["show-options", "-gqv", "@got"]).trim() == "x,y");
    // backspace on an empty prompt closes it only with -e
    ctx.ok(&["bind-key", "-n", "F10", "command-prompt", "-p", "plain", "set -g @plain '%1'"]);
    t.send(b"\x1b[21~");
    wait_for("plain prompt", || t.row(29).starts_with("plain"));
    t.send(b"\x7f");
    std::thread::sleep(Duration::from_millis(300));
    assert!(t.row(29).starts_with("plain"), "{}", t.row(29));
    t.send(b"\x1b");
    ctx.ok(&["bind-key", "-n", "F11", "command-prompt", "-e", "-p", "exits", "set -g @exits '%1'"]);
    t.send(b"\x1b[23~");
    wait_for("-e prompt", || t.row(29).starts_with("exits"));
    t.send(b"\x7f");
    wait_for("-e closes", || !t.row(29).starts_with("exits"));
    // confirm-before -c sets the key, -y makes Enter confirm; the prompt names the command
    ctx.ok(&["bind-key", "-n", "F12", "confirm-before", "-y", "-c", "x", "set -g @conf yes"]);
    t.send(b"\x1b[24~");
    t.wait_screen("confirm prompt", |s| s.contains("Confirm 'set-option'? (x/n)"));
    t.send(b"\r");
    wait_for("-y confirms", || ctx.ok(&["show-options", "-gqv", "@conf"]).trim() == "yes");
    ctx.ok(&["bind-key", "-n", "F12", "confirm-before", "-c", "x", "set -g @conf2 yes"]);
    t.send(b"\x1b[24~");
    t.wait_screen("confirm prompt", |s| s.contains("(x/n)"));
    t.send(b"y");
    std::thread::sleep(Duration::from_millis(300));
    assert!(ctx.ok(&["show-options", "-gqv", "@conf2"]).trim().is_empty());
}

#[test]
fn attach_flags_environment_and_destroy() {
    let ctx = Ctx::new("attach-flags");
    ctx.ok(&["new-session", "-d", "-s", "a1"]);
    ctx.ok(&["new-session", "-d", "-s", "a2"]);
    ctx.ok(&["set", "-g", "update-environment", "P1FIX_*"]);
    let mut cb = portable_pty::CommandBuilder::new(common::binary());
    common::isolate_pty(&mut cb);
    cb.args(["attach-session", "-E", "-f", "ignore-size,no-detach-on-destroy,bogus", "-t", "a1"]);
    cb.env("PWSH_TMUX_SOCKET", &ctx.socket);
    cb.env_remove("PWSH_TMUX");
    cb.env_remove("PWSH_TMUX_PANE");
    cb.env("TERM", "xterm-256color");
    cb.env("P1FIX_VAR", "yes");
    let t = Term::spawn(cb, 80, 24);
    t.wait_screen("attach", |s| s.contains("[a1]"));
    // server_client_get_flags; unknown flags are ignored
    assert_eq!(ctx.ok(&["list-clients", "-F", "#{client_flags}|#{session_name}"]).trim_end(), "attached,focused,ignore-size,no-detach-on-destroy,UTF-8|a1");
    // -E: no update-environment; switch-client without -E applies it (patterns match)
    assert!(ctx.fails(&["show-environment", "-t", "a1", "P1FIX_VAR"]).contains("unknown variable: P1FIX_VAR"));
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    ctx.ok(&["switch-client", "-c", &client, "-t", "a2"]);
    assert_eq!(ctx.ok(&["show-environment", "-t", "a2", "P1FIX_VAR"]), "P1FIX_VAR=yes\n");
    // detach-on-destroy is on, but this client moves to another session
    ctx.ok(&["kill-session", "-t", "a2"]);
    wait_for("moved to a1", || ctx.ok(&["list-clients", "-F", "#{session_name}"]).trim() == "a1");
    ctx.ok(&["refresh-client", "-t", &client, "-f", "!ignore-size,!no-detach-on-destroy"]);
    assert_eq!(ctx.ok(&["list-clients", "-F", "#{client_flags}"]).trim_end(), "attached,focused,UTF-8");
    // switch-client -r toggles read-only and ignore-size; the server's user may turn it off
    ctx.ok(&["switch-client", "-c", &client, "-r"]);
    assert_eq!(ctx.ok(&["list-clients", "-F", "#{client_flags}"]).trim_end(), "attached,focused,ignore-size,read-only,UTF-8");
    ctx.ok(&["switch-client", "-c", &client, "-r"]);
    assert_eq!(ctx.ok(&["list-clients", "-F", "#{client_flags}"]).trim_end(), "attached,focused,UTF-8");
}

#[test]
fn switch_client_takes_a_bare_name_as_a_session() {
    let ctx = Ctx::new("eq-switch");
    ctx.ok(&["new-session", "-d", "-s", "tab", "-n", "one"]);
    ctx.ok(&["new-session", "-d", "-s", "s0", "-n", "tab"]);
    ctx.ok(&["new-window", "-d", "-t", "s0:", "-n", "w1"]);
    let t = Term::attach(&ctx, &["attach-session", "-t", "s0"], 80, 24);
    t.wait_screen("attach", |s| s.contains("[s0]"));
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    let at = || ctx.ok(&["list-clients", "-F", "#{session_name}:#{window_name}"]).trim().to_string();
    // cmd_switch_client_exec: not the window `tab` of the current session
    for target in ["tab", "=tab"] {
        ctx.ok(&["switch-client", "-c", &client, "-t", target]);
        assert_eq!(at(), "tab:one", "{target}");
        ctx.ok(&["switch-client", "-c", &client, "-t", "s0"]);
        assert_eq!(at(), "s0:tab", "{target}");
    }
    // a target with a window part selects the window
    ctx.ok(&["switch-client", "-c", &client, "-t", "s0:w1"]);
    assert_eq!(at(), "s0:w1");
}

#[test]
fn prompt_types_keep_separate_histories() {
    let ctx = Ctx::new("prompt-types");
    let t = start(&ctx, "h");
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    ctx.ok(&["command-prompt", "-b", "-t", &client, "-T", "search", "set -g @searched '%%'"]);
    t.send(b"needle\r");
    wait_for("search prompt ran", || ctx.fmt("h", "#{@searched}") == "needle");
    // without -b the command waits for the prompt (CMD_RETURN_WAIT)
    let mut waiting = ctx.command().args(["command-prompt", "-t", &client, "set -g @typed '%%'"]).stdout(std::process::Stdio::null()).spawn().unwrap();
    wait_for("prompt open", || t.row(29).starts_with("(set)"));
    std::thread::sleep(Duration::from_millis(300));
    assert!(waiting.try_wait().unwrap().is_none(), "command-prompt returned before the prompt closed");
    t.send(b"typed\r");
    wait_for("command prompt ran", || ctx.fmt("h", "#{@typed}") == "typed");
    wait_for("command-prompt returns", || waiting.try_wait().unwrap().is_some());
    // copy-mode searches go in the search history too
    ctx.ok(&["copy-mode", "-t", "h"]);
    t.send(b"\x13");
    t.wait_screen("search prompt", |s| s.contains("(search down)"));
    t.send(b"other\r");
    wait_for("search history", || ctx.ok(&["show-prompt-history", "-T", "search"]).contains("2: other"));
    ctx.ok(&["send-keys", "-t", "h", "-X", "cancel"]);
    assert_eq!(ctx.ok(&["show-prompt-history", "-T", "search"]), "History for search:\n\n1: needle\n2: other\n\n");
    assert_eq!(ctx.ok(&["show-prompt-history", "-T", "command"]), "History for command:\n\n1: typed\n\n");
    assert!(ctx.fails(&["command-prompt", "-t", &client, "-T", "window-target", "x"]).contains("unknown type: window-target"));
    // the answer of a prompt without -b goes after the command waiting for it, in that
    // command-line client's queue (cmdq_insert_after), so it is logged for that client;
    // with -b it is appended to the prompt's client's queue
    let log = ctx.ok(&["show-messages"]);
    assert!(log.contains(" command: set-option -g @typed typed") && !log.contains(&format!("{client} command: set-option -g @typed")), "{log}");
    assert!(log.contains(&format!("{client} command: set-option -g @searched needle")), "{log}");
}

#[test]
fn send_keys_as_typed_and_detach_exec() {
    let ctx = Ctx::new("sendk");
    let mut t = start(&ctx, "k");
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    ctx.ok(&["bind-key", "-n", "F9", "set", "-ga", "@order", "a"]);
    // -K: through the client's key tables; the binding runs before the next command
    ctx.ok(&["send-keys", "-K", "-c", &client, "F9", ";", "set", "-ga", "@order", "b"]);
    assert_eq!(ctx.fmt("k", "#{@order}"), "ab");
    // the prefix and a prefix binding
    ctx.ok(&["send-keys", "-K", "-c", &client, "C-b", "c"]);
    wait_for("new window", || ctx.fmt("k", "#{session_windows}") == "2");
    // without a client there is nothing to type into
    let ctx2 = Ctx::new("sendk-none");
    ctx2.ok(&["new-session", "-d", "-s", "n"]);
    ctx2.ok(&["send-keys", "-K", "-t", "n", "x"]);
    // detach-client -E: the command replaces the client
    ctx.ok(&["detach-client", "-t", &client, "-E", "echo EXEC-REPLACED-42"]);
    t.wait_screen("exec output", |s| s.contains("EXEC-REPLACED-42"));
    t.wait_exit();
    assert_eq!(ctx.ok(&["list-clients"]), "");
}

#[test]
fn send_keys_k_waits_for_a_command_prompt_its_keys_open() {
    // tmux 3.8: send-keys -K inserts the key handling after itself in its own queue
    // (server_client_handle_key_after), so the bound commands run in the sending
    // client's queue. C-b : is command-prompt without -b, which waits (CMD_RETURN_WAIT)
    // until the prompt closes, so the sending command returns only then. The keys after
    // it are offered to the prompt (tmux 3.8a, CMDQ_PROMPT). Menus and modes do not wait.
    let ctx = Ctx::new("sendk-wait");
    let t = start(&ctx, "w");
    ctx.short_prompt("w");
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    let quiet = || std::process::Stdio::null();
    ctx.ok(&["bind-key", "-n", "F9", "set", "-g", "@after", "yes"]);
    // F9 is the prompt's too, though it does nothing with it: its binding does not run
    let mut waiting = ctx.command().args(["send-keys", "-K", "-c", &client, "C-b", ":", "F9"]).stdout(quiet()).stderr(quiet()).spawn().unwrap();
    wait_for("prompt open", || t.row(29).starts_with(':'));
    std::thread::sleep(Duration::from_millis(300));
    assert!(waiting.try_wait().unwrap().is_none(), "send-keys -K returned while its prompt was open");
    // the attached client still types into the prompt; then the queue goes on
    t.send(b"set -g @typed yes\r");
    wait_for("send-keys -K returns", || waiting.try_wait().unwrap().is_some());
    assert!(waiting.wait().unwrap().success());
    assert_eq!(ctx.fmt("w", "#{@typed} [#{@after}]"), "yes []");
    // the keys after the prompt's are typed into it; closed by another command
    let mut waiting = ctx.command().args(["send-keys", "-K", "-c", &client, "C-b", ":", "Q", "Z", "Q"]).stdout(quiet()).stderr(quiet()).spawn().unwrap();
    wait_for("keys typed into the prompt", || t.row(29).trim_end() == ":QZQ");
    std::thread::sleep(Duration::from_millis(300));
    assert!(waiting.try_wait().unwrap().is_none(), "send-keys -K returned while its prompt was open");
    ctx.ok(&["send-keys", "-K", "-c", &client, "Escape"]);
    wait_for("send-keys -K returns", || waiting.try_wait().unwrap().is_some());
    assert!(waiting.wait().unwrap().success());
    // the window menu does not wait
    ctx.ok(&["send-keys", "-K", "-c", &client, "C-b", "<"]);
    t.wait_screen("window menu", |s| s.contains("Kill"));
    ctx.ok(&["send-keys", "-K", "-c", &client, "Escape"]);
    t.wait_screen("menu closed", |s| !s.contains("Kill"));
    assert!(!ctx.capture("w").contains("QZQ"), "the prompt's keys reached the pane");
}

#[test]
fn send_keys_k_menus_and_prompts_a_binding_opens_take_the_later_keys() {
    // tmux 3.8a server_client_key_callback checks again, when the queue reaches a key,
    // for what takes keys (server_client_handle_key0 with check set). So a menu or a
    // command-prompt -b that a binding in the same send-keys opens gets the keys after it.
    let ctx = Ctx::new("sendk-later");
    let t = start(&ctx, "w");
    ctx.short_prompt("w");
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    ctx.ok(&["send-keys", "-K", "-c", &client, "C-b", "<", "Q", "Z", "Q"]);
    t.wait_screen("window menu", |s| s.contains("Kill"));
    ctx.ok(&["send-keys", "-K", "-c", &client, "Escape"]);
    t.wait_screen("menu closed", |s| !s.contains("Kill"));
    ctx.ok(&["bind-key", "-n", "F6", "command-prompt", "-b", "-p", "xx", "set -g @v '%%'"]);
    ctx.ok(&["bind-key", "-n", "F7", "set", "-g", "@f7", "yes"]);
    ctx.ok(&["send-keys", "-K", "-c", &client, "F6", "W", "Y", "E", "F7"]);
    wait_for("keys after the prompt are typed into it", || t.row(29).trim_end() == "xx WYE");
    ctx.ok(&["send-keys", "-K", "-c", &client, "Enter"]);
    wait_for("answered", || ctx.fmt("w", "[#{@v}]") == "[WYE]");
    assert_eq!(ctx.fmt("w", "[#{@f7}]"), "[]");
    assert!(!ctx.capture("w").contains("QZQ") && !ctx.capture("w").contains("WYE"));
}

#[test]
fn send_keys_k_binding_error_ends_only_that_binding() {
    // tmux 3.8: a key binding's commands are a group of their own (key_bindings_dispatch),
    // so an error removes only the rest of that binding (cmdq_remove_group); the other
    // keys and the commands after send-keys still run, and the exit status is 1
    let ctx = Ctx::new("sendk-error");
    let _t = start(&ctx, "w");
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    ctx.ok(&["bind-key", "-n", "F1", "display -p b1; select-window -t nosuch; display -p b2"]);
    ctx.ok(&["bind-key", "-n", "F2", "display -p c1"]);
    let out = ctx.command().args(["send-keys", "-K", "-c", &client, "F1", "F2", ";", "display", "-p", "after"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert_eq!(stdout.lines().map(str::trim_end).collect::<Vec<_>>(), ["b1", "c1", "after"], "stderr: {stderr}");
    assert!(stderr.contains("can't find window: nosuch"), "{stderr}");
    // an error after send-keys still ends its own command list
    let out = ctx.command().args(["send-keys", "-K", "-c", &client, "F2", ";", "select-window", "-t", "nosuch2", ";", "display", "-p", "after"]).output().unwrap();
    assert!(!out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().map(str::trim_end).collect::<Vec<_>>(), ["c1"]);
}

#[test]
fn menu_and_popup_lines_styles_and_closing_keys() {
    let ctx = Ctx::new("menu-look");
    let t = start(&ctx, "m");
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    // popups make the command wait until they close; display-menu returns at once
    let bg = |args: &[&str]| ctx.command().args(args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
    assert!(ctx.fails(&["display-menu", "-c", &client, "-b", "wavy", "x", "x", "display x"]).contains("menu-border-lines unknown value: wavy"));
    let mut w1 = bg(&["display-menu", "-c", &client, "-b", "double", "-x", "0", "-y", "10", "-T", "T", "First", "f", "display first"]);
    t.wait_screen("double menu border", |s| s.contains('╔') && s.contains("First"));
    wait_for("display-menu returns while the menu is open", || w1.try_wait().unwrap().is_some());
    assert!(t.contents().contains('╔'));
    t.send(b"\x1b");
    t.wait_screen("menu closed", |s| !s.contains('╔'));
    assert!(ctx.fails(&["display-popup", "-c", &client, "-b", "wavy", "true"]).contains("popup-border-lines unknown value: wavy"));
    // -b rounded; the command exits; without -k only Escape or C-c close it
    let mut w2 = bg(&["display-popup", "-c", &client, "-b", "rounded", "-w", "30", "-h", "8", "echo POPUP-DONE"]);
    t.wait_screen("rounded popup", |s| s.contains('╭') && s.contains("POPUP-DONE"));
    t.send(b"x");
    std::thread::sleep(Duration::from_millis(300));
    assert!(t.contents().contains('╭'), "a key other than Escape closed the popup");
    t.send(b"\x1b");
    t.wait_screen("popup closed", |s| !s.contains('╭'));
    // -k: any key closes it once the command has exited
    let mut w3 = bg(&["display-popup", "-c", &client, "-k", "-b", "heavy", "-w", "30", "-h", "8", "echo POPUP-K"]);
    t.wait_screen("heavy popup", |s| s.contains('┏') && s.contains("POPUP-K"));
    // The output is on the screen before the popup has seen its command exit (on
    // Windows that is after the process has ended and ConPTY's last output has been
    // read, see Flow::settle), and until then a key goes to the command (popup_key_cb):
    // the key is sent again until the popup closes.
    t.wait("popup closed by any key", || {
        if t.contents().contains('┏') {
            t.send(b"x");
        }
        !t.contents().contains('┏')
    });
    for w in [&mut w2, &mut w3] {
        wait_for("waiting command", || w.try_wait().unwrap().is_some());
    }
}

#[test]
fn attaching_and_typing_make_the_session_current() {
    let ctx = Ctx::new("p1fix-attcur");
    ctx.ok(&["new-session", "-d", "-s", "a", "sleep 100"]);
    ctx.ok(&["new-session", "-d", "-s", "b", "sleep 100"]);
    assert_eq!(ctx.ok(&["display-message", "-p", "#S"]), "b\n");
    // attaching updates the session's activity: commands from outside now use it,
    // with or without -c (cmd_find_best_session)
    let t = Term::attach(&ctx, &["attach-session", "-t", "a"], 80, 24);
    t.wait_screen("attach", |s| s.contains("[a]"));
    assert_eq!(ctx.ok(&["display-message", "-p", "#S"]), "a\n");
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]);
    assert_eq!(ctx.ok(&["display-message", "-p", "-c", client.trim(), "#S #{client_session}"]), "a a\n");
    ctx.ok(&["new-session", "-d", "-s", "c", "sleep 100"]);
    assert_eq!(ctx.ok(&["display-message", "-p", "-c", client.trim(), "#S #{client_session}"]), "c a\n");
    // so do keys from its client
    t.send(b"x");
    wait_for("key activity", || ctx.ok(&["display-message", "-p", "#S"]) == "a\n");
}

#[test]
fn refresh_client_l_reads_the_terminal_clipboard() {
    let ctx = Ctx::new("p1fix-clip");
    let t = start(&ctx, "clip");
    // replies nobody asked for are dropped
    t.send(b"\x1b]52;c;aWdub3JlZA==\x07");
    ctx.ok(&["set-option", "-g", "@sync", "1"]);
    assert_eq!(ctx.ok(&["list-buffers"]), "");
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]);
    ctx.ok(&["refresh-client", "-l", "-t", client.trim()]);
    // tty_clipboard_query: Ms with "?"
    t.wait("clipboard query", || t.sent_text().contains("\x1b]52;;?\x07"));
    // ConPTY keeps the query from the terminal (and the terminal's reply from a Windows
    // console client): the round trip only exists without it
    if cfg!(windows) {
        return;
    }
    t.send(b"\x1b]52;c;aGVsbG8gY2xpcA==\x07");
    wait_for("clipboard buffer", || ctx.ok(&["list-buffers", "-F", "#{buffer_sample}"]) == "hello clip\n");
    // the reply is not typed into the pane
    assert!(!ctx.capture("clip").contains("52;"));
}

#[test]
fn client_focus_flag_follows_focus_reports() {
    let ctx = Ctx::new("p1fix-focus");
    let t = start(&ctx, "fo");
    let flags = || ctx.ok(&["list-clients", "-F", "#{client_flags}"]);
    assert_eq!(flags(), "attached,focused,UTF-8\n");
    // tmux handles focus reports whatever focus-events says; a Windows console client only
    // reports focus once asked to (Enfcs): ConPTY drops the reports before and the console's
    // own focus records come whether or not the terminal was asked
    if cfg!(windows) {
        ctx.ok(&["set", "-g", "focus-events", "on"]);
        t.wait("focus reports asked for", || t.sent_text().contains("\x1b[?1004h"));
    }
    t.send(b"\x1b[O");
    t.wait("focus out", || flags() == "attached,UTF-8\n");
    t.send(b"\x1b[I");
    t.wait("focus in", || flags() == "attached,focused,UTF-8\n");
}

#[test]
fn readonly_client_send_keys_and_refresh_client_control_flags() {
    let ctx = Ctx::new("p1fix-rosend");
    ctx.ok(&["new-session", "-d", "-s", "s1", "-x", "80", "-y", "24", CAT]);
    let t = Term::attach(&ctx, &["attach-session", "-r", "-t", "s1"], 80, 24);
    t.wait_screen("readonly attach", |s| s.contains("[s1]"));
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    // the target client of send-keys may not be read-only (except for -X)
    assert_eq!(ctx.fails(&["send-keys", "-c", &client, "-t", "s1", "abc"]).trim(), "client is read-only");
    std::thread::sleep(Duration::from_millis(200));
    assert!(!ctx.capture("s1").contains("abc"));
    // a trailing ':' is trimmed from a client name
    assert_eq!(ctx.ok(&["display-message", "-p", "-c", &format!("{client}:"), "#{client_name}"]).trim(), client);
    // -A, -B and -C are for control clients, checked first
    for args in [["-C", "90x20"], ["-B", "x"], ["-A", "%0:on"]] {
        assert_eq!(ctx.fails(&["refresh-client", "-t", &client, args[0], args[1]]).trim(), "not a control client", "{args:?}");
    }
    drop(t);
}

#[test]
fn status_line_formats_have_no_pane_type() {
    let ctx = Ctx::new("p1fix-stype");
    ctx.ok(&["new-session", "-d", "-s", "s1", "-x", "60", "-y", "10", "sleep 100"]);
    let f = "#{session_format}#{window_format}#{pane_format}";
    ctx.ok(&["set", "-g", "status-left", &format!("L[{f}]")]);
    ctx.ok(&["set", "-g", "status-right", &format!("R[{f}]")]);
    ctx.ok(&["set", "-g", "window-status-current-format", &format!("W[{f}]")]);
    let t = Term::attach(&ctx, &["attach-session", "-t", "s1"], 60, 10);
    // format_defaults(ft, c, NULL, NULL, NULL); window entries are window formats
    t.wait_screen("status formats", |s| s.contains("L[000]W[010]") && s.contains("R[000]"));
}

#[test]
fn message_log_names_keys_messages_and_errors() {
    let ctx = Ctx::new("p1fix-msglog");
    let t = start(&ctx, "s1");
    ctx.ok(&["bind-key", "-n", "F5", "set", "-g", "@f5", "1"]);
    t.send(b"\x1b[15~");
    wait_for("F5 binding", || ctx.cmd(&["show-options", "-gv", "@f5"]).1 == "1\n");
    ctx.ok(&["display-message", "hello"]);
    ctx.fails(&["nosuch"]);
    ctx.fails(&["new-window", "-Q"]);
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    // send-keys -K: the bound commands are logged for the client that sent the keys
    ctx.ok(&["bind-key", "-n", "F6", "set", "-g", "@f6", "1"]);
    ctx.ok(&["send-keys", "-K", "-c", &client, "F6"]);
    let log: Vec<String> = ctx.ok(&["show-messages"]).lines().map(|l| l.split_once(' ').map_or(l, |x| x.1).to_string()).collect();
    let has = |want: &str| log.iter().any(|l| l == want);
    assert!(has(&format!("{client} key F5: set-option -g @f5 1")), "{log:?}");
    assert!(has(&format!("{client} message: hello")), "{log:?}");
    assert!(log.iter().any(|l| l.ends_with(" message: unknown command: nosuch") && l.starts_with("client-")), "{log:?}");
    assert!(log.iter().any(|l| l.ends_with(" message: command new-window: unknown flag -Q")), "{log:?}");
    let f6 = log.iter().find(|l| l.ends_with("command: set-option -g @f6 1")).expect("F6 logged");
    assert!(!f6.starts_with(&format!("{client} ")), "{f6}");
    // -T: the terminal and its tty_term flags (VT100-like, 0x20)
    let term = ctx.ok(&["show-messages", "-T"]);
    let flags = term.split("flags=0x").nth(1).and_then(|r| r.split(':').next()).and_then(|h| u32::from_str_radix(h, 16).ok()).unwrap();
    assert!(term.starts_with("Terminal 0: ") && flags & 0x20 != 0, "{term}");
    drop(t);
}

#[cfg(unix)]
#[test]
fn client_theme_detection_and_pane_colours() {
    // tmux 3.8: the client asks its terminal for the theme (mode 2031, DSR 996) and colours
    // (OSC 10/11); builtin UI colours follow the detected theme on 256+ colour terminals.
    let ctx = Ctx::new("theme");
    ctx.ok(&["new-session", "-d", "-s", "th", "-x", "80", "-y", "24", "printf '\\033]11;#00ff00\\007'; sleep 30"]);
    let t = Term::attach(&ctx, &["-T", "RGB", "attach", "-t", "th"], 80, 24);
    t.wait_screen("status", |s| s.contains("[th]"));
    assert!(t.raw_text().contains("\x1b[?2031h\x1b[?996n"), "theme subscription and query");
    assert!(t.raw_text().contains("\x1b]10;?\x1b\\\x1b]11;?\x1b\\"), "colour queries");
    // nothing reported yet: the dark theme (status bg yellowgreen)
    wait_for("dark status", || t.raw_text().contains("48;2;154;205;50"));
    // the pane's own OSC 11 colour is its default background
    assert!(t.raw_text().contains("48;2;0;255;0"), "pane background");
    // a light background reply infers the light theme without setting client_theme
    t.send(b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\");
    wait_for("light status", || t.raw_text().contains("48;2;46;139;87"));
    assert_eq!(ctx.ok(&["list-clients", "-F", "[#{client_theme}]"]).trim(), "[]");
    // a theme report wins over the background
    t.send(b"\x1b[?997;1n");
    wait_for("reported theme", || ctx.ok(&["list-clients", "-F", "#{client_theme}"]).trim() == "dark");
    ctx.ok(&["set", "-s", "theme", "terminal"]);
    // theme terminal: the old ANSI colours (black on green)
    wait_for("terminal colours", || t.raw_text().contains("\x1b[0;30;42m"));
}

#[test]
fn display_message_line_partial_format_and_vi_prompt() {
    let ctx = Ctx::new("display-messages");
    let t = start(&ctx, "s");
    ctx.ok(&["set", "-t", "s", "status", "2"]);
    ctx.ok(&["set", "-t", "s", "status-format[0]", "FIRST"]);
    ctx.ok(&["set", "-t", "s", "status-format[1]", "SECOND preserved"]);
    ctx.ok(&["set", "-t", "s", "message-line", "4"]);
    ctx.ok(&["set", "-t", "s", "message-style", "fg=red"]);
    ctx.ok(&["set", "-t", "s", "message-format", "#[#{E:message-style}]#{message}"]);
    ctx.ok(&["display-message", "-d", "5000", "Hi"]);
    wait_for("partial message", || t.row(29).starts_with("HiCOND preserved"));
    assert!(t.row(28).starts_with("FIRST"));
    t.send(b"\x1b");
    ctx.ok(&["set", "-t", "s", "message-style", "fg=red,fill=blue"]);
    ctx.ok(&["display-message", "-d", "5000", "Hi"]);
    wait_for("filled message", || t.row(29).trim_end() == "Hi");
    t.send(b"\x1b");
    ctx.ok(&["set", "-t", "s", "message-format", "#[#{?#{command_prompt},#{E:message-command-style},#{E:message-style}}]#{message}"]);
    ctx.ok(&["set", "-t", "s", "message-command-style", "fg=green,fill=black"]);
    ctx.ok(&["set", "-t", "s", "status-keys", "vi"]);
    t.prefix(b"T");
    t.send(b"\x15abc");
    t.send(b"\x1b");
    wait_for("vi command style", || t.screen.lock().unwrap().screen().cell(29, 0).unwrap().fgcolor() == vt100::Color::Idx(2));
    // Escape moves left once: x removes c, then append replaces it with Z.
    t.send(b"xaZ\r");
    wait_for("vi title editing", || ctx.fmt("s", "#{pane_title}") == "abZ");
    ctx.ok(&["set", "-t", "s", "status-keys", "emacs"]);
    t.prefix(b"T"); t.send(b"\x15changed\x1b");
    assert_eq!(ctx.fmt("s", "#{pane_title}"), "abZ");
}

#[test]
fn display_scrollbars_reserve_overlay_timeout_hover_and_mouse() {
    let ctx = Ctx::new("display-scrollbar");
    let t = start(&ctx, "s");
    ctx.ok(&["set", "-p", "-t", "s", "pane-scrollbars-style", "fg=red,bg=blue,width=2,pad=1"]);
    ctx.ok(&["setw", "-t", "s", "pane-scrollbars", "on"]);
    wait_for("reserved scrollbar", || ctx.fmt("s", "#{pane_width}") == "97");
    wait_for("right scrollbar", || t.screen.lock().unwrap().screen().cell(27, 99).unwrap().bgcolor() == vt100::Color::Idx(1));
    ctx.ok(&["setw", "-t", "s", "pane-scrollbars-position", "left"]);
    wait_for("left scrollbar", || t.screen.lock().unwrap().screen().cell(27, 0).unwrap().bgcolor() == vt100::Color::Idx(1));
    ctx.ok(&["setw", "-t", "s", "pane-scrollbars-timeout", "200"]);
    ctx.ok(&["setw", "-t", "s", "pane-scrollbars", "auto-hide"]);
    wait_for("overlay width", || ctx.fmt("s", "#{pane_width}") == "100");
    t.send(b"\x1b[<35;1;2M");
    wait_for("hover shows scrollbar", || t.screen.lock().unwrap().screen().cell(27, 0).unwrap().bgcolor() == vt100::Color::Idx(1));
    t.send(b"\x1b[<35;50;2M");
    wait_for("timeout hides scrollbar", || t.screen.lock().unwrap().screen().cell(27, 0).unwrap().bgcolor() != vt100::Color::Idx(1));
    t.prefix(b"[");
    ctx.ok(&["send-keys", "-t", "s", "-X", "page-up"]);
    wait_for("scroll shows scrollbar", || matches!(t.screen.lock().unwrap().screen().cell(27, 0).unwrap().bgcolor(), vt100::Color::Idx(1 | 4)));
    ctx.ok(&["copy-mode", "-q", "-t", "s"]);
    ctx.ok(&["setw", "-t", "s", "pane-scrollbars", "modal"]);
    t.send(b"\x1b[<35;1;2M");
    assert_eq!(ctx.fmt("s", "#{pane_width}"), "100");
    ctx.ok(&["setw", "-t", "s", "pane-scrollbars", "on"]);
    t.send(typed_lines(120).as_bytes());
    wait_for("history for scrollbar click", || ctx.fmt("s", "#{history_size}").parse::<usize>().unwrap_or(0) > 30);
    t.mouse(0, 0, 1, false);
    t.mouse(0, 0, 1, true);
    wait_for("scrollbar page-up binding", || ctx.fmt("s", "#{pane_in_mode}") == "1");
    assert!(ctx.fmt("s", "#{scroll_position}").parse::<usize>().unwrap() > 0);
}

#[test]
fn display_border_indicators_and_fill_inside_outside_window() {
    let ctx = Ctx::new("display-fill");
    let t = start(&ctx, "s");
    ctx.ok(&["setw", "-t", "s", "window-size", "manual"]);
    ctx.ok(&["resize-window", "-t", "s", "-x", "70", "-y", "20"]);
    ctx.ok(&["setw", "-t", "s", "fill-character", "#{?is_inside,.,~}"]);
    wait_for("outside fill", || t.row(22).starts_with("~~~~"));
    ctx.ok(&["split-window", "-h", "-t", "s"]);
    ctx.ok(&["setw", "-t", "s", "pane-border-indicators", "both"]);
    t.wait_screen("border arrows with both", |s| s.contains('→'));
    ctx.ok(&["setw", "-t", "s", "pane-border-indicators", "off"]);
    wait_for("arrows off", || !t.contents().contains('→'));
    ctx.ok(&["setw", "-t", "s", "pane-border-indicators", "arrows"]);
    t.wait_screen("border arrows", |s| s.contains('→'));
}

#[test]
fn display_menu_and_popup_use_configured_border_lines() {
    let ctx = Ctx::new("display-boxes");
    let t = start(&ctx, "s");
    ctx.ok(&["setw", "-t", "s", "menu-border-lines", "double"]);
    t.prefix(b">");
    t.wait_screen("double menu border", |s| s.contains('╔') && s.contains("Horizontal Split"));
    t.send(b"\x1b");
    ctx.ok(&["setw", "-t", "s", "popup-border-lines", "rounded"]);
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    let mut popup = ctx.command().args(["display-popup", "-c", &client, "-w", "30", "-h", "8", "-E", "echo popup; sleep 10"]).spawn().unwrap();
    t.wait_screen("rounded popup border", |s| s.contains('╭') && s.contains("popup"));
    t.send(b"\x1b");
    assert!(popup.wait().unwrap().success());
}

#[test]
fn display_prompt_label_then_input_and_command_mode_base_style() {
    let ctx = Ctx::new("display-prompt");
    let t = start(&ctx, "s");
    // A cursor left in the pending-wrap state after the last column is shown on that column by a
    // real terminal; ConPTY skips the redundant move there, so read it the way the terminal shows it.
    let cursor = || {
        let screen = t.screen.lock().unwrap();
        let (row, col) = screen.screen().cursor_position();
        (row, col.min(screen.screen().size().1.get() - 1))
    };
    // tmux 3.8 prompt_layout: message-format is the label, the input follows it
    ctx.ok(&["set", "-t", "s", "message-format", "[#{message}]"]);
    // (the input is typed once the prompt shows, so that the label is seen alone first, and
    // the next prompt is opened once the last has closed)
    let closed = || t.wait("prompt closed", || { let r = t.row(29); !r.contains("[:]") && !r.starts_with(':') });
    t.prefix(b":");
    t.wait("prompt", || t.row(29).starts_with("[:]"));
    t.send(b"abc");
    t.wait("label then input", || t.row(29).starts_with("[:]abc") && cursor() == (29, 6));
    t.send(b"\x03");
    closed();
    // aligned in the message-style area, the rest of the area filled
    ctx.ok(&["set", "-t", "s", "message-style", "bg=red,width=30,align=right,fill=blue"]);
    t.prefix(b":");
    t.wait("right aligned prompt opens", || t.row(29).trim_end().ends_with("[:]"));
    t.send(b"abc");
    // (ConPTY may write the blank under the cursor in the last column as a space)
    t.wait("right aligned prompt", || t.row(29).trim_end().ends_with("[:]abc") && cursor() == (29, 99));
    assert_eq!(t.screen.lock().unwrap().screen().cell(29, 70).unwrap().bgcolor(), vt100::Color::Idx(4));
    assert!(t.row(29).starts_with("[s]"));
    t.send(b"\x03");
    closed();
    // long input scrolls so the cursor stays in the area
    ctx.ok(&["set", "-u", "-t", "s", "message-style"]);
    ctx.ok(&["set", "-u", "-t", "s", "message-format"]);
    t.prefix(b":");
    t.wait("unstyled prompt", || t.row(29).starts_with(':'));
    t.send(&[b'x'; 120]);
    t.wait("scrolled input", || cursor() == (29, 99) && t.row(29).starts_with(":xxx"));
    t.send(b"\x03");
    closed();
    // vi command mode: message-command-style is the base, not message-style
    ctx.ok(&["set", "-t", "s", "status-keys", "vi"]);
    ctx.ok(&["set", "-t", "s", "message-command-style", "bg=green"]);
    t.prefix(b":");
    t.wait("vi prompt", || t.row(29).starts_with(':'));
    t.send(b"abc");
    std::thread::sleep(Duration::from_millis(100));
    t.send(b"\x1b");
    t.wait("command mode", || t.screen.lock().unwrap().screen().cell(29, 0).unwrap().bgcolor() == vt100::Color::Idx(2) && cursor() == (29, 3));
    assert_eq!(t.screen.lock().unwrap().screen().cell(29, 0).unwrap().fgcolor(), vt100::Color::Default);
}

#[test]
fn display_window_edges_fill_style_and_arrows_of_every_pane() {
    let ctx = Ctx::new("display-edges");
    let t = start(&ctx, "s");
    ctx.ok(&["setw", "-t", "s", "window-size", "manual"]);
    ctx.ok(&["resize-window", "-t", "s", "-x", "70", "-y", "20"]);
    // the window's right and bottom edges are borders, ┘ at the corner
    wait_for("window edges", || t.row(20).starts_with("──") && t.row(20).chars().nth(70) == Some('┘') && t.row(0).chars().nth(70) == Some('│'));
    // fill colours go over pane-border-style
    ctx.ok(&["setw", "-t", "s", "pane-border-style", "fg=red"]);
    ctx.ok(&["setw", "-t", "s", "fill-character", "a"]);
    wait_for("fill over border style", || t.row(25).starts_with("aaa"));
    assert_eq!(t.screen.lock().unwrap().screen().cell(25, 0).unwrap().fgcolor(), vt100::Color::Idx(1));
    ctx.ok(&["setw", "-t", "s", "window-size", "latest"]);
    // every pane marks arrow cells; those next to the active pane point at it
    ctx.ok(&["setw", "-t", "s", "pane-border-indicators", "arrows"]);
    ctx.ok(&["split-window", "-h", "-t", "s"]);
    ctx.ok(&["split-window", "-v", "-t", "s"]);
    ctx.ok(&["select-pane", "-t", "s.0"]);
    t.wait_screen("two arrows at the left pane", |s| s.matches('←').count() == 2 && !s.contains('↓'));
}

#[test]
fn display_auto_hide_scrollbar_shows_only_when_scrolling_and_draws_pad() {
    let ctx = Ctx::new("display-autohide");
    let t = start(&ctx, "s");
    let bg = |y: u16, x: u16| t.screen.lock().unwrap().screen().cell(y, x).unwrap().bgcolor();
    t.send(typed_lines(120).as_bytes());
    wait_for("history", || ctx.fmt("s", "#{history_size}").parse::<usize>().unwrap_or(0) > 30);
    ctx.ok(&["setw", "-t", "s", "pane-scrollbars-style", "fg=red,bg=blue,width=2,pad=2"]);
    ctx.ok(&["setw", "-t", "s", "pane-scrollbars-timeout", "300"]);
    ctx.ok(&["setw", "-t", "s", "pane-scrollbars", "auto-hide"]);
    // entering copy mode or moving without scrolling does not show it
    ctx.ok(&["copy-mode", "-t", "s"]);
    ctx.ok(&["send-keys", "-t", "s", "-X", "cursor-up"]);
    std::thread::sleep(Duration::from_millis(150));
    assert_ne!(bg(20, 99), vt100::Color::Idx(4));
    // scrolling shows it over the pane: the bar, then the pad in pane colours
    ctx.ok(&["send-keys", "-t", "s", "-X", "history-top"]);
    wait_for("scrolled scrollbar", || bg(20, 99) == vt100::Color::Idx(4) && bg(20, 98) == vt100::Color::Idx(4));
    assert_eq!(bg(20, 97), vt100::Color::Default);
    assert_eq!(t.row(20).chars().nth(96), Some(' '));
    assert_eq!(bg(0, 99), vt100::Color::Idx(1));
    wait_for("hidden after the timeout", || bg(20, 99) != vt100::Color::Idx(4));
    ctx.ok(&["send-keys", "-t", "s", "-X", "cancel"]);
    // width below 1 is 1, colours from the default style
    ctx.ok(&["setw", "-t", "s", "pane-scrollbars-style", "width=0"]);
    ctx.ok(&["setw", "-t", "s", "pane-scrollbars", "on"]);
    wait_for("default width", || ctx.fmt("s", "#{pane_width}") == "99" && bg(20, 99) != vt100::Color::Default);
}

#[test]
fn display_message_keys_prompt_words_and_menu_flags() {
    let ctx = Ctx::new("display-keys");
    let t = start(&ctx, "s");
    let cursor = || t.screen.lock().unwrap().screen().cursor_position();
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    // display-time 0: the message stays until a key, which is then handled
    ctx.ok(&["set", "-t", "s", "display-time", "0"]);
    ctx.ok(&["display-message", "-c", &client, "zero-time"]);
    wait_for("message", || t.row(29).starts_with("zero-time"));
    std::thread::sleep(Duration::from_millis(900));
    assert!(t.row(29).starts_with("zero-time"));
    t.send(b"echo keyed-1");
    wait_for("key clears message and reaches the pane", || !t.row(29).starts_with("zero-time") && ctx.capture("s").contains("keyed-1"));
    t.send(b"\x15");
    // -N with a timer: keys are ignored while it shows
    ctx.ok(&["display-message", "-c", &client, "-N", "-d", "3000", "ignoring"]);
    wait_for("-N message", || t.row(29).starts_with("ignoring"));
    t.send(b"echo dropped-2");
    std::thread::sleep(Duration::from_millis(300));
    assert!(t.row(29).starts_with("ignoring"));
    assert!(!ctx.capture("s").contains("dropped-2"));
    wait_for("-N message times out", || !t.row(29).starts_with("ignoring"));
    // vi words: separators are words of their own; j is history down (empty)
    ctx.ok(&["set", "-t", "s", "status-keys", "vi"]);
    t.prefix(b":");
    t.send(b"set foo-bar.baz qux");
    std::thread::sleep(Duration::from_millis(100));
    t.send(b"\x1b");
    t.send(b"0w");
    wait_for("w to the word", || cursor() == (29, 5));
    t.send(b"w");
    wait_for("w stops at a separator", || cursor() == (29, 8));
    t.send(b"e");
    wait_for("e to the end of bar", || cursor() == (29, 11));
    t.send(b"j");
    wait_for("j empties the line", || t.row(29).trim_end() == ":");
    t.send(b"q");
    // emacs: C-v quotes the next key, M-f stops at a separator
    ctx.ok(&["set", "-t", "s", "status-keys", "emacs"]);
    t.prefix(b":");
    t.send(b"ab-cd\x01\x1bf");
    wait_for("M-f to the end of ab", || cursor() == (29, 3));
    t.send(b"\x05\x16\x01");
    wait_for("quoted C-a", || t.row(29).starts_with(":ab-cd^A"));
    t.send(b"\x03");
    // display-menu -b and -S override the options
    ctx.ok(&["display-menu", "-c", &client, "-b", "double", "-S", "fg=red", "-x", "0", "-y", "10", "Item", "i", ""]);
    t.wait_screen("double menu", |s| s.contains('╔') && s.contains("Item"));
    let top = t.contents().lines().position(|l| l.contains('╔')).unwrap() as u16;
    assert_eq!(t.screen.lock().unwrap().screen().cell(top, 0).unwrap().fgcolor(), vt100::Color::Idx(1));
    t.send(b"\x1b");
    wait_for("menu closed", || !t.contents().contains('╔'));
    assert!(ctx.command().args(["display-menu", "-b", "bad", "Item", "i", ""]).output().unwrap().stderr.starts_with(b"menu-border-lines unknown value: bad"));
}

#[test]
fn display_prompt_flags_completion_and_mouse_like_tmux_3_8() {
    let ctx = Ctx::new("display-prompt38");
    let t = start(&ctx, "s");
    ctx.short_prompt("s");
    let cursor = || t.screen.lock().unwrap().screen().cursor_position();
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    ctx.ok(&["set", "-g", "display-time", "5000"]);
    let prompt = |args: &[&str]| {
        let mut a = vec!["command-prompt", "-b", "-t", &client];
        a.extend_from_slice(args);
        ctx.ok(&a);
        std::thread::sleep(Duration::from_millis(150));
    };
    // (keys this terminal sends and prompts another client opens are not ordered: each
    // waits for the last to be seen, so a loaded host cannot reorder them)
    // -N: a key that is not a digit runs the command and then goes to the pane
    t.send(b"echo ");
    wait_for("echo typed", || ctx.capture("s").contains("echo"));
    // (a message the command showed would be cleared by the z queued behind it, as in
    // tmux 3.8a, so it sets an option)
    prompt(&["-N", "-p", "num:", "set -g @num '%%'"]);
    t.send(b"12z");
    wait_for("numeric done", || ctx.fmt("s", "#{@num}") == "12");
    wait_for("z typed into the pane", || ctx.capture("s").contains("echo z"));
    let typed = ctx.fmt("s", "#{cursor_x},#{cursor_y}");
    t.send(b"\x15");
    wait_for("line cleared", || ctx.fmt("s", "#{cursor_x},#{cursor_y}") != typed);
    // -1 takes control keys and BSpace as one character
    prompt(&["-1", "-p", "one:", "set -g @one '%%'"]);
    t.send(b"\x01");
    wait_for("C-a", || ctx.ok(&["show", "-gv", "@one"]) == "\x01\n");
    prompt(&["-1", "-p", "one:", "set -g @one '%%'"]);
    t.send(b"\x7f");
    wait_for("BSpace", || ctx.ok(&["show", "-gv", "@one"]) == "\x7f\n");
    // -1 with -I text closes without running anything
    prompt(&["-1", "-I", "ab", "-p", "one:", "set -g @one '%%'"]);
    t.send(b"q");
    wait_for("closed", || !t.row(29).starts_with("one:"));
    assert_eq!(ctx.ok(&["show", "-gv", "@one"]), "\x7f\n");
    // -i runs the template on every change after '=', C-s/C-r give '+'/'-'
    prompt(&["-i", "-I", "zz", "-p", "inc:", "set -g @inc '%%'"]);
    wait_for("start", || ctx.ok(&["show", "-gv", "@inc"]) == "=\n");
    t.send(b"\x13");
    wait_for("C-s on empty takes -I", || ctx.ok(&["show", "-gv", "@inc"]) == "=zz\n");
    t.send(b"y\x12");
    wait_for("C-r", || ctx.ok(&["show", "-gv", "@inc"]) == "-zzy\n");
    t.send(b"\x7f");
    wait_for("BSpace", || ctx.ok(&["show", "-gv", "@inc"]) == "=zz\n");
    t.send(b"\r");
    wait_for("Enter closes", || !t.row(29).starts_with("inc:"));
    assert_eq!(ctx.ok(&["show", "-gv", "@inc"]), "=zz\n");
    // %%% escapes double quotes; empty input runs the command too
    prompt(&["-p", "q:", "display \"got [%%%]\""]);
    t.send(b"a\"b\r");
    wait_for("quote3", || t.row(29).starts_with("got [a\"b]"));
    prompt(&["-p", "q:", "display \"empty [%%]\""]);
    t.send(b"\r");
    wait_for("empty input", || t.row(29).starts_with("empty []"));
    // confirm-before puts a space after the prompt; -l adds none
    ctx.ok(&["confirm-before", "-b", "-t", &client, "display yes"]);
    wait_for("confirm", || t.row(29).starts_with("Confirm 'display-message'? (y/n)"));
    assert_eq!(cursor(), (29, 33));
    t.send(b"n");
    wait_for("confirm closed", || !t.row(29).starts_with("Confirm"));
    prompt(&["-l", "-p", "a:,b:", "-I", "x,y", "display \"%1\""]);
    wait_for("literal", || t.row(29).starts_with("a:,b:x,y"));
    assert_eq!(cursor(), (29, 8));
    t.send(b"\x03");
    // Tab completes to the common prefix, then lists the matches after the input
    t.prefix(b":");
    wait_for("command prompt", || t.row(29).trim_end() == ":");
    t.send(b"sel\t");
    wait_for("common prefix", || t.row(29).trim_end() == ":select-");
    t.send(b"\t");
    wait_for("matches", || t.row(29).trim_end() == ":select- select-layout select-pane select-window");
    assert_eq!(cursor(), (29, 8));
    // a click on a match picks it, a click in the input moves the cursor
    ctx.ok(&["set", "-g", "mouse", "on"]);
    t.mouse(0, 25, 29, false);
    t.mouse(0, 25, 29, true);
    wait_for("picked", || t.row(29).trim_end() == ":select-pane");
    t.send(b"\x15display hello world");
    t.mouse(0, 4, 29, false);
    t.mouse(0, 4, 29, true);
    wait_for("cursor moved", || cursor() == (29, 4));
    t.send(b"X");
    wait_for("typed at the cursor", || t.row(29).starts_with(":disXplay hello world"));
    t.send(b"\x03");
    // errors start with a capital and their # are text; a click clears a message
    t.prefix(b":");
    wait_for("command prompt again", || t.row(29).trim_end() == ":");
    t.send(b"x#[reverse]zz##q\r");
    wait_for("error", || t.row(29).starts_with("Unknown command: x#[reverse]zz##q"));
    t.mouse(0, 10, 5, false);
    t.mouse(0, 10, 5, true);
    wait_for("click clears the message", || !t.row(29).starts_with("Can't"));
}

#[test]
fn display_menu_popup_positions_and_pane_prompt_like_tmux_3_8() {
    let ctx = Ctx::new("display-pos38");
    let t = start(&ctx, "s");
    fix_title(&ctx, "s");
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    let rows = || t.contents().lines().map(str::to_string).collect::<Vec<_>>();
    let row_of = |pat: &str| rows().iter().position(|l| l.contains(pat));
    // display-popup waits for the popup to close
    let popup = |args: &[&str]| {
        let mut a = vec!["display-popup", "-c", &client];
        a.extend_from_slice(args);
        ctx.command().args(&a).spawn().unwrap()
    };
    // menus are placed inside the window, above a bottom status line
    ctx.ok(&["display-menu", "-c", &client, "-x", "10", "-y", "100%", "-T", "T", "First", "a", "display 1"]);
    wait_for("menu", || row_of("First").is_some());
    assert_eq!(row_of("└"), Some(28));
    assert!(t.row(29).contains("[s]"));
    t.send(b"q");
    wait_for("menu closed", || row_of("First").is_none());
    // and below one at the top
    ctx.ok(&["set", "-g", "status-position", "top"]);
    ctx.ok(&["display-menu", "-c", &client, "-x", "10", "-y", "0", "-T", "T", "First", "a", "display 1"]);
    wait_for("top menu", || row_of("First").is_some());
    assert_eq!(row_of("┌"), Some(1));
    t.send(b"q");
    wait_for("menu closed", || row_of("First").is_none());
    ctx.ok(&["set", "-g", "status-position", "bottom"]);
    // popup -x/-y take letters and formats; y is the bottom row
    let hi = print_then_sleep("hi", 10);
    let mut p1 = popup(&["-x", "#{e|+:2,3}", "-y", "6", "-w", "12", "-h", "4", &hi]);
    wait_for("popup", || row_of("hi").is_some());
    assert_eq!(row_of("┌"), Some(2));
    assert_eq!(rows()[2].find('┌'), Some(5));
    // Escape closes a popup without -E even while its command runs
    t.send(b"\x1b");
    wait_for("popup closed", || row_of("┌").is_none());
    wait_for("popup client exits", || p1.try_wait().unwrap().is_some());
    // popups are drawn over the status line
    let mut p2 = popup(&["-x", "R", "-y", "100%", "-w", "12", "-h", "4", &hi]);
    wait_for("popup over status", || t.row(29).contains('└'));
    assert_eq!(t.row(29).find('└'), Some(88));
    t.send(b"\x03");
    wait_for("popup closed", || row_of("┌").is_none());
    wait_for("popup client exits", || p2.try_wait().unwrap().is_some());
    // after its command exits, a key that is not Escape leaves it open
    let mut p3 = popup(&["-x", "0", "-y", "0", "-w", "12", "-h", "4", sh("printf noE", "[Console]::Write('noE')")]);
    wait_for("popup", || row_of("noE").is_some());
    std::thread::sleep(Duration::from_millis(300));
    t.send(b"q");
    std::thread::sleep(Duration::from_millis(300));
    assert!(row_of("noE").is_some());
    t.send(b"\x1b");
    wait_for("popup closed", || row_of("noE").is_none());
    wait_for("popup client exits", || p3.try_wait().unwrap().is_some());
    // command-prompt -P prompts on the pane's last line, the status line stays
    ctx.ok(&["command-prompt", "-b", "-P", "-t", &client, "-p", "pane:", "set -g @pp '%%'"]);
    wait_for("pane prompt", || t.row(28).starts_with("pane: "));
    assert!(t.row(29).contains("[s]"));
    t.send(b"hi\r");
    wait_for("pane prompt done", || ctx.ok(&["show", "-gv", "@pp"]) == "hi\n");
    assert!(!t.row(28).starts_with("pane:"));
    // copy-mode searches prompt in the pane too
    t.prefix(b"[");
    t.send(b"\x12");
    wait_for("search prompt in the pane", || t.row(28).starts_with("(search up) "));
    t.send(b"\x1b");
    wait_for("search prompt closed", || !t.row(28).starts_with("(search up)"));
    t.send(b"q");
}

#[test]
fn display_border_lines_spaces_none_and_numbers() {
    let ctx = Ctx::new("display-lines38");
    let t = start(&ctx, "s");
    ctx.ok(&["set", "-g", "status", "off"]);
    ctx.ok(&["split-window", "-h", "-t", "s"]);
    ctx.ok(&["split-window", "-v", "-t", "s"]);
    let x = ctx.fmt("s", "#{pane_left}").trim().parse::<usize>().unwrap() - 1;
    let y = ctx.fmt("s", "#{pane_top}").trim().parse::<u16>().unwrap() - 1;
    wait_for("borders", || t.row(0).chars().nth(x) == Some('│'));
    for lines in ["spaces", "none"] {
        ctx.ok(&["set", "-g", "pane-border-lines", lines]);
        wait_for(lines, || !t.contents().contains('│') && !t.contents().contains('─'));
    }
    // number: the pane's index; a junction next to the active pane is its number
    ctx.ok(&["set", "-g", "pane-border-lines", "number"]);
    wait_for("numbers", || t.row(1).chars().nth(x) == Some('0'));
    assert_eq!(t.row(y).chars().nth(x), Some('2'));
    assert_eq!(t.row(y).chars().nth(x + 1), Some('2'));
    assert_eq!(t.row(y + 1).chars().nth(x), Some('2'));
}

#[test]
fn display_scrollbar_clicks_slider_drag_and_modes_like_tmux_3_8() {
    let ctx = Ctx::new("display-sb38");
    let t = start(&ctx, "s");
    let bg = |y: u16, x: u16| t.screen.lock().unwrap().screen().cell(y, x).unwrap().bgcolor();
    ctx.ok(&["set", "-g", "status", "off"]);
    ctx.ok(&["set", "-g", "mouse", "on"]);
    t.send(typed_lines(120).as_bytes());
    wait_for("history", || ctx.fmt("s", "#{history_size}").parse::<usize>().unwrap_or(0) > 30);
    ctx.ok(&["setw", "-t", "s", "pane-scrollbars-style", "fg=red,bg=blue"]);
    ctx.ok(&["setw", "-t", "s", "pane-scrollbars-timeout", "300"]);
    ctx.ok(&["setw", "-t", "s", "pane-scrollbars", "auto-hide"]);
    // history-bottom at the bottom does not scroll, so the bar stays hidden
    ctx.ok(&["copy-mode", "-t", "s"]);
    ctx.ok(&["send-keys", "-t", "s", "-X", "history-bottom"]);
    std::thread::sleep(Duration::from_millis(150));
    assert_ne!(bg(20, 99), vt100::Color::Idx(4));
    ctx.ok(&["send-keys", "-t", "s", "-X", "cancel"]);
    // a hidden auto-hide bar takes no clicks
    wait_for("out of copy mode", || ctx.fmt("s", "#{pane_in_mode}") == "0");
    t.mouse(0, 99, 10, false);
    t.mouse(0, 99, 10, true);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(ctx.fmt("s", "#{pane_in_mode}"), "0");
    // with a pane status line at the top, its row is a border, not the bar
    ctx.ok(&["setw", "-t", "s", "pane-scrollbars", "on"]);
    ctx.ok(&["setw", "-t", "s", "pane-border-status", "top"]);
    wait_for("bar", || bg(10, 99) != vt100::Color::Default);
    t.mouse(0, 99, 0, false);
    t.mouse(0, 99, 0, true);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(ctx.fmt("s", "#{pane_in_mode}"), "0");
    ctx.ok(&["setw", "-t", "s", "pane-border-status", "off"]);
    // dragging the slider keeps the grabbed point under the mouse
    ctx.ok(&["copy-mode", "-t", "s"]);
    let hsize: i64 = ctx.fmt("s", "#{history_size}").parse().unwrap();
    let h = 30i64;
    let (slider_h, slider_y) = ((h * h / (hsize + h)).max(1), (h + 1) * hsize / (hsize + h));
    let grab = (slider_y + slider_h - 1) as u16;
    wait_for("slider drawn", || bg(grab, 99) == vt100::Color::Idx(1));
    t.mouse(0, 99, grab, false);
    t.mouse(32, 99, grab - 1, false);
    let top = ((slider_y - 1) as f64 * ((hsize + h) as f64 / h as f64)) as i64;
    wait_for("dragged one row", || ctx.fmt("s", "#{scroll_position}") == (hsize - top).to_string());
    t.mouse(32, 99, 0, false);
    t.mouse(0, 99, 0, true);
    wait_for("dragged to the top", || ctx.fmt("s", "#{scroll_position}") == hsize.to_string());
    ctx.ok(&["send-keys", "-t", "s", "-X", "cancel"]);
    // clock mode keeps the bar, with a slider the full height (no history)
    ctx.ok(&["clock-mode", "-t", "s"]);
    wait_for("clock bar", || bg(0, 99) == vt100::Color::Idx(1) && bg(29, 99) == vt100::Color::Idx(1));
    assert_eq!(ctx.fmt("s", "#{pane_width}"), "99");
}

#[test]
fn display_pane_status_alignment_scrollbar_offset_and_arrows() {
    let ctx = Ctx::new("display-bstatus38");
    let t = start(&ctx, "s");
    ctx.ok(&["set", "-g", "status", "off"]);
    ctx.ok(&["set", "-g", "mouse", "on"]);
    ctx.ok(&["split-window", "-h", "-t", "s"]);
    ctx.ok(&["select-pane", "-t", "s:0.0", "-T", "t0"]);
    ctx.ok(&["select-pane", "-t", "s:0.1", "-T", "t1"]);
    let sep = ctx.fmt("s", "#{pane_left}").trim().parse::<usize>().unwrap() - 1;
    ctx.ok(&["set", "-g", "pane-border-status", "top"]);
    // #[align=right] in pane-border-format puts the buttons at the right end
    wait_for("pane status", || t.row(0).starts_with("──0 \"t0\"─"));
    let row: Vec<char> = t.row(0).chars().collect();
    assert_eq!(row[sep - 3..sep].iter().collect::<String>(), "[x]", "{}", t.row(0));
    assert_eq!(row[sep], '┬');
    // with the scrollbar on the left the line moves with the pane content
    ctx.ok(&["set", "-g", "pane-scrollbars", "on"]);
    ctx.ok(&["set", "-g", "pane-scrollbars-position", "left"]);
    wait_for("shifted", || t.row(0).starts_with("───0 \"t0\"─"));
    // arrows: on the status line before the active pane's text, and one row
    // below the pane's first row on the side border
    ctx.ok(&["set", "-g", "pane-border-indicators", "arrows"]);
    wait_for("status arrow", || t.row(0).chars().nth(sep + 3) == Some('↓'));
    assert_eq!(t.row(2).chars().nth(sep), Some('→'));
    assert_eq!(t.row(1).chars().nth(sep), Some('│'));
}

#[test]
fn display_prompt_cursor_style_and_colour() {
    let ctx = Ctx::new("display-pcursor");
    let t = start(&ctx, "s");
    ctx.ok(&["set", "-g", "prompt-cursor-style", "bar"]);
    ctx.ok(&["set", "-g", "prompt-cursor-colour", "red"]);
    t.prefix(b":");
    t.wait("prompt cursor", || t.sent_text().contains("\x1b[6 q") && t.sent_text().contains("\x1b]12;rgb:80/00/00\x07"));
    t.send(b"\x03");
    t.wait("cursor colour reset", || t.sent_text().contains("\x1b]112\x07"));
    // vi command mode uses the prompt-command-* options
    ctx.ok(&["set", "-g", "status-keys", "vi"]);
    ctx.ok(&["set", "-g", "prompt-command-cursor-style", "blinking-underline"]);
    ctx.ok(&["set", "-g", "prompt-command-cursor-colour", "blue"]);
    t.prefix(b":");
    t.send(b"a\x1b");
    t.wait("command mode cursor", || t.sent_text().contains("\x1b[3 q") && t.sent_text().contains("\x1b]12;rgb:00/00/80\x07"));
    t.send(b"\x03");
}

/// A terminal client resizes once attached (client-resized with the same size), and
/// select-window updates focus before session-window-changed; only the windows told
/// about change their focus (a stale focused pane is not reported).
#[test]
fn attach_resize_and_focus_order() {
    let ctx = Ctx::new("attfocus");
    ctx.ok(&["new-session", "-d", "-s", "f", "-x", "70", "-y", "20"]);
    ctx.ok(&["split-window", "-d", "-t", "f:0"]);
    ctx.ok(&["new-window", "-d", "-t", "f:1"]);
    ctx.ok(&["set", "-g", "focus-events", "on"]);
    for h in ["client-resized", "pane-focus-in", "pane-focus-out", "session-window-changed", "window-pane-changed"] {
        ctx.ok(&["set-hook", "-g", h, &format!("set -gaF @log '{h} '")]);
    }
    let mut t = Term::attach(&ctx, &["attach", "-t", "f"], 70, 21);
    t.wait_screen("attached", |s| s.contains("[f]"));
    wait_for("resized", || ctx.cmd(&["show", "-gqv", "@log"]).1.contains("client-resized"));
    ctx.ok(&["set", "-g", "@log", ""]);
    ctx.ok(&["select-window", "-t", "f:1"]);
    assert_eq!(ctx.ok(&["show", "-gv", "@log"]).trim(), "pane-focus-out pane-focus-in session-window-changed");
    // focus-events off: selecting updates no focus; on again, only the two panes
    // select-pane changes are updated (f:0's pane keeps its stale focus)
    ctx.ok(&["set", "-g", "focus-events", "off"]);
    ctx.ok(&["select-window", "-t", "f:0"]);
    ctx.ok(&["set", "-g", "focus-events", "on"]);
    ctx.ok(&["set", "-g", "@log", ""]);
    ctx.ok(&["select-pane", "-t", "f:0.1"]);
    assert_eq!(ctx.ok(&["show", "-gv", "@log"]).trim(), "pane-focus-in window-pane-changed");
    drop(t.child.kill());
    t.wait_exit();
}

#[test]
fn floating_and_modal_panes_on_screen() {
    let ctx = Ctx::new("float-ui");
    let t = start(&ctx, "fu");
    ctx.ok(&["set", "-g", "pane-border-status", "top-floating"]);
    // ConPTY sets the console title (the shell's path) when the pane starts, replacing -T
    ctx.ok(&["set", "-g", "allow-set-title", "off"]);
    let f = ctx.ok(&["new-pane", "-P", "-F", "#{pane_id}", "-t", "fu", "-x", "30", "-y", "8", "-X", "10", "-Y", "5", "-T", "flt-title", "-B", "double", CAT]).trim().to_string();
    // the border is drawn around the content with the pane's lines and its title on top
    t.wait_screen("floating pane border", |s| s.contains("flt-title"));
    let top = t.row(5);
    assert!(top.contains('╔') && top.contains('╗') && top.contains("flt-title"), "{top:?}");
    assert!(t.row(12).contains('╚'), "{:?}", t.row(12));
    // typed text goes to the floating pane, which is active
    t.send(b"typed-into-float\r");
    wait_for("text in the floating pane", || ctx.capture(&f).contains("typed-into-float"));
    // a modal pane with -K gets the prefix key too; -D closes it with Escape
    let m = ctx.ok(&["new-pane", "-O", "-K", "-D", "-P", "-F", "#{pane_id}", "-t", "fu", CAT_V]).trim().to_string();
    wait_for("modal pane", || ctx.fmt("fu", "#{window_modal_pane}") == m);
    t.send(b"\x02x");
    wait_for("prefix sent to the modal pane", || ctx.capture(&m).contains("^Bx"));
    assert_eq!(ctx.fmt("fu", "#{window_panes}"), "3");
    t.send(b"\x1b");
    wait_for("modal pane closed", || ctx.fmt("fu", "#{window_modal_pane}").is_empty() && ctx.fmt("fu", "#{window_panes}") == "2");
    // the pane active before the modal one is active again
    assert_eq!(ctx.fmt("fu", "#{pane_id}"), f);
    // a click on the tiled pane makes it active; the floating pane is still drawn above it
    ctx.ok(&["set", "-g", "mouse", "on"]);
    t.mouse(0, 60, 20, false);
    t.mouse(0, 60, 20, true);
    wait_for("click selects the tiled pane", || ctx.fmt("fu", "#{pane_floating_flag}") == "0");
    t.mouse(0, 15, 8, false);
    t.mouse(0, 15, 8, true);
    wait_for("click selects the floating pane", || ctx.fmt("fu", "#{pane_id}") == f);
}

/// Checked against tmux 3.8 (server_client_handle_key0): a -K modal pane gets keys
/// before a pane prompt elsewhere in the window, and a prompt on a floating pane that
/// is not active gets keys like one on a tiled pane.
#[test]
fn pane_prompt_keys_after_capture_and_on_floating_panes() {
    let ctx = Ctx::new("float-prompt");
    let t = start(&ctx, "fp");
    let c = ctx.ok(&["list-clients", "-F", "#{client_name}"]).lines().next().unwrap().to_string();
    let tiled = ctx.fmt("fp", "#{pane_id}");
    ctx.ok(&["command-prompt", "-b", "-P", "-t", &c, "-p", "PP", "set -g @p '%%'"]);
    t.wait_screen("tiled prompt", |s| s.contains("PP"));
    let k = ctx.ok(&["new-pane", "-O", "-K", "-D", "-P", "-F", "#{pane_id}", "-t", "fp", CAT_V]).trim().to_string();
    wait_for("modal pane", || ctx.fmt("fp", "#{window_modal_pane}") == k);
    t.send(b"abc");
    wait_for("keys to the -K pane", || ctx.capture(&k).contains("abc"));
    ctx.ok(&["kill-pane", "-t", &k]);
    wait_for("tiled pane active", || ctx.fmt("fp", "#{pane_id}") == tiled);
    t.send(b"\x1b");
    t.wait_screen("tiled prompt closed", |s| !s.contains("PP"));
    assert!(!ctx.cmd(&["show", "-gv", "@p"]).0);
    let f = ctx.ok(&["new-pane", "-P", "-F", "#{pane_id}", "-t", "fp", "-x", "30", "-y", "8", "-X", "10", "-Y", "5", CAT]).trim().to_string();
    wait_for("floating pane active", || ctx.fmt("fp", "#{pane_id}") == f);
    ctx.ok(&["command-prompt", "-b", "-P", "-t", &c, "-p", "FP", "set -g @f '%%'"]);
    t.wait_screen("floating prompt", |s| s.contains("FP"));
    ctx.ok(&["select-pane", "-t", &tiled]);
    t.send(b"xyz\r");
    wait_for("floating prompt answered", || ctx.cmd(&["show", "-gv", "@f"]).1.trim() == "xyz");
}

#[test]
fn floating_panes_follow_mouse_drags() {
    let ctx = Ctx::new("float-drag");
    let t = start(&ctx, "fd");
    ctx.ok(&["set", "-g", "mouse", "on"]);
    ctx.ok(&["bind", "-n", "M-MouseDrag1Pane", "move-pane", "-M"]);
    let f = ctx.ok(&["new-pane", "-P", "-F", "#{pane_id}", "-t", "fd", "-x", "30", "-y", "8", "-X", "10", "-Y", "5", CAT]).trim().to_string();
    t.wait_screen("floating pane", |s| s.contains('┌'));
    // dragging the right border (column 39) resizes it (MouseDrag1Border runs resize-pane -M)
    t.mouse(0, 39, 8, false);
    t.mouse(32, 43, 8, false);
    t.mouse(0, 43, 8, true);
    wait_for("resized by the border", || ctx.fmt(&f, "#{pane_width}x#{pane_height} #{pane_x},#{pane_y}") == "32x6 11,6");
    // the top border moves it
    t.mouse(0, 20, 5, false);
    t.mouse(32, 22, 7, false);
    t.mouse(0, 22, 7, true);
    wait_for("moved by the top border", || ctx.fmt(&f, "#{pane_x},#{pane_y}") == "13,8");
    // M-drag inside moves it too (move-pane -M)
    t.mouse(8, 20, 12, false);
    t.mouse(40, 21, 11, false);
    t.mouse(8, 21, 11, true);
    wait_for("moved by move-pane -M", || ctx.fmt(&f, "#{pane_x},#{pane_y}") == "14,7");
}

#[test]
fn floating_pane_above_the_active_floating_pane_hides_its_cursor() {
    let ctx = Ctx::new("float-cursor");
    let t = start(&ctx, "fc");
    let hidden = || t.screen.lock().unwrap().screen().hide_cursor();
    let xy = if cfg!(windows) { format!("[Console]::Write('xy'); {CAT}") } else { "printf xy; exec cat".into() };
    ctx.ok(&["new-pane", "-t", "fc", "-x", "20", "-y", "5", "-X", "10", "-Y", "4", &xy]);
    t.wait_screen("active floating pane", |s| s.contains("xy"));
    wait_for("cursor shown", || !hidden() && t.screen.lock().unwrap().screen().cursor_position() == (5, 13));
    // a pane stacked above (new-pane -d) covers the cursor cell
    let d = ctx.ok(&["new-pane", "-d", "-P", "-F", "#{pane_id}", "-t", "fc", "-x", "20", "-y", "5", "-X", "8", "-Y", "3", CAT]).trim().to_string();
    assert_eq!(ctx.fmt(&d, "#{pane_z} #{pane_active}"), "0 0");
    wait_for("cursor hidden under the floating pane", hidden);
    ctx.ok(&["kill-pane", "-t", &d]);
    wait_for("cursor shown again", || !hidden());
}

#[test]
fn pane_status_lines_fit_what_floating_panes_leave_visible() {
    let ctx = Ctx::new("float-status-width");
    let t = start(&ctx, "sw");
    fix_title(&ctx, "sw");
    ctx.ok(&["set", "-g", "status", "off"]);
    ctx.ok(&["set", "-g", "pane-border-status", "top"]);
    ctx.ok(&["set", "-g", "pane-border-format", "#[align=left]L#{pane_index}#[align=right]R#{pane_index}"]);
    // clipped by the window edge: formatted to the last column but one (its border)
    ctx.ok(&["new-pane", "-t", "sw", "-x", "16", "-y", "4", "-X", "90", "-Y", "4", CAT]);
    t.wait_screen("clipped floating status", |_| t.row(4).ends_with("┌──L1──R1─"));
    // covering the right end of the tiled status line: R0 moves left of it
    ctx.ok(&["move-pane", "-t", "sw", "-X", "90", "-Y", "0"]);
    t.wait_screen("covered tiled status", |_| t.row(0).ends_with("──R0┌──L1──R1─"));
    assert!(t.row(0).starts_with("──L0──"), "{:?}", t.row(0));
    // the default format's controls are clicked where they are drawn
    ctx.ok(&["set", "-gu", "pane-border-format"]);
    ctx.ok(&["set", "-g", "mouse", "on"]);
    ctx.ok(&["bind", "-n", "MouseDown1Control8", "set -gF @hit '8 #{pane_index}'"]);
    t.wait_screen("controls left of the floating pane", |_| t.row(0).contains("[f][z][x]┌"));
    t.wait_screen("mouse mode on", |_| t.raw_text().contains("\x1b[?1006h"));
    let row = t.row(0);
    let col = row[..row.find("[z]").unwrap()].chars().count() as u16;
    t.mouse(0, col + 1, 0, false);
    t.mouse(0, col + 1, 0, true);
    wait_for("[z] hit", || ctx.ok(&["show", "-gqv", "@hit"]).trim() == "8 0");
}

#[test]
fn modal_panes_keep_their_drags_and_status_clicks() {
    let ctx = Ctx::new("float-modal-mouse");
    let t = start(&ctx, "mm");
    ctx.ok(&["set", "-g", "mouse", "on"]);
    t.wait_screen("mouse mode on", |_| t.raw_text().contains("\x1b[?1006h"));
    ctx.ok(&["new-window", "-d", "-t", "mm:1", "-n", "other", CAT]);
    let m = ctx.ok(&["new-pane", "-O", "-C", "-P", "-F", "#{pane_id}", "-t", "mm:0", "-x", "30", "-y", "8", "-X", "20", "-Y", "6", CAT]).trim().to_string();
    t.wait_screen("modal pane", |s| s.contains('┌'));
    // a fast drag of the top border leaves the modal pane but still moves it (modal_drag)
    t.mouse(0, 29, 6, false);
    t.mouse(32, 30, 6, false);
    t.mouse(32, 59, 17, false);
    t.mouse(0, 59, 17, true);
    wait_for("modal pane dragged", || ctx.fmt(&m, "#{pane_width}x#{pane_height} #{pane_x},#{pane_y}") == "28x6 51,18");
    // a status line click is no click outside the modal pane: it selects the window
    std::thread::sleep(Duration::from_millis(400));
    let status = t.row(29);
    let col = status.find("1:other").unwrap_or_else(|| panic!("{status:?}")) as u16;
    t.mouse(0, col, 29, false);
    t.mouse(0, col, 29, true);
    wait_for("window selected from the status line", || ctx.fmt("mm", "#{window_index}") == "1");
    assert_eq!(ctx.fmt("mm:0", "#{window_modal_pane}"), m);
    // a press in the window outside closes the -C pane
    ctx.ok(&["select-window", "-t", "mm:0"]);
    std::thread::sleep(Duration::from_millis(400));
    t.mouse(0, 5, 5, false);
    t.mouse(0, 5, 5, true);
    wait_for("modal pane closed by the click", || ctx.fmt("mm:0", "#{window_modal_pane}").is_empty());
}

#[test]
fn floating_pane_default_mouse_bindings_and_pane_list() {
    let ctx = Ctx::new("float-bind");
    let t = start(&ctx, "fb");
    ctx.ok(&["set", "-g", "allow-set-title", "off"]); // (the titles are set below)
    ctx.ok(&["set", "-g", "mouse", "on"]);
    t.wait_screen("mouse mode on", |_| t.raw_text().contains("\x1b[?1006h"));
    ctx.ok(&["select-pane", "-T", "t0"]);
    ctx.ok(&["split-window", "-h", "-t", "fb", CAT]);
    ctx.ok(&["select-pane", "-T", "t1"]);
    assert_eq!(ctx.fmt("fb", "#{pane_width} #{pane_x}"), "49 51");
    // C-drag (C-MouseDrag1Pane: new-pane -M) makes a floating pane between the two corners
    t.mouse(16, 4, 2, false);
    t.mouse(48, 5, 3, false);
    t.mouse(48, 19, 8, false);
    t.mouse(16, 19, 8, true);
    wait_for("dragged floating pane", || ctx.fmt("fb", "#{pane_floating_flag} #{pane_width}x#{pane_height} #{pane_x},#{pane_y}") == "1 14x5 5,3");
    let f = ctx.fmt("fb", "#{pane_id}");
    ctx.ok(&["kill-pane", "-t", &f]);
    // the [f][z][x] controls of the default pane-border-format: [z] of pane 1 zooms it
    ctx.ok(&["set", "-g", "pane-border-status", "top"]);
    t.wait_screen("pane status lines", |s| s.lines().next().is_some_and(|l| l.contains("[f][z][x]┬")));
    let top = t.row(0);
    assert!(top.contains("──1 \"t1\"──") && top.ends_with("─[f][z][x]"), "{top:?}");
    t.mouse(0, 95, 0, false);
    t.mouse(0, 95, 0, true);
    wait_for("zoomed by [z]", || ctx.fmt("fb", "#{window_zoomed_flag} #P") == "1 1");
    // (after the double click time, or this is SecondClick1Control8)
    std::thread::sleep(Duration::from_millis(400));
    t.mouse(0, 95, 0, false);
    t.mouse(0, 95, 0, true);
    wait_for("unzoomed by [u]", || ctx.fmt("fb", "#{window_zoomed_flag}") == "0");
    // [f] of pane 0 floats it
    std::thread::sleep(Duration::from_millis(400));
    t.mouse(0, 42, 0, false);
    t.mouse(0, 42, 0, true);
    wait_for("floated by [f]", || ctx.fmt("fb.0", "#{pane_floating_flag}") == "1");
    ctx.ok(&["join-pane", "-s", "fb.0"]);
    // status 2 shows the panes; a click on one selects it
    ctx.ok(&["set", "-g", "status", "2"]);
    t.wait_screen("pane list", |s| s.contains("P: "));
    let list = t.row(29);
    let other = if ctx.fmt("fb", "#P") == "0" { "1" } else { "0" };
    let col = list.find(&format!("{other}:[t{other}]")).unwrap_or_else(|| panic!("{list:?}")) as u16;
    std::thread::sleep(Duration::from_millis(400));
    t.mouse(0, col + 1, 29, false);
    t.mouse(0, col + 1, 29, true);
    wait_for("pane selected from the status line", || ctx.fmt("fb", "#P") == other);
}

#[test]
fn kept_dead_panes_close_on_a_key() {
    let ctx = Ctx::new("float-dead-key");
    let t = start(&ctx, "dk");
    // new-pane -k keeps the pane once its command exits, until a key is pressed (tmux
    // remain-on-exit key and server_client_handle_dead_key); the key goes nowhere else
    let f = ctx.ok(&["new-pane", "-k", "-P", "-F", "#{pane_id}", "-t", "dk", "-x", "40", "-y", "8", sh("true", "exit 0")]).trim().to_string();
    wait_for("dead floating pane", || ctx.fmt(&f, "#{pane_dead}") == "1");
    assert_eq!(ctx.fmt(&f, "#{remain-on-exit} #{pane_floating_flag}"), "key 1");
    t.send(b"x");
    wait_for("closed by a key", || ctx.fmt("dk", "#{window_panes}") == "1");
    // -m sets the message, drawn on the last line of the pane like server_destroy_pane
    let f = ctx.ok(&["new-pane", "-m", "bye #{pane_dead_status}", "-P", "-F", "#{pane_id}", "-t", "dk", "-x", "40", "-y", "8", "-X", "2", "-Y", "2", "exit 3"]).trim().to_string();
    wait_for("dead pane with a message", || ctx.fmt(&f, "#{pane_dead}") == "1");
    t.wait_screen("message on the last line", |_| t.row(8).contains("│bye 3"));
    // the prefix key closes it too, without starting the prefix table
    t.send(b"\x02");
    wait_for("closed by the prefix", || ctx.fmt("dk", "#{window_panes}") == "1");
    t.send(b"c");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(ctx.fmt("dk", "#{session_windows}"), "1");
}

/// tmux 3.8's clean_name escapes a backslash in a title set by the pane (vis(3) -c, so
/// C:\a shows as C:\\a); on Windows, where every console title is a path, it is kept.
#[test]
fn pane_titles_from_osc_0_and_2_keep_windows_backslashes() {
    let ctx = Ctx::new("title-bs");
    let t = start(&ctx, "tb");
    ctx.ok(&["set", "-g", "pane-border-status", "top"]);
    let set_title = |osc: u8| {
        if cfg!(windows) {
            format!("$e = [string][char]27; [Console]::Write($e + ']{osc};C:\\a\\b' + $e + '\\'); Start-Sleep 100")
        } else {
            format!("printf '\\033]{osc};C:\\\\a\\\\b\\033\\\\'; sleep 100")
        }
    };
    let want = if cfg!(windows) { r#""C:\a\b""# } else { r#""C:\\a\\b""# };
    ctx.ok(&["split-window", "-t", "tb", &set_title(2)]);
    // #{pane_title}, the status line (status-right) and the pane's border (pane-border-format)
    t.wait_screen("title on the status line and the border", |s| s.matches(want).count() == 2);
    assert_eq!(format!("\"{}\"", ctx.fmt("tb", "#{pane_title}")), want);
    assert!(t.row(29).contains(want), "{}", t.row(29));
    ctx.ok(&["select-pane", "-t", "tb.1", "-T", "other"]);
    t.wait_screen("other title", |s| !s.contains(want));
    ctx.ok(&["respawn-pane", "-k", "-t", "tb.1", &set_title(0)]);
    t.wait_screen("title set again by OSC 0", |s| s.matches(want).count() == 2);
    assert_eq!(format!("\"{}\"", ctx.fmt("tb", "#{pane_title}")), want);
}

#[test]
fn display_popup_modifies_an_open_popup() {
    // popup_modify: the title (cleared without -T), border lines and flags change in place
    let ctx = Ctx::new("popupmod");
    let t = start(&ctx, "pm");
    let client = ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string();
    let mut popup = ctx.command().args(["display-popup", "-c", &client, "-T", "first", "-w", "30", "-h", "6", "echo inside; sleep 30"]).spawn().unwrap();
    t.wait_screen("popup", |s| s.contains("first") && s.contains("inside"));
    ctx.ok(&["display-popup", "-c", &client, "-T", "second"]);
    t.wait_screen("retitled", |s| s.contains("─second─") && !s.contains("first"));
    ctx.ok(&["display-popup", "-c", &client, "-b", "double"]);
    t.wait_screen("double lines, no title", |s| s.contains("╔════") && !s.contains("second"));
    ctx.ok(&["display-popup", "-c", &client, "-B", "-T", "x"]);
    t.wait_screen("no border", |s| !s.contains("╔") && !s.contains("║inside"));
    ctx.ok(&["display-popup", "-c", &client, "-C"]);
    t.wait_screen("closed", |s| !s.contains("inside"));
    let _ = popup.wait();
    // -EE (POPUP_CLOSEEXITZERO) replaces -E: a failing command leaves the popup open,
    // and a new -EE popup closes when its command succeeds
    let mut popup = ctx.command().args(["display-popup", "-c", &client, "-E", "-w", "30", "-h", "6", sh("echo failing; read x; exit 3", "echo failing; $x = [Console]::ReadLine(); exit 3")]).spawn().unwrap();
    t.wait_screen("-E popup", |s| s.contains("failing"));
    ctx.ok(&["display-popup", "-c", &client, "-EE"]);
    t.send(b"\r");
    std::thread::sleep(Duration::from_millis(500));
    assert!(t.contents().contains("failing"), "{}", t.contents());
    t.send(b"\x1b");
    t.wait_screen("closed by Escape", |s| !s.contains("failing"));
    let _ = popup.wait();
    let mut popup = ctx.command().args(["display-popup", "-c", &client, "-EE", "-w", "30", "-h", "6", sh("echo zero; read x", "echo zero; $x = [Console]::ReadLine()")]).spawn().unwrap();
    t.wait_screen("-EE popup", |s| s.contains("zero"));
    t.send(b"\r");
    t.wait_screen("closed on status 0", |s| !s.contains("zero"));
    let _ = popup.wait();
}

// Unix only: ConPTY encodes cursor keys for the pane itself (DECCKM), so the encoding
// pwsh-tmux picks for each pane cannot be seen on Windows
#[cfg(unix)]
#[test]
fn synchronize_panes_encodes_the_key_for_each_pane() {
    // window_pane_copy_key: input_key_pane for each pane, with its own cursor key mode
    let ctx = Ctx::new("syncenc");
    let t = start(&ctx, "y");
    ctx.ok(&["respawn-pane", "-k", "-t", "y", "printf 'ready\\n'; exec cat -v"]);
    ctx.ok(&["split-window", "-d", "-t", "y", "printf '\\033[?1hready\\n'; exec cat -v"]);
    wait_for("panes ready", || ctx.capture("y.0").contains("ready") && ctx.capture("y.1").contains("ready"));
    ctx.ok(&["set", "-w", "-t", "y", "synchronize-panes", "on"]);
    t.send(b"\x1b[A\r");
    wait_for("normal cursor keys", || ctx.capture("y.0").contains("^[[A"));
    wait_for("application cursor keys", || ctx.capture("y.1").contains("^[OA"));
    assert!(!ctx.capture("y.1").contains("^[[A"));
}

/// The name of the only attached client.
fn only_client(ctx: &Ctx) -> String {
    ctx.ok(&["list-clients", "-F", "#{client_name}"]).trim().to_string()
}

#[test]
fn send_keys_k_escape_reaches_a_popup_or_modal_pane_program() {
    // tmux 3.8: send-keys -K keys carry KEYC_SENT, so popup_key_cb's and the modal
    // pane's Escape and C-c checks (which compare the whole key) do not match: the keys
    // go to the program. A popup closed by display-popup -C before its command exits
    // gives the waiting command-line client the status 129 (128 + SIGHUP).
    let ctx = Ctx::new("sendk-sent");
    let t = start(&ctx, "w");
    let client = only_client(&ctx);
    ctx.ok(&["set-option", "-s", "escape-time", "0"]);
    ctx.ok(&["bind-key", "-n", "F5", "display-popup", "-w", "40", "-h", "8", CAT_V]);
    ctx.ok(&["bind-key", "-n", "F7", "set", "-g", "@f7", "ran"]);
    let mut waiting = ctx.command().args(["send-keys", "-K", "-c", &client, "F5", "F7"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
    t.wait_screen("popup open", |s| s.contains('┌'));
    // (Escape goes last: ConPTY reads an Escape followed by a character as Alt and that
    // character, so on Windows the program may see "qw")
    ctx.ok(&["send-keys", "-K", "-c", &client, "q", "Escape"]);
    t.wait_screen("keys reach the popup program", |s| s.contains(if cfg!(windows) { "q" } else { "q^[" }));
    ctx.ok(&["send-keys", "-K", "-c", &client, "w"]);
    t.wait_screen("the popup is still open after Escape", |s| s.contains("q^[w") || (cfg!(windows) && s.contains("qw")));
    assert!(waiting.try_wait().unwrap().is_none(), "the popup closed");
    assert_eq!(ctx.fmt("w", "[#{@f7}]"), "[]", "the key after the popup ran while it was open");
    ctx.ok(&["display-popup", "-C", "-c", &client]);
    wait_for("send-keys -K returns", || waiting.try_wait().unwrap().is_some());
    assert_eq!(waiting.wait().unwrap().code(), Some(129));
    wait_for("the key after the popup runs", || ctx.fmt("w", "#{@f7}") == "ran");
    // a modal pane closing on Escape (-D) keeps a sent Escape; a typed one closes it
    ctx.ok(&["bind-key", "-n", "F11", "new-pane", "-O", "-D", "-x", "30", "-y", "8", CAT_V]);
    ctx.ok(&["send-keys", "-K", "-c", &client, "F11"]);
    wait_for("modal pane", || ctx.ok(&["list-panes", "-t", "w"]).lines().count() == 2);
    let modal = ctx.ok(&["display-message", "-p", "-t", "w", "#{pane_id}"]).trim().to_string();
    ctx.ok(&["send-keys", "-K", "-c", &client, "x", "Escape"]);
    wait_for("Escape reaches the modal pane", || ctx.capture(&modal).contains(if cfg!(windows) { "x" } else { "x^[" }));
    ctx.ok(&["send-keys", "-K", "-c", &client, "y"]);
    wait_for("the modal pane is still open after Escape", || ctx.capture(&modal).contains("x^[y") || (cfg!(windows) && ctx.capture(&modal).contains("xy")));
    assert_eq!(ctx.ok(&["list-panes", "-t", "w"]).lines().count(), 2);
    t.send(b"\x1b");
    wait_for("typed Escape closes the modal pane", || ctx.ok(&["list-panes", "-t", "w"]).lines().count() == 1);
}

#[test]
fn send_keys_k_keys_after_a_capturing_modal_pane_go_to_it() {
    // server_client_key_callback: a pane capturing all keys (new-pane -K) that became
    // active while the keys waited in the queue gets them, the prefix included
    let ctx = Ctx::new("sendk-capture");
    let _t = start(&ctx, "w");
    let client = only_client(&ctx);
    ctx.ok(&["bind-key", "-n", "F7", "set", "-g", "@f7", "ran"]);
    ctx.ok(&["bind-key", "-n", "F11", "new-pane", "-O", "-D", "-K", "-x", "30", "-y", "8", CAT_V]);
    ctx.ok(&["send-keys", "-K", "-c", &client, "F11", "a", "C-b", "c", "F7", "Enter"]);
    wait_for("modal pane", || ctx.ok(&["list-panes", "-t", "w"]).lines().count() == 2);
    let modal = ctx.ok(&["display-message", "-p", "-t", "w", "#{pane_id}"]).trim().to_string();
    wait_for("keys reach the modal pane", || ctx.capture(&modal).contains("a^Bc"));
    assert_eq!(ctx.ok(&["list-windows", "-t", "w"]).lines().count(), 1, "C-b c made a window");
    assert_eq!(ctx.fmt("w", "[#{@f7}]"), "[]");
}

#[test]
fn send_keys_k_copy_mode_prompts_wait_in_the_queue() {
    // copy mode's f (jump forward) is command-prompt -1 without -b: it waits, and is
    // offered the keys sent after it (tmux 3.8a), so the next is the character to jump to
    let ctx = Ctx::new("sendk-copyprompt");
    let t = start(&ctx, "w");
    let client = only_client(&ctx);
    ctx.ok(&["set-option", "-g", "mode-keys", "vi"]);
    ctx.ok(&["send-keys", "-K", "-c", &client, "C-b", "[", "0"]);
    wait_for("copy mode", || ctx.fmt("w", "#{pane_in_mode}") == "1");
    let y = ctx.fmt("w", "#{copy_cursor_y}");
    ctx.ok(&["send-keys", "-K", "-c", &client, "f", "a", "j"]);
    assert_ne!(ctx.fmt("w", "#{copy_cursor_y}"), y, "j after the jump did not move");
    assert!(!t.contents().contains("(jump forward)"));
    // with nothing after it, send-keys waits for the character, typed by another
    let mut waiting = ctx.command().args(["send-keys", "-K", "-c", &client, "f"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
    t.wait_screen("jump prompt", |s| s.contains("(jump forward)"));
    std::thread::sleep(Duration::from_millis(300));
    assert!(waiting.try_wait().unwrap().is_none(), "send-keys -K returned while the jump prompt was open");
    ctx.ok(&["send-keys", "-K", "-c", &client, "Escape"]);
    wait_for("send-keys -K returns", || waiting.try_wait().unwrap().is_some());
    assert_eq!(ctx.fmt("w", "#{pane_in_mode}"), "1");
}

#[test]
fn send_keys_k_menu_and_prompt_commands_run_after_the_queue() {
    // a menu item or a prompt chosen by a key send-keys -K hands over at once is
    // cmdq_append'ed to the attached client's queue: it runs after send-keys' own queue
    // (the keys behind it and the after-send-keys hook)
    let ctx = Ctx::new("sendk-menuq");
    let t = start(&ctx, "w");
    ctx.short_prompt("w");
    let client = only_client(&ctx);
    ctx.ok(&["bind-key", "-n", "F7", "set", "-ga", "@h", "7"]);
    ctx.ok(&["bind-key", "-n", "F6", "set", "-ga", "@h", "6"]);
    ctx.ok(&["bind-key", "-n", "F8", "display-menu", "-T", "M", "-x", "0", "-y", "0", "One", "1", "set -ga @h 1", "Two", "2", "set -ga @h 2", "Win", "w", "new-window"]);
    ctx.ok(&["set-hook", "-g", "after-send-keys", "set -ga @h H"]);
    ctx.ok(&["send-keys", "-K", "-c", &client, "F8"]);
    t.wait_screen("menu", |s| s.contains("Two"));
    ctx.ok(&["set", "-g", "@h", ""]);
    ctx.ok(&["send-keys", "-K", "-c", &client, "F7", "2", "F6"]);
    wait_for("menu command", || ctx.fmt("w", "#{@h}").len() == 3);
    assert_eq!(ctx.fmt("w", "#{@h}"), "H62");
    ctx.ok(&["set-hook", "-gu", "after-send-keys"]);
    // the new window comes after the keys behind the menu, which go to the old one
    ctx.ok(&["send-keys", "-K", "-c", &client, "F8"]);
    t.wait_screen("menu", |s| s.contains("Win"));
    ctx.ok(&["send-keys", "-K", "-c", &client, "w", "Q", "Z"]);
    wait_for("new window", || ctx.ok(&["list-windows", "-t", "w"]).lines().count() == 2);
    wait_for("keys in the old window", || ctx.capture("w:0").contains("QZ"));
    assert!(!ctx.capture("w:1").contains("QZ"));
}

#[test]
fn send_keys_k_bindings_run_for_the_target_client() {
    // key_bindings_dispatch: a sent key's binding runs with the state of the key, the
    // -c client's pane, so formats and commands see that client and its session, while
    // the output still goes to the command-line client
    let ctx = Ctx::new("sendk-client");
    let _t1 = start(&ctx, "w");
    let c1 = only_client(&ctx);
    ctx.ok(&["new-session", "-d", "-s", "s2"]);
    let t2 = Term::attach(&ctx, &["attach-session", "-t", "s2"], 100, 30);
    t2.wait_screen("second client", |s| s.contains("[s2]"));
    let c2 = ctx.ok(&["list-clients", "-F", "#{client_name} #{session_name}"]).lines().find(|l| l.ends_with(" s2")).unwrap().split(' ').next().unwrap().to_string();
    ctx.ok(&["bind-key", "-n", "F7", "set -gF @cn '#{client_name}' ; set -gF @sn '#{session_name}'"]);
    ctx.ok(&["bind-key", "-n", "F6", "display-message", "-p", "#{client_name}"]);
    ctx.ok(&["bind-key", "-n", "F5", "switch-client", "-t", "s2"]);
    ctx.ok(&["send-keys", "-K", "-c", &c2, "F7"]);
    assert_eq!(ctx.fmt("w", "#{@cn} #{@sn}"), format!("{c2} s2"));
    ctx.ok(&["send-keys", "-K", "-c", &c1, "F7"]);
    assert_eq!(ctx.fmt("w", "#{@cn} #{@sn}"), format!("{c1} w"));
    assert_eq!(ctx.ok(&["send-keys", "-K", "-c", &c2, "F6"]).trim(), c2);
    ctx.ok(&["send-keys", "-K", "-c", &c1, "F5"]);
    wait_for("switch-client moves the -c client", || ctx.ok(&["display-message", "-p", "-c", &c1, "#{client_session}"]).trim() == "s2");
}

#[test]
fn send_keys_k_binding_errors_show_at_once_and_log_their_key() {
    // cmdq_error for an attached client's queue sets its status line straight away (a
    // later message replaces it), and the message log names the key whose binding ran
    let ctx = Ctx::new("sendk-errlog");
    let t = start(&ctx, "w");
    ctx.ok(&["bind-key", "-n", "F6", "select-pane -t nosuch ; set -g @never 1"]);
    ctx.ok(&["bind-key", "-n", "F7", "display-message", "hello"]);
    ctx.ok(&["bind-key", "-n", "F5", "send-keys", "-K", "F6", "F7"]);
    t.send(b"\x1b[15~");
    t.wait_screen("message", |s| s.lines().nth(29).is_some_and(|l| l.starts_with("hello")));
    let log = ctx.ok(&["show-messages"]);
    let lines: Vec<&str> = log.lines().collect();
    let pos = |s: &str| lines.iter().position(|l| l.contains(s)).unwrap_or_else(|| panic!("{s} not in {log}"));
    // (newest first)
    assert!(pos("key F7: display-message hello") < pos("message: Can't find pane: nosuch"), "{log}");
    assert!(pos("key F6: select-pane -t nosuch") > pos("message: Can't find pane: nosuch"), "{log}");
    assert_eq!(ctx.fmt("w", "[#{@never}]"), "[]");
    // a source-file error from a pressed binding goes to the status line too
    let dir = ctx.temp("-src");
    std::fs::create_dir_all(&dir).unwrap();
    let conf = dir.join("bad.conf");
    std::fs::write(&conf, "set -g @a A ; select-pane -t nosuch ; set -g @a never\nset -g @b B\n").unwrap();
    ctx.ok(&["bind-key", "-n", "F8", "source-file", &conf.to_string_lossy().replace('\\', "/")]);
    t.send(b"\x1b[19~");
    t.wait_screen("source-file error", |s| s.lines().nth(29).is_some_and(|l| l.starts_with("Can't find pane: nosuch")));
    assert_eq!(ctx.fmt("w", "#{@a} #{@b}"), "A B");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn prefix_wins_over_other_tables_and_copy_mode_table_over_root() {
    // server_client_key_callback: the prefix always switches to the prefix table (from a
    // switch-client -T table, and over a root binding of the prefix key), and a pane in
    // copy mode looks keys up in the mode's table before the root table
    let ctx = Ctx::new("keytables");
    let t = start(&ctx, "w");
    let client = only_client(&ctx);
    ctx.ok(&["bind-key", "-n", "F6", "switch-client", "-T", "foo"]);
    ctx.ok(&["bind-key", "-T", "foo", "a", "set", "-g", "@t", "a"]);
    ctx.ok(&["bind-key", "y", "set", "-ga", "@h", "y"]);
    ctx.ok(&["send-keys", "-K", "-c", &client, "F6", "C-b", "y"]);
    assert_eq!(ctx.fmt("w", "#{@h}"), "y");
    t.send(b"\x1b[17~");
    wait_for("table foo", || ctx.ok(&["display-message", "-p", "-c", &client, "#{client_key_table}"]).trim() == "foo");
    t.send(b"\x02");
    wait_for("prefix table", || ctx.ok(&["display-message", "-p", "-c", &client, "#{client_key_table}"]).trim() == "prefix");
    t.send(b"y");
    wait_for("typed C-b y after a table switch", || ctx.fmt("w", "#{@h}") == "yy");
    ctx.ok(&["bind-key", "-n", "C-b", "set", "-ga", "@h", "R"]);
    ctx.ok(&["send-keys", "-K", "-c", &client, "C-b", "y"]);
    assert_eq!(ctx.fmt("w", "#{@h}"), "yyy");
    ctx.ok(&["unbind-key", "-n", "C-b"]);
    // copy mode's k comes before a root binding of k (and is in the message log)
    ctx.ok(&["set-option", "-g", "mode-keys", "vi"]);
    ctx.ok(&["bind-key", "-n", "k", "set", "-g", "@rk", "1"]);
    ctx.ok(&["copy-mode", "-t", "w"]);
    for _ in 0..3 {
        ctx.ok(&["send-keys", "-t", "w", "-X", "cursor-down"]);
    }
    let y = ctx.fmt("w", "#{copy_cursor_y}");
    t.send(b"k");
    wait_for("copy mode's k", || ctx.fmt("w", "#{copy_cursor_y}") != y);
    assert_eq!(ctx.fmt("w", "[#{@rk}]"), "[]");
    ctx.ok(&["send-keys", "-K", "-c", &client, "k"]);
    assert_eq!(ctx.fmt("w", "[#{@rk}]"), "[]");
    let log = ctx.ok(&["show-messages"]);
    assert!(log.contains("key k: send-keys -X cursor-up"), "{log}");
    assert!(log.contains("command: send-keys -X cursor-up"), "{log}");
}

#[test]
fn send_keys_k_mouse_key_names() {
    // key_string_lookup_string knows the mouse keys: send-keys -K handles them as keys
    // (their event has no position), and bind, unbind and list-keys take them
    let ctx = Ctx::new("sendk-mouse");
    let _t = start(&ctx, "w");
    let client = only_client(&ctx);
    ctx.ok(&["bind-key", "-n", "MouseUp1Pane", "set", "-ga", "@m", "u"]);
    ctx.ok(&["send-keys", "-K", "-c", &client, "MouseUp1Pane", "mouseup1pane"]);
    assert_eq!(ctx.fmt("w", "#{@m}"), "uu");
    assert!(!ctx.capture("w").contains("MouseUp1Pane"), "the name was typed");
    assert!(ctx.ok(&["list-keys", "-T", "root", "MouseDown1Pane"]).contains("select-pane -t ="));
    ctx.ok(&["unbind-key", "-n", "MouseDown1Pane"]);
    ctx.ok(&["unbind-key", "-n", "m-mousedown3pane"]);
    assert!(ctx.cmd(&["list-keys", "-T", "root", "MouseDown1Pane"]).1.contains("unknown key"));
    // WheelUpPane's default binding enters copy mode
    ctx.ok(&["send-keys", "-K", "-c", &client, "WheelUpPane"]);
    assert_eq!(ctx.fmt("w", "#{pane_in_mode}"), "1");
    // with the mouse off the key goes to the pane, which takes no mouse key without a
    // position
    ctx.ok(&["send-keys", "-X", "-t", "w", "cancel"]);
    ctx.ok(&["set-option", "-g", "mouse", "off"]);
    ctx.ok(&["send-keys", "-K", "-c", &client, "WheelUpPane", "MouseUp1Pane"]);
    assert_eq!(ctx.fmt("w", "#{pane_in_mode} #{@m}"), "0 uu");
}

#[test]
fn commands_after_errors_that_do_not_fail_the_command() {
    // run-shell -C reports a parse error (cmdq_error) without failing, so the commands
    // after it run; every failing hook prints its error; a command-line client that
    // waited for a prompt and went away runs nothing when the prompt is answered
    let ctx = Ctx::new("softerr");
    let t = start(&ctx, "w");
    let client = only_client(&ctx);
    let out = ctx.command().args(["run-shell", "-C", "nosuchcmd", ";", "set", "-g", "@h", "N"]).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown command: nosuchcmd"));
    assert_eq!(ctx.fmt("w", "#{@h}"), "N");
    ctx.ok(&["set-hook", "-g", "after-set-option", "select-pane -t nosuch"]);
    let out = ctx.command().args(["set", "-g", "@a", "a", ";", "set", "-g", "@b", "b"]).output().unwrap();
    ctx.ok(&["set-hook", "-gu", "after-set-option"]);
    assert!(!out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stderr).matches("can't find pane: nosuch").count(), 2, "{}", String::from_utf8_lossy(&out.stderr));
    ctx.ok(&["bind-key", "-n", "F4", "command-prompt", "-p", "x", "set -g @p '%%'"]);
    let mut waiting = ctx.command().args(["send-keys", "-K", "-c", &client, "F4"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
    wait_for("prompt", || t.row(29).starts_with('x'));
    waiting.kill().unwrap();
    waiting.wait().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    ctx.ok(&["send-keys", "-K", "-c", &client, "q", "Enter"]);
    wait_for("prompt closed", || !t.row(29).starts_with('x'));
    assert_eq!(ctx.fmt("w", "[#{@p}]"), "[]");
}

#[test]
fn copy_mode_keys_drop_after_a_repeat_and_send_keys_queues_their_bindings() {
    // window-copy.c has no key callback: a key that ends a repeat (or comes after
    // prefix-timeout) without a binding of its own is dropped, not run by copy mode
    let ctx = Ctx::new("copy-queue");
    let t = start(&ctx, "w");
    let client = only_client(&ctx);
    ctx.ok(&["set-option", "-g", "mode-keys", "vi"]);
    ctx.ok(&["set-option", "-g", "repeat-time", "2000"]);
    ctx.ok(&["bind-key", "-r", "F9", "set", "-ga", "@h", "r"]);
    ctx.ok(&["send-keys", "-t", "w", &typed_lines(60)]);
    wait_for("history", || ctx.fmt("w", "#{history_size}").parse::<u32>().unwrap_or(0) > 20);
    ctx.ok(&["copy-mode", "-t", "w"]);
    ctx.ok(&["send-keys", "-t", "w", "-X", "-N", "3", "cursor-up"]);
    let y = ctx.fmt("w", "#{copy_cursor_y}");
    ctx.ok(&["send-keys", "-K", "-c", &client, "C-b", "F9", "F9", "k"]);
    assert_eq!(ctx.fmt("w", "#{@h} #{copy_cursor_y}"), format!("rr {y}"));
    // send-keys without -K: copy mode's bindings go in the queue after it, logged as the
    // command-line client's commands, so the jump prompt f opens waits there
    ctx.ok(&["set", "-s", "message-limit", "100"]);
    let mut waiting = ctx.command().args(["send-keys", "-t", "w", "k", "f", "c"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
    wait_for("cursor-up ran", || ctx.fmt("w", "#{copy_cursor_y}") != y);
    std::thread::sleep(Duration::from_millis(300));
    assert!(waiting.try_wait().unwrap().is_none(), "send-keys returned while the jump prompt waited");
    ctx.ok(&["send-keys", "-K", "-c", &client, "Escape"]);
    wait_for("send-keys returns", || waiting.try_wait().unwrap().is_some());
    let log = ctx.ok(&["show-messages"]);
    assert!(log.lines().any(|l| l.ends_with(" command: send-keys -X cursor-up")), "{log}");
    assert!(!log.contains("key k:"), "{log}");
    // the default mouse bindings run their commands for a mouse key sent by name
    ctx.ok(&["send-keys", "-t", "w", "-X", "cancel"]);
    ctx.ok(&["set-option", "-g", "mouse", "on"]);
    ctx.ok(&["copy-mode", "-t", "w"]);
    ctx.ok(&["send-keys", "-K", "-c", &client, "WheelUpPane"]);
    assert_eq!(ctx.fmt("w", "#{scroll_position}"), "5");
    ctx.ok(&["send-keys", "-t", "w", "WheelUpPane"]);
    assert_eq!(ctx.fmt("w", "#{scroll_position}"), "10");
    drop(t);
}

#[test]
fn key_names_and_tables_as_key_string_lookup_string() {
    // mouse key names are case-insensitive with modifiers for bind, list-keys and unbind
    // alike; names that are not in tmux's table fail everywhere
    let ctx = Ctx::new("mouse-names");
    let _t = start(&ctx, "w");
    let client = only_client(&ctx);
    ctx.ok(&["bind-key", "-n", "s-c-m-wheeldownstatus", "set", "-g", "@m", "1"]);
    assert!(ctx.ok(&["list-keys", "-T", "root", "C-M-S-WheelDownStatus"]).contains("C-M-S-WheelDownStatus"));
    ctx.ok(&["unbind-key", "-n", "s-c-m-wheeldownstatus"]);
    for bad in ["MouseMovePane", "MouseDown4Pane", "WheelUp1Pane"] {
        assert!(ctx.fails(&["bind-key", "-n", bad, "set", "-g", "@m", "1"]).contains("unknown key"), "{bad}");
        assert!(ctx.fails(&["list-keys", "-T", "root", bad]).contains("invalid key"), "{bad}");
    }
    // switch-client -T needs a table that exists
    assert!(ctx.fails(&["switch-client", "-c", &client, "-T", "nosuch"]).contains("table nosuch doesn't exist"));
    // the session's key-table is a new client's table, and the one a repeat goes back to
    ctx.ok(&["set-option", "-g", "key-table", "foo"]);
    ctx.ok(&["bind-key", "-T", "foo", "F7", "set", "-g", "@t", "foo"]);
    ctx.ok(&["bind-key", "-r", "F8", "set", "-ga", "@r", "r"]);
    ctx.ok(&["set-option", "-g", "repeat-time", "300"]);
    let t2 = Term::attach(&ctx, &["attach-session", "-t", "w"], 100, 30);
    t2.wait_screen("second client", |s| s.contains("[w]"));
    let tables = ctx.ok(&["list-clients", "-F", "#{client_key_table}"]);
    assert!(tables.lines().any(|l| l == "foo"), "{tables}");
    ctx.ok(&["switch-client", "-c", &client, "-T", "root"]);
    ctx.ok(&["send-keys", "-K", "-c", &client, "C-b", "F8"]);
    wait_for("repeat ends", || ctx.ok(&["display-message", "-p", "-c", &client, "#{client_key_table}"]).trim() == "foo");
}

#[test]
#[cfg(unix)] // a command ended by a signal: Windows has no signals
fn popup_command_ended_by_a_signal_gives_its_signal_number() {
    // popup_job_complete_cb: WTERMSIG for a command a signal ended, which the waiting
    // command-line client exits with
    let ctx = Ctx::new("popup-signal");
    let _t = start(&ctx, "w");
    let client = only_client(&ctx);
    for (sig, code) in [("TERM", 15), ("KILL", 9)] {
        let cmd = format!("kill -{sig} $$");
        let out = ctx.command().args(["display-popup", "-c", &client, "-E", "-w", "30", "-h", "6", &cmd]).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{sig}");
    }
    let out = ctx.command().args(["display-popup", "-c", &client, "-E", "-w", "30", "-h", "6", "exit 5"]).output().unwrap();
    assert_eq!(out.status.code(), Some(5));
}

/// After `seq 1 60` (`1..60` in PowerShell): the line "60" and the prompt after it are on the
/// screen. The typed command line also holds "60" in PowerShell, so a plain contains("60")
/// can pass before the output, and copy mode would start without the history.
fn sixty_printed(ctx: &Ctx, target: &str) -> bool {
    let lines: Vec<String> = ctx.capture(target).lines().map(|l| l.trim_end().to_string()).collect();
    lines.iter().position(|l| l == "60").is_some_and(|i| lines[i + 1..].iter().any(|l| !l.is_empty()))
}

// (Unix only: on Windows ConPTY stands between this terminal and the client, renders the
// client's output again and reads the terminal's input as console keys, so the queries
// and replies do not pass through as they are)
#[cfg(unix)]
#[test]
fn escape_is_not_delayed_once_later_replies_show_xtversion_will_not_come() {
    // tmux 3.8 waits 500ms on an Escape until the start timer (5s) when XTVERSION is not
    // answered; here the DECRPM and colour replies (asked after it) end that wait, and an
    // XTVERSION reply that still comes is read as one, not typed
    // Windows Terminal's replies to the attach requests: it answers all but XTVERSION
    const WT_REPLIES: [(&[u8], &[u8]); 5] = [
        (b"\x1b[c", b"\x1b[?61;4;6;7;14;21;22;23;24;28;32;42;52c"),
        (b"\x1b[>c", b"\x1b[>0;10;1c"),
        (b"\x1b[?2026$p", b"\x1b[?2026;2$y"),
        (b"\x1b]10;?\x1b\\", b"\x1b]10;rgb:cccc/cccc/cccc\x1b\\"),
        (b"\x1b]11;?\x1b\\", b"\x1b]11;rgb:0c0c/0c0c/0c0c\x1b\\"),
    ];
    let ctx = Ctx::new("late-xda");
    ctx.ok(&["new-session", "-d", "-s", "wt", "-x", "80", "-y", "23", CAT_V]);
    ctx.ok(&["set-option", "-s", "escape-time", "10"]);
    ctx.ok(&["bind-key", "-n", "M-x", "set", "-g", "@k", "meta"]);
    let t = Term::attach_answering(&ctx, &["attach-session", "-t", "wt"], 80, 24, &WT_REPLIES);
    t.wait_screen("attached", |s| s.contains("[wt]"));
    let client = only_client(&ctx);
    let fmt = |f: &str| ctx.ok(&["display-message", "-p", "-c", &client, f]).trim().to_string();
    wait_for("the replies are read", || fmt("#{client_termfeatures}").split(',').any(|f| f == "sync"));
    std::thread::sleep(Duration::from_millis(200));
    // Escape, then x after 150ms: two keys, not M-x
    t.type_now(b"\x1b");
    std::thread::sleep(Duration::from_millis(150));
    t.type_now(b"x");
    wait_for("Escape and x reach the pane", || ctx.capture("wt").contains("^[x"));
    assert_eq!(ctx.fmt("wt", "[#{@k}]"), "[]");
    // a late XTVERSION reply, in two reads, is a reply
    t.type_now(b"\x1bP>");
    std::thread::sleep(Duration::from_millis(100));
    t.type_now(b"|Late(1)\x1b\\");
    wait_for("the late reply is read", || fmt("#{client_termtype}") == "Late(1)");
    t.type_now(b"y");
    wait_for("y reaches the pane", || ctx.capture("wt").contains("^[xy"));
    let pane = ctx.capture("wt");
    assert!(!pane.contains("Late") && !pane.contains("P>"), "{pane}");
}

/// A prompt's answer in the single quotes of a { } block's shell command reaches the shell
/// that runs it (if-shell's: /bin/sh on Unix, PowerShell on Windows) exactly, with no way
/// out of the quotes: an answer that would leave them makes the test exit 3.
#[test]
fn prompt_answers_stay_in_the_quotes_of_the_shell_that_runs_them() {
    let ctx = Ctx::new("prompt-quotes");
    let answers = ["x'; exit 3; '", "it's", "\u{2018}x\u{2019}; exit 3; \u{2018}", "a\\'b; exit 3 #", "$(exit 3)`exit 3`"];
    // the server's environment (which jobs inherit) has the expected answers
    let mut start = ctx.command();
    for (i, a) in answers.iter().enumerate() {
        start.env(format!("PT_Q{i}"), format!("A{a}"));
    }
    assert!(start.args(["new-session", "-d", "-s", "q", "-x", "100", "-y", "30"]).status().unwrap().success());
    let check = if cfg!(windows) {
        "if ('A%%' -ceq \\\"$env:PT_Q%2\\\") { exit 0 } else { exit 1 }"
    } else {
        "test 'A%%' = \\\"$PT_Q%2\\\""
    };
    let dir = ctx.temp("-quotes");
    std::fs::create_dir_all(&dir).unwrap();
    let conf = dir.join("quotes.conf");
    // (\$ keeps the parser from expanding the variable itself)
    let check = check.replace('$', "\\$");
    std::fs::write(&conf, format!("bind -n F2 command-prompt -p a,n {{ if-shell \"{check}\" {{ set -g @r yes }} {{ set -g @r no }} }}\n")).unwrap();
    ctx.ok(&["source-file", &conf.to_string_lossy().replace('\\', "/")]);
    let t = Term::attach(&ctx, &["attach-session", "-t", "q"], 100, 30);
    t.wait_screen("status line", |s| s.contains("[q]"));
    for (i, a) in answers.iter().enumerate() {
        ctx.ok(&["set", "-g", "@r", "pending"]);
        t.send(b"\x1bOQ");
        wait_for("prompt", || t.row(29).starts_with("a "));
        t.send(format!("{a}\r{i}\r").as_bytes());
        wait_for(&format!("if-shell for {a:?}"), || ctx.ok(&["show", "-gv", "@r"]).trim() != "pending");
        assert_eq!(ctx.ok(&["show", "-gv", "@r"]).trim(), "yes", "{a:?}");
    }
    // the same if-shell bound to a key from the prompt (bind-key's words are if-shell's
    // arguments, so its test is a shell's), run when the key is pressed
    std::fs::write(&conf, format!("bind -n F2 command-prompt -p a,n {{ bind -n F4 if-shell \"{check}\" {{ set -g @r yes }} {{ set -g @r no }} }}\n")).unwrap();
    ctx.ok(&["source-file", &conf.to_string_lossy().replace('\\', "/")]);
    for (i, a) in answers.iter().enumerate() {
        let _ = ctx.cmd(&["unbind", "-n", "F4"]);
        ctx.ok(&["set", "-g", "@r", "pending"]);
        t.send(b"\x1bOQ");
        wait_for("prompt", || t.row(29).starts_with("a "));
        t.send(format!("{a}\r{i}\r").as_bytes());
        wait_for(&format!("F4 bound for {a:?}"), || {
            let (ok, keys) = ctx.cmd(&["list-keys", "-T", "root", "F4"]);
            ok && keys.contains("if-shell")
        });
        t.send(b"\x1bOS");
        wait_for(&format!("bound if-shell for {a:?}"), || ctx.ok(&["show", "-gv", "@r"]).trim() != "pending");
        assert_eq!(ctx.ok(&["show", "-gv", "@r"]).trim(), "yes", "bound {a:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_status_line_menu_for_another_window_opens_in_the_current_one() {
    // tmux 3.8a (cmd_display_menu_get_menu_pos, menu_display): from the mouse a menu is
    // shown in the client's current window, and its items still act on the window that
    // was clicked (regress/status-menu.sh)
    let ctx = Ctx::new("status-menu");
    let t = start(&ctx, "sm");
    ctx.ok(&["rename-window", "-t", "sm:0", "main"]);
    ctx.ok(&["new-window", "-d", "-t", "sm:1", "-n", "other"]);
    ctx.ok(&["set", "-g", "mouse", "on"]);
    t.wait_screen("both windows", |s| s.lines().nth(29).is_some_and(|l| l.contains("1:other")));
    let x = t.row(29).find("1:other").unwrap() as u16;
    // (held down: a release outside a menu without -O closes it, menu_key)
    t.mouse(2, x + 1, 29, false);
    t.wait_screen("the menu in the current window", |s| s.contains("1:other") && s.contains("Kill") && s.contains("Respawn"));
    assert_eq!(ctx.fmt("sm", "#{window_index}"), "0");
    // its items act on the window clicked
    t.send(b"X");
    wait_for("window 1 killed", || ctx.ok(&["list-windows", "-t", "sm", "-F", "#{window_index}"]).trim() == "0");
    assert_eq!(ctx.fmt("sm", "#{window_name}"), "main");
}
