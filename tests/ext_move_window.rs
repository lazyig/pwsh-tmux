//! ext-defaults: `prefix .` runs move-window-or-new-session, which makes the session a
//! `-t name:` names when there is none, after offering those with similar names.

mod common;
use common::*;

/// Without extensions (a default build, or PWSH_TMUX_NO_EXT) `.` is tmux's binding.
#[test]
fn without_the_extension_the_key_is_tmuxs() {
    let ctx = Ctx::new("movenew-off");
    ctx.ok(&["new-session", "-d", "-s", "a"]);
    let keys = ctx.ok(&["list-keys", "-T", "prefix", "."]);
    assert!(keys.contains("command-prompt { move-window -t \"%%\" }") || keys.contains("command-prompt { move-window -t '%%' }"), "{keys}");
    let error = ctx.fails(&["move-window-or-new-session", "-t", "x:"]);
    let want = if cfg!(feature = "ext-defaults") { "extensions are turned off" } else { "unknown command" };
    assert!(error.contains(want), "{error}");
}

#[cfg(feature = "ext-defaults")]
mod on {
    use super::*;

    const NEW: &str = "move-window-or-new-session";

    /// A server with the extensions on, a session `w` with windows `one` and `two` (the
    /// current one, in a directory of its own) and a client attached to it.
    fn start(name: &str, others: &[&str]) -> (Ctx, Term, String) {
        let ctx = Ctx::with_ext(name);
        let dir = ctx.temp("-dir");
        std::fs::create_dir_all(&dir).unwrap();
        let dir = if cfg!(unix) { std::fs::canonicalize(&dir).unwrap() } else { dir };
        let dir = dir.to_string_lossy().into_owned();
        let mut argv = vec!["new-session", "-d", "-s", "w", "-n", "one", "-x", "80", "-y", "24"];
        argv.extend(sleep_argv("300"));
        ctx.ok(&argv);
        let mut argv = vec!["new-window", "-t", "w:", "-n", "two", "-c", dir.as_str()];
        argv.extend(sleep_argv("300"));
        ctx.ok(&argv);
        for s in others {
            let mut argv = vec!["new-session", "-d", "-s", *s, "-n", "there"];
            argv.extend(sleep_argv("300"));
            ctx.ok(&argv);
        }
        ctx.ok(&["set-option", "-g", "display-time", "20000"]);
        let term = Term::attach(&ctx, &["attach-session", "-t", "=w"], 80, 24);
        wait_for("the client", || ctx.ok(&["list-clients", "-F", "#{client_session}"]) == "w\n");
        term.wait_screen("the status line", |s| s.contains("two"));
        (ctx, term, dir)
    }

    /// `prefix .`, then the target typed at its prompt.
    fn type_target(term: &Term, target: &str) {
        term.prefix(b".");
        term.wait_screen("the prompt", |s| s.contains("(move-window)"));
        term.send(target.as_bytes());
        term.send(b"\r");
    }

    fn sessions(ctx: &Ctx) -> Vec<String> {
        let mut v: Vec<String> = ctx.ok(&["list-sessions", "-F", "#{session_name}"]).lines().map(String::from).collect();
        v.sort();
        v
    }

    fn windows(ctx: &Ctx, session: &str) -> String {
        ctx.ok(&["list-windows", "-t", &format!("={session}:"), "-F", "#{window_index}:#{window_name}"])
    }

    fn client_on(ctx: &Ctx, session: &str, window: &str) {
        let want = format!("{session} {window}\n");
        wait_for(&format!("the client on {want}"), || ctx.ok(&["list-clients", "-F", "#{client_session} #{window_name}"]) == want);
    }

    #[test]
    fn the_key_and_its_note() {
        let ctx = Ctx::with_ext("movenew-key");
        ctx.ok(&["new-session", "-d", "-s", "a"]);
        let keys = ctx.ok(&["list-keys", "-T", "prefix", "."]);
        assert!(keys.contains("command-prompt -p (move-window) { move-window-or-new-session -t \"%%\" }"), "{keys}");
        assert!(ctx.ok(&["list-keys", "-N", "-T", "prefix", "."]).contains("Move the current window"));
        assert!(ctx.ok(&["list-commands", NEW]).contains("[-abcdfk] [-s src-window] [-t dst-window]"));

        // the configuration's binding wins
        let ctx = Ctx::with_ext("movenew-rebind");
        let conf = ctx.temp(".conf");
        std::fs::write(&conf, "bind . command-prompt { move-window -t '%%' }\n").unwrap();
        ctx.ok(&["-f", &conf.to_string_lossy(), "new-session", "-d", "-s", "a"]);
        assert!(!ctx.ok(&["list-keys", "-T", "prefix", "."]).contains(NEW));
        let _ = std::fs::remove_file(conf);
    }

