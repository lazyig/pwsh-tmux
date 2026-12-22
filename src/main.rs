mod cells;
mod client;
mod cmdparse;
#[allow(dead_code)]
mod copymode;
/// Opt-in extensions (cargo features ext-*); empty hooks without them.
mod ext;
mod format;
mod ipc;
#[allow(dead_code)]
mod keys;
#[allow(dead_code)]
mod layout;
mod options;
mod opts;
mod protocol;
mod server;
mod term;
mod width;

const USAGE: &str = "\
usage: pwsh-tmux [-2CDlNuVv] [-c shell-command] [-f file] [-L socket-name]
                 [-S socket-path] [-T features] [command [flags]]

pwsh-tmux is a terminal multiplexer compatible with tmux's commands, key bindings,
options and formats, for Windows (ConPTY) and Unix.

Run `pwsh-tmux list-commands` for every command and `pwsh-tmux list-keys` for the
key bindings (default prefix: C-b). Configuration is read from ~/.pwsh-tmux.conf
or ~/.config/pwsh-tmux/pwsh-tmux.conf (tmux syntax; `source-file ~/.tmux.conf` works).

Environment: PWSH_TMUX_SHELL overrides the default shell (pwsh, then powershell on
Windows; pwsh, then $SHELL on Unix).
";

/// Command-line arguments and paste buffers that are not valid UTF-8 (tmux takes any
/// bytes; check_name rejects such names): each byte that is not part of a UTF-8 character
/// becomes a private-use character, and back to the byte when the client prints a reply.
pub mod rawarg {
    const BASE: u32 = 0x10FF00;

    pub fn is_raw(c: char) -> bool {
        (BASE..=BASE + 0xFF).contains(&(c as u32))
    }

    pub fn from_os(a: std::ffi::OsString) -> String {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            from_bytes(a.as_bytes())
        }
        #[cfg(not(unix))]
        {
            a.to_string_lossy().into_owned()
        }
    }

    /// The text [`to_bytes`] turns back into `bytes` (the bytes of a character that is
    /// itself one of the private-use ones are kept one by one too).
    pub fn from_bytes(bytes: &[u8]) -> String {
        let place = |b: &u8| char::from_u32(BASE + *b as u32).unwrap();
        let mut out = String::with_capacity(bytes.len());
        for chunk in bytes.utf8_chunks() {
            for c in chunk.valid().chars() {
                if is_raw(c) {
                    out.extend(c.encode_utf8(&mut [0; 4]).as_bytes().iter().map(place));
                } else {
                    out.push(c);
                }
            }
            out.extend(chunk.invalid().iter().map(place));
        }
        out
    }

    pub fn to_bytes(s: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(s.len());
        for c in s.chars() {
            if is_raw(c) {
                out.push((c as u32 - BASE) as u8);
            } else {
                out.extend(c.encode_utf8(&mut [0; 4]).as_bytes());
            }
        }
        out
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args_os().skip(1).map(rawarg::from_os).collect();
    if args.first().map(String::as_str) == Some("__server") {
        // __server [-c CWD] [CONFIG]: CWD is the starting client's directory
        let mut rest = args[1..].to_vec();
        let cwd = if rest.first().map(String::as_str) == Some("-c") && rest.len() > 1 { Some(rest.drain(..2).nth(1).unwrap_or_default()) } else { None };
        let config = rest.first().cloned();
        // The client starts the server with CREATE_NEW_PROCESS_GROUP, which turns Ctrl+C off
        // for it, and panes would inherit that: a C-c sent to a pane's console would then
        // never stop its program. Turn it back on before any pane starts.
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 0);
        }
        let code = match server::run(config, cwd) {
            Ok(()) => 0,
            Err(e) => {
                server::log(&format!("server failed: {e}"));
                1
            }
        };
        std::process::exit(code);
    }
    let mut g = client::Global { config: None, no_start: false, control: 0, features: String::new(), utf8: false };
    let mut shell_cmd = None;
    // global flags before the command
    while let Some(a) = args.first().cloned() {
        if !a.starts_with('-') || a == "-" {
            break;
        }
        args.remove(0);
        let mut chars = a[1..].chars().peekable();
        while let Some(c) = chars.next() {
            let mut value = || -> Option<String> {
                let rest: String = chars.by_ref().collect();
                if !rest.is_empty() { Some(rest) } else if !args.is_empty() { Some(args.remove(0)) } else { None }
            };
            match c {
                // Safe: no other threads exist yet.
                'L' => unsafe { std::env::set_var("PWSH_TMUX_SOCKET", value().unwrap_or_default()) },
                'S' => unsafe { std::env::set_var("PWSH_TMUX_SOCKET_PATH", value().unwrap_or_default()) },
                'f' => g.config = value(),
                'c' => shell_cmd = value(),
                // -T and -2 add to the client's features (tty_parse_features)
                'T' | '2' => {
                    let f = if c == '2' { "256".to_string() } else { value().unwrap_or_default() };
                    if !g.features.is_empty() { g.features.push(','); }
                    g.features.push_str(&f);
                }
                'N' => g.no_start = true,
                'V' => {
                    println!("pwsh-tmux {}{}", env!("CARGO_PKG_VERSION"), ext::version_suffix());
                    return;
                }
                'h' => {
                    print!("{USAGE}");
                    return;
                }
                'C' => g.control = (g.control + 1).min(2),
                'u' => g.utf8 = true,
                'D' | 'l' | 'v' => {}
                '-' => {
                    if a == "--help" {
                        print!("{USAGE}");
                        return;
                    }
                    if a == "--version" {
                        println!("pwsh-tmux {}{}", env!("CARGO_PKG_VERSION"), ext::version_suffix());
                        return;
                    }
                }
                _ => {
                    eprintln!("pwsh-tmux: unknown option -- {c}\n{USAGE}");
                    std::process::exit(1);
                }
            }
        }
    }
    if let Some(cmd) = shell_cmd {
        let status = server::procinfo::shell_command(&cmd).status().map(|s| s.code().unwrap_or(1)).unwrap_or(127);
        std::process::exit(status);
    }
    std::process::exit(client::main(args, g));
}