    #[test]
    fn a_target_move_window_takes_is_move_windows() {
        let ctx = Ctx::with_ext("movenew-same");
        for s in ["a", "project"] {
            ctx.ok(&["new-session", "-d", "-s", s, "-n", "one"]);
        }
        ctx.ok(&["new-window", "-d", "-t", "a:", "-n", "two"]);
        ctx.ok(&["new-window", "-d", "-t", "a:", "-n", "three"]);
        ctx.ok(&[NEW, "-d", "-s", "a:two", "-t", "project:"]);
        // a unique start of a name, and an index
        ctx.ok(&[NEW, "-d", "-s", "a:three", "-t", "proj:7"]);
        assert_eq!(windows(&ctx, "project"), "1:one\n2:two\n7:three\n");
        assert_eq!(sessions(&ctx), ["a", "project"]);
        // the errors are move-window's, and nothing is made
        for args in [
            ["-s", "a:1", "-t", "project:1"],
            ["-s", "a:1", "-t", "nope:name"],
            ["-s", "a:1", "-t", "nope:+1"],
            ["-s", "a:1", "-t", "no*:"],
            ["-s", "a:1", "-t", "nope:.1"],
            ["-s", "nope:1", "-t", "other:"],
        ] {
            let ours = ctx.fails(&[&[NEW], &args[..]].concat());
            let tmuxs = ctx.fails(&[&["move-window"], &args[..]].concat());
            assert_eq!(ours, tmuxs, "{args:?}");
        }
        assert_eq!(sessions(&ctx), ["a", "project"]);
        // similar names and nobody to ask: nothing is made
        assert_eq!(ctx.fails(&[NEW, "-s", "a:1", "-t", "projet:"]), "can't find session: projet\n");
        assert_eq!(sessions(&ctx), ["a", "project"]);
        // no similar name: made without a client too, around the window alone
        ctx.ok(&[NEW, "-s", "a:1", "-t", "fresh:"]);
        assert_eq!(windows(&ctx, "fresh"), "1:one\n");
        assert_eq!(sessions(&ctx), ["fresh", "project"], "a's last window took the session, as move-window");
    }

    #[test]
    fn a_window_leaves_the_group_of_a_session_that_goes_with_the_switch() {
        // code-server's tabs: a grouped session per client, destroyed once unattached
        for (target, made) in [("bg", true), ("there:", false)] {
            let ctx = Ctx::with_ext("movenew-group");
            let mut argv = vec!["new-session", "-d", "-s", "base", "-n", "one", "-x", "80", "-y", "24"];
            argv.extend(sleep_argv("300"));
            ctx.ok(&argv);
            let mut argv = vec!["new-window", "-d", "-t", "base:", "-n", "rc"];
            argv.extend(sleep_argv("300"));
            ctx.ok(&argv);
            let mut argv = vec!["new-session", "-d", "-s", "there", "-n", "x"];
            argv.extend(sleep_argv("300"));
            ctx.ok(&argv);
            ctx.ok(&["new-session", "-d", "-s", "tab", "-t", "=base"]);
            ctx.ok(&["select-window", "-t", "=tab:rc"]);
            ctx.ok(&["set-option", "-g", "display-time", "20000"]);
            let term = Term::attach(&ctx, &["attach-session", "-t", "=tab"], 80, 24);
            wait_for("the client", || ctx.ok(&["list-clients", "-F", "#{client_session}"]) == "tab\n");
            ctx.ok(&["set-option", "-t", "=tab:", "destroy-unattached", "on"]);
            type_target(&term, target);
            let to = target.trim_end_matches(':');
            if made {
                // a new session: the client goes with the window, and its tab session goes
                client_on(&ctx, to, "rc");
                wait_for("the tab session gone", || !sessions(&ctx).contains(&"tab".to_string()));
            } else {
                // move-window itself: the client stays
                wait_for("the window moved", || windows(&ctx, to).contains(":rc\n"));
                assert_eq!(windows(&ctx, "tab"), "1:one\n");
            }
            assert_eq!(windows(&ctx, "base"), "1:one\n", "made {made}");
            assert!(windows(&ctx, to).contains(":rc\n"));
        }
    }

    #[test]
    fn a_new_name_makes_a_session_in_the_panes_directory() {
        let (ctx, term, dir) = start("movenew-new", &[]);
        let pane = ctx.fmt("w:two", "#{pane_id}");
        type_target(&term, "fresh:");
        client_on(&ctx, "fresh", "two");
        term.wait_screen("the message", |s| s.contains("reated session 'fresh' and moved window 1 there"));
        assert_eq!(windows(&ctx, "fresh"), "1:two\n");
        assert_eq!(windows(&ctx, "w"), "1:one\n");
        assert_eq!(ctx.fmt("fresh:", "#{pane_id}"), pane);
        assert_eq!(ctx.fmt("fresh:", "#{session_path}"), dir);
        assert_eq!(ctx.fmt("fresh:", "#{session_windows}"), "1");

        // an index, and the session's last window: the client goes with it
        type_target(&term, "last one:7");
        client_on(&ctx, "last one", "two");
        term.wait_screen("the message", |s| s.contains("reated session 'last one' and moved window 7 there"));
        assert_eq!(windows(&ctx, "last one"), "7:two\n");
        assert_eq!(sessions(&ctx), ["last one", "w"]);

        // a bare name that is no window and no session (cmd_find_get_window found nothing)
        type_target(&term, "bare");
        client_on(&ctx, "bare", "two");
        term.wait_screen("the message", |s| s.contains("reated session 'bare' and moved window 1 there"));
        assert_eq!(sessions(&ctx), ["bare", "w"]);
    }

    #[test]
    fn similar_names_are_offered_first() {
        let (ctx, term, _) = start("movenew-like", &["project", "projects", "other"]);
        type_target(&term, "projet:");
        term.wait_screen("the menu", |s| s.contains("no session 'projet'") && s.contains("Create session 'projet'"));
        let screen = term.contents();
        let row = |text: &str| screen.lines().position(|l| l.contains(text)).unwrap_or_else(|| panic!("{text}:\n{screen}"));
        assert!(row(" project ") < row(" projects ") && row(" projects ") < row("Create session"), "{screen}");
        assert!(!screen.lines().any(|l| l.contains(" other ") && l.contains("(2)")), "{screen}");
        assert_eq!(sessions(&ctx), ["other", "project", "projects", "w"]);

        // q: nothing happens
        term.send(b"q");
        term.wait_screen("no menu", |s| !s.contains("Create session"));
        assert_eq!(windows(&ctx, "w"), "1:one\n2:two\n");

        // the first item moves the window there
        type_target(&term, "projet:");
        term.wait_screen("the menu", |s| s.contains("Create session 'projet'"));
        term.send(b"1");
        client_on(&ctx, "project", "two");
        term.wait_screen("the message", |s| s.contains("oved window 2 to session 'project'"));
        assert_eq!(windows(&ctx, "project"), "1:there\n2:two\n");
        assert_eq!(sessions(&ctx), ["other", "project", "projects", "w"]);

        // n makes the session typed, at the index typed
        type_target(&term, "projet:3");
        term.wait_screen("the menu", |s| s.contains("Create session 'projet'"));
        term.send(b"n");
        client_on(&ctx, "projet", "two");
        assert_eq!(windows(&ctx, "projet"), "3:two\n");
        assert_eq!(windows(&ctx, "project"), "1:there\n");

        // `=name:` is the exact name: not the session it starts
        type_target(&term, "=proj:");
        term.wait_screen("the menu", |s| s.contains("Create session 'proj'"));
        term.send(b"n");
        wait_for("proj", || sessions(&ctx).contains(&"proj".to_string()));
    }

    #[test]
    fn names_with_spaces_quotes_and_hashes() {
        // (a name with ; or a quote cannot be typed at the prompt, as with tmux's '%%')
        const THERE: &str = "it's #1; \"a\" $x";
        const NAME: &str = "it's #2; \"a\" $x";
        let (ctx, term, _) = start("movenew-quote", &[THERE]);
        let shown = |s: &str| s.contains("Create session 'it's #2; \"a\" $x'");
        ctx.ok(&[NEW, "-t", &format!("{NAME}:")]);
        term.wait_screen("the menu", |s| shown(s) && s.contains("it's #1; \"a\" $x"));
        term.send(b"1");
        client_on(&ctx, THERE, "two");
        assert_eq!(windows(&ctx, THERE), "1:there\n2:two\n");

        ctx.ok(&[NEW, "-t", &format!("{NAME}:")]);
        term.wait_screen("the menu", shown);
        term.send(b"n");
        client_on(&ctx, NAME, "two");
        assert_eq!(windows(&ctx, NAME), "1:two\n");

        // typed at the prompt, with #[ which the menu must not take for a style
        ctx.ok(&["switch-client", "-t", "=w:"]);
        type_target(&term, "a #[x] #{pid} b:");
        client_on(&ctx, "a #[x] #{pid} b", "one");
    }

    #[test]
    fn detached_move_keeps_the_client() {
        let (ctx, _term, _) = start("movenew-d", &[]);
        ctx.ok(&[NEW, "-d", "-t", "quiet:"]);
        assert_eq!(windows(&ctx, "quiet"), "1:two\n");
        client_on(&ctx, "w", "one");
    }
}
