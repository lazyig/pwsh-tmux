//! Platform helpers: default shell, hostname, and what a pane is running.

pub fn which(prog: &str) -> Option<std::path::PathBuf> {
    let p = std::path::Path::new(prog);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(prog)).find(|f| f.is_file())
}

pub fn home_dir() -> Option<String> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var(var).ok().filter(|s| !s.is_empty())
}

pub fn hostname() -> String {
    #[cfg(windows)]
    {
        std::env::var("COMPUTERNAME").unwrap_or_default()
    }
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            return String::from_utf8_lossy(&buf[..end]).into_owned();
        }
        String::new()
    }
}

/// The shell used when neither a command nor default-command is given.
pub fn default_shell() -> String {
    if let Ok(sh) = std::env::var("PWSH_TMUX_SHELL") {
        if !sh.is_empty() {
            return sh;
        }
    }
    #[cfg(windows)]
    {
        if which("pwsh.exe").is_some() { "pwsh.exe".into() } else { "powershell.exe".into() }
    }
    #[cfg(unix)]
    {
        if which("pwsh").is_some() {
            return "pwsh".into();
        }
        std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into())
    }
}

/// Whether `path` is a file that may be run (checkshell's access X_OK).
#[cfg(unix)]
pub fn is_executable(path: &str) -> bool {
    let Ok(c) = std::ffi::CString::new(path) else { return false };
    std::path::Path::new(path).is_file() && unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0
}

pub fn is_powershell(shell: &str) -> bool {
    let stem = std::path::Path::new(shell).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    stem == "pwsh" || stem == "powershell"
}

/// (Either separator on any platform, so the Windows choices are tested everywhere.)
fn is_cmd(shell: &str) -> bool {
    shell_kind(shell) == ShellKind::Cmd
}

/// The quoting a shell reads a command string with, for escaping a prompt's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellKind {
    /// sh and its kin: '\'' puts a single quote in a single-quoted string.
    Posix,
    /// PowerShell: '' (or a doubled ‘ ’ ‚ ‛) puts a single quote in one.
    PowerShell,
    /// cmd.exe: no single quotes; ^ escapes a special character outside double quotes.
    Cmd,
    /// Any other shell, whose quoting is not known.
    Other,
}

/// The kind of a shell from its name or path (either separator, any case, with or
/// without .exe), on any platform, so the Windows choices are tested everywhere.
pub fn shell_kind(shell: &str) -> ShellKind {
    let name = shell.rsplit(['/', '\\']).next().unwrap_or(shell).to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    match name {
        "pwsh" | "pwsh-preview" | "powershell" => ShellKind::PowerShell,
        "cmd" => ShellKind::Cmd,
        "sh" | "bash" | "dash" | "ash" | "zsh" | "ksh" | "ksh93" | "mksh" | "lksh" | "oksh" | "pdksh" | "yash" | "posh" | "bosh" => ShellKind::Posix,
        _ => ShellKind::Other,
    }
}

/// Wraps the user's prompt so PowerShell reports its location with OSC 7; that is how
/// #{pane_current_path} works on Windows, where another process's cwd can't be read
/// (and PowerShell's Set-Location does not change its process's directory anyway).
/// The user's prompt runs first, so it still sees `$?` of the command line (a prompt
/// such as oh-my-posh's shows a failure from it); the location is written before the
/// prompt's text is. `%` and `;` are percent-encoded: the URL is decoded, and `;` would
/// end the OSC field.
const PWSH_HOOK: &str = "$global:__pwsh_tmux_prompt = $function:prompt; \
function global:prompt { $p = & $global:__pwsh_tmux_prompt; \
$l = $executionContext.SessionState.Path.CurrentLocation; \
if ($l.Provider.Name -eq 'FileSystem') { [Console]::Write([char]27 + ']7;file://localhost/' + ($l.ProviderPath -replace '%','%25' -replace ';','%3B' -replace '\\\\','/') + [char]7) }; \
$p }";

/// [`PWSH_HOOK`], with `marks` also writing OSC 133 A where each prompt starts (the
/// extensions' choice, see `ext::prompt_marks`), after the user's prompt has run (so it
/// still sees `$?`) and before its text is written: copy mode's next-prompt and
/// previous-prompt and the pane-shell-prompt hook then work for PowerShell. A prompt that
/// writes its own marks (oh-my-posh's shell integration) marks the same line again.
fn pwsh_hook(marks: bool) -> String {
    const CALL: &str = "$p = & $global:__pwsh_tmux_prompt; ";
    if !marks {
        return PWSH_HOOK.into();
    }
    PWSH_HOOK.replacen(CALL, &format!("{CALL}[Console]::Write([char]27 + ']133;A' + [char]7); "), 1)
}

/// argv for an interactive shell.
pub fn interactive(shell: &str) -> Vec<String> {
    if is_powershell(shell) {
        let mut v = vec![shell.to_string(), "-NoLogo".into()];
        if cfg!(windows) && std::env::var_os("PWSH_TMUX_NO_HOOK").is_none() {
            v.extend(["-NoExit".into(), "-Command".into(), pwsh_hook(crate::ext::prompt_marks())]);
        }
        return v;
    }
    vec![shell.to_string()]
}

/// What a shell is given to run a command string (tmux's `default-shell -c command`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellCommand {
    /// The program and its words, which Windows puts on the command line quoted for
    /// CommandLineToArgvW (a `"` in a word becomes `\"`).
    pub argv: Vec<String>,
    /// The rest of the command line, put there as it is: for cmd.exe on Windows, which
    /// reads its command line itself and takes `\"` as a backslash and a quote.
    pub raw: Option<String>,
}

impl ShellCommand {
    /// A program and its words, none of them raw.
    pub fn words(argv: Vec<String>) -> ShellCommand {
        ShellCommand { argv, raw: None }
    }

    /// A process for it (the command line as said above).
    pub fn command(&self) -> std::process::Command {
        let mut c = std::process::Command::new(&self.argv[0]);
        c.args(&self.argv[1..]);
        if let Some(raw) = &self.raw {
            #[cfg(windows)]
            std::os::windows::process::CommandExt::raw_arg(&mut c, raw);
            #[cfg(not(windows))]
            c.arg(raw);
        }
        c
    }
}

/// cmd.exe's command line after its name for running `command` as it is: `/s` makes
/// `/c` take off just the first and the last quote of the line, which are these, so
/// none of `command`'s own quotes are removed (without `/s`, a command that starts with
/// a quote would lose that one and its last).
pub fn cmd_line(command: &str) -> String {
    format!("/s /c \"{command}\"")
}

/// How `shell` runs a command string (tmux's `default-shell -c command`).
pub fn via_shell(shell: &str, command: &str) -> ShellCommand {
    via_shell_on(shell, command, cfg!(windows))
}

/// [`via_shell`] on Windows or elsewhere.
fn via_shell_on(shell: &str, command: &str, windows: bool) -> ShellCommand {
    if is_cmd(shell) {
        if windows {
            return ShellCommand { argv: vec![shell.into()], raw: Some(cmd_line(command)) };
        }
        return ShellCommand::words(vec![shell.into(), "/c".into(), command.into()]);
    }
    if is_powershell(shell) {
        return ShellCommand::words(vec![shell.into(), "-NoLogo".into(), "-Command".into(), command.into()]);
    }
    ShellCommand::words(vec![shell.into(), "-c".into(), command.into()])
}

/// A command string the shell of jobs runs in this process's console (`-c`, and
/// commands the server gives the client to run, such as lock-command).
pub fn shell_command(command: &str) -> std::process::Command {
    #[cfg(windows)]
    {
        via_shell(&default_shell(), command).command()
    }
    #[cfg(unix)]
    {
        // job_run: argv[0] is the shell's name (shell_argv0)
        use std::os::unix::process::CommandExt;
        let mut c = std::process::Command::new("/bin/sh");
        c.arg0("sh").args(["-c", command]);
        c
    }
}

/// Shell used for run-shell / if-shell / #() / pipe-pane / copy-pipe jobs, whose output
/// the server reads or whose input it writes. On Windows the server has no console, and
/// a console program it starts gets one in the system's console code page (an OEM one
/// such as 437 or 949, unless UTF-8 is set for the system), in which PowerShell and
/// cmd.exe write to a pipe and read one, losing what it has no character for (`é` is `e`
/// in 949); PowerShell reads its standard input in the code page it starts with, so
/// nothing its command does can change that. So the server makes one console without a
/// window for its jobs, in UTF-8 ([`win::jobs_console`]), and each job's shell is started
/// in it as the server's own child, with the standard input, output and error the caller
/// gives it and its command as it is. Without that console a job gets one of its own,
/// without a window, in the system's code page. What is not UTF-8 is read in the system's
/// console code page ([`job_text`]).
pub fn job_command(command: &str) -> std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let shell = default_shell();
        let in_jobs_console = win::jobs_console();
        let mut c = via_shell(&shell, &job_script(&shell, command, in_jobs_console)).command();
        c.creation_flags(job_creation_flags(in_jobs_console));
        c
    }
    #[cfg(unix)]
    {
        shell_command(command)
    }
}

/// What Windows PowerShell 5.1 runs first in the jobs' UTF-8 console. Its
/// `[Console]::InputEncoding` and `[Console]::OutputEncoding` there are .NET Framework's
/// code page 65001 encoding, which has a byte order mark: the writer it gives a program
/// it pipes to writes that mark before the text (`'x' | findstr x` finds nothing, as
/// findstr reads `\u{feff}x`), and one shows in what such a program prints (`'x' | more`).
/// The same encoding without the mark keeps what is piped as `$OutputEncoding` makes it
/// (ASCII, unless the profile sets it): the console's code pages stay 65001, and the
/// job's input is read in UTF-8 as before. It is a line of its own, so the job's command
/// is as typed from the start of the next one, its line numbers one more. A command whose
/// first statement must come first (`using`, `param(...)`) is run without it
/// ([`must_come_first`]). PowerShell 7 gives its encodings no mark.
#[cfg_attr(not(windows), allow(dead_code))]
pub const PS51_JOB_PRELUDE: &str = "try { [Console]::InputEncoding = New-Object System.Text.UTF8Encoding $false; [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false } catch {};";

/// Whether the first statement of PowerShell `command`, after blank space and comments
/// (`# ...` to the line's end, `<# ... #>`, which `#requires` is one of), is one that
/// must be the script's first: `using` or a `param` block.
#[cfg_attr(not(windows), allow(dead_code))]
fn must_come_first(command: &str) -> bool {
    let mut rest = command;
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("<#") {
            match after.find("#>") {
                Some(end) => rest = &after[end + 2..],
                None => return false,
            }
        } else if rest.starts_with('#') {
            match rest.find('\n') {
                Some(end) => rest = &rest[end + 1..],
                None => return false,
            }
        } else {
            break;
        }
    }
    let word: String = rest.chars().take_while(|c| c.is_ascii_alphabetic()).collect::<String>().to_ascii_lowercase();
    let next = rest[word.len()..].chars().next();
    match word.as_str() {
        "using" => next.is_some_and(char::is_whitespace),
        "param" => next.is_some_and(|c| c == '(' || c.is_whitespace()),
        _ => false,
    }
}

/// Whether `shell` is Windows PowerShell (powershell.exe, 5.1 and before), not
/// PowerShell 7 (pwsh). (Either separator on any platform.)
#[cfg_attr(not(windows), allow(dead_code))]
fn is_windows_powershell(shell: &str) -> bool {
    let name = shell.rsplit(['\\', '/']).next().unwrap_or(shell).to_lowercase();
    name == "powershell" || name == "powershell.exe"
}

/// The command string a job's `shell` runs for `command`: [`PS51_JOB_PRELUDE`] and then
/// `command` for Windows PowerShell in the jobs' console (unless its first statement
/// must come first), else `command` as it is.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn job_script(shell: &str, command: &str, in_jobs_console: bool) -> String {
    if in_jobs_console && is_windows_powershell(shell) && !must_come_first(command) {
        format!("{PS51_JOB_PRELUDE}\n{command}")
    } else {
        command.to_string()
    }
}

/// Windows' CREATE_NO_WINDOW: a console program gets a console of its own, without a
/// window.
#[cfg_attr(not(windows), allow(dead_code))]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The process creation flags of a job on Windows: none in the jobs' console, which the
/// job then shares with the server, else CREATE_NO_WINDOW, so that no console window
/// shows either way. (Not DETACHED_PROCESS, which would start the shell without a console
/// and give each console program it runs one with a window; not CREATE_NEW_CONSOLE,
/// whose console has a window.)
#[cfg_attr(not(windows), allow(dead_code))]
pub fn job_creation_flags(in_jobs_console: bool) -> u32 {
    if in_jobs_console { 0 } else { CREATE_NO_WINDOW }
}

/// Windows' console control events (wincon.h): Ctrl+C, Ctrl+Break, the console closing,
/// the user logging off, the system shutting down.
#[cfg_attr(not(windows), allow(dead_code))]
pub const CTRL_EVENTS: [u32; 5] = [0, 1, 2, 5, 6];

/// Whether the server goes on after console control event `kind`, which reaches it once
/// it is in the jobs' console (it had none and got none before). Ctrl+C and Ctrl+Break a
/// job sends to all of the console: yes. Logoff: yes, as Windows sends it to a console
/// process that outlives a user's logoff (a server started over SSH, in session 0, when
/// any user logs off), and one in the user's session is ended at logoff anyway. Shutdown:
/// yes, the system ends it. The console closing: no, as Windows ends the process when
/// its handler returns whatever it returns.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn survives_ctrl_event(kind: u32) -> bool {
    let [c, brk, _close, logoff, shutdown] = CTRL_EVENTS;
    [c, brk, logoff, shutdown].contains(&kind)
}

/// Makes up to `tries` attempts, `pause` apart, until one succeeds; stops early when
/// `gone` says there is nothing left to wait for. Whether an attempt succeeded.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn retry(tries: u32, pause: std::time::Duration, mut attempt: impl FnMut() -> bool, mut gone: impl FnMut() -> bool) -> bool {
    for n in 0..tries {
        if attempt() {
            return true;
        }
        if gone() {
            // one more try: what was waited for may have come just before it went
            return attempt();
        }
        if n + 1 < tries {
            std::thread::sleep(pause);
        }
    }
    false
}

/// What a job printed, as text: on Unix the bytes as UTF-8, as tmux shows them. On
/// Windows each line that is UTF-8 is read as it is (jobs' consoles are UTF-8, see
/// [`job_command`]), and any other in the system's console code page (`GetOEMCP`): a
/// program that writes in that code page whatever its console's is, is shown as a pane
/// whose console has that code page shows it.
pub fn job_text(bytes: &[u8]) -> String {
    #[cfg(windows)]
    {
        let cp = unsafe { windows_sys::Win32::Globalization::GetOEMCP() };
        decode_lines(bytes, |line| win::code_page_text(line, cp))
    }
    #[cfg(not(windows))]
    {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// `bytes` line by line: a line that is UTF-8 as it is, any other by `other` (else with
/// U+FFFD for what is not UTF-8). A line ends after `\n`, which no byte of a multibyte
/// character in an OEM or ANSI code page is.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn decode_lines(bytes: &[u8], other: impl Fn(&[u8]) -> Option<String>) -> String {
    let mut out = String::with_capacity(bytes.len());
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        match std::str::from_utf8(line) {
            Ok(s) => out.push_str(s),
            Err(_) => match other(line) {
                Some(s) => out.push_str(&s),
                None => out.push_str(&String::from_utf8_lossy(line)),
            },
        }
    }
    out
}

pub fn program_name(argv0: &str) -> String {
    std::path::Path::new(argv0)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| argv0.to_string())
}

/// What each pane runs, for (shell pid, pty foreground process group) pairs: the
/// foreground program's name and, where it can be read, its working directory.
///
/// On Unix that is the pty's foreground process group. On Linux the name is the first
/// word of its command line (osdep_get_name), such as `-bash` or `/usr/bin/vim`; on
/// macOS it is the kernel's name for it (osdep-darwin.c), such as `zsh` or `vim`. On
/// Windows it is the deepest descendant of the pane's shell, found in one process
/// snapshot shared by all panes. This can be slow on a busy system, so the server calls
/// it off its main thread.
#[cfg(all(test, unix))]
pub fn pane_programs(panes: &[(Option<u32>, Option<i32>)]) -> Vec<(Option<String>, Option<String>)> {
    pane_programs_and_children(panes).into_iter().map(|(name, cwd, _)| (name, cwd)).collect()
}

/// [`pane_programs`], and whether a program runs under the pane's own process (Windows:
/// it has a descendant other than a console host; on Unix always false, where the pty's
/// foreground process group says it).
pub fn pane_programs_and_children(panes: &[(Option<u32>, Option<i32>)]) -> Vec<(Option<String>, Option<String>, bool)> {
    #[cfg(unix)]
    {
        panes
            .iter()
            .map(|&(pid, fg_pgrp)| {
                let (name, cwd) = fg_pgrp.map(|p| p as u32).or(pid).map_or((None, None), |p| unix_program(p, true));
                (name, cwd, false)
            })
            .collect()
    }
    #[cfg(windows)]
    {
        if panes.iter().all(|(pid, _)| pid.is_none()) {
            return vec![(None, None, false); panes.len()];
        }
        let table = win::snapshot();
        // the working directory comes from the shell's OSC 7 reports instead
        panes
            .iter()
            .map(|&(pid, _)| {
                let deepest = pid.and_then(|p| table.deepest(p));
                let child = deepest.as_ref().is_some_and(|(d, _)| Some(*d) != pid);
                (deepest.map(|(_, n)| program_name(&n)), None, child)
            })
            .collect()
    }
}

/// The name of what one pane runs, without its directory: the lookup the server makes
/// on its main thread on Unix as tmux does (a name check, `#{pane_current_command}`).
#[cfg(unix)]
pub fn pane_program(pid: Option<u32>, fg_pgrp: Option<i32>) -> Option<String> {
    unix_program(fg_pgrp.map(|p| p as u32).or(pid)?, false).0
}

/// The working directory of what one pane runs (osdep_get_cwd), read as a format
/// uses it on Unix. Where the foreground group's cannot be read (a setuid program such
/// as sudo, a zombie leader), that of the pane's own process, its session leader, as
/// osdep-linux.c falls back to (TIOCGSID). None for a process still running the
/// server's image (see exec_pending): it may not be in its directory yet. One that is
/// in exec, or a zombie, is read as it is (a zombie's cannot be: its leader's is used).
#[cfg(unix)]
pub fn pane_path(pid: Option<u32>, fg_pgrp: Option<i32>) -> Option<String> {
    let p = fg_pgrp.map(|p| p as u32).or(pid)?;
    if runs_server_image(p) {
        return None;
    }
    let cwd = |p: u32| {
        #[cfg(target_os = "macos")]
        {
            darwin::cwd(p)
        }
        #[cfg(not(target_os = "macos"))]
        {
            proc_cwd(p)
        }
    };
    cwd(p).or_else(|| pid.filter(|&sid| sid != p && !runs_server_image(sid)).and_then(cwd))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn proc_cwd(p: u32) -> Option<String> {
    std::fs::read_link(format!("/proc/{p}/cwd")).ok().map(|p| p.to_string_lossy().into_owned())
}

#[cfg(unix)]
fn unix_program(p: u32, with_cwd: bool) -> (Option<String>, Option<String>) {
    if exec_pending(p) {
        return (None, None);
    }
    #[cfg(target_os = "macos")]
    {
        // osdep_get_name and osdep_get_cwd in osdep-darwin.c
        (darwin::name(p), if with_cwd { darwin::cwd(p) } else { None })
    }
    #[cfg(not(target_os = "macos"))]
    {
        // osdep_get_name: the first word of its command line as it is (the name of the
        // program a pane runs is parse_window_name of it), else its name from the kernel
        let argv0 = std::fs::read(format!("/proc/{p}/cmdline")).ok().and_then(|c| {
            let first = c.split(|&b| b == 0).next().unwrap_or_default();
            (!first.is_empty()).then(|| String::from_utf8_lossy(first).into_owned())
        });
        let name = argv0.or_else(|| std::fs::read_to_string(format!("/proc/{p}/comm")).ok().map(|c| c.trim().to_string()));
        (name, if with_cwd { proc_cwd(p) } else { None })
    }
}

/// A pane's process that has not finished exec yet: what it runs is not known (the
/// caller uses the pane's start command). Between fork and exec it still runs the
/// server's image (its program and command line are the server's own) with the name of
/// the server thread that forked it, and during exec it has the new program but no
/// arguments yet and still the old name (the kernel sets the name before the arguments).
/// Checked before the name is read.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn exec_pending(pid: u32) -> bool {
    let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else { return false };
    cmdline.is_empty() || forked_server(pid, &cmdline)
}

/// A process between fork and exec, still running the server's image (exec_pending
/// without the arguments-not-yet-set case): what it reads as its directory may still be
/// the server's.
#[cfg(all(unix, not(target_os = "macos")))]
fn runs_server_image(pid: u32) -> bool {
    std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| !c.is_empty() && forked_server(pid, &c))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn forked_server(pid: u32, cmdline: &[u8]) -> bool {
    use std::sync::OnceLock;
    static SERVER: OnceLock<Option<(std::path::PathBuf, Vec<u8>)>> = OnceLock::new();
    let Some((exe, own)) = SERVER.get_or_init(|| Some((std::fs::read_link("/proc/self/exe").ok()?, std::fs::read("/proc/self/cmdline").ok()?))) else {
        return false;
    };
    cmdline == own.as_slice() && std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|e| e == *exe)
}

/// On macOS exec replaces the image, arguments and name at once.
#[cfg(target_os = "macos")]
fn runs_server_image(pid: u32) -> bool {
    exec_pending(pid)
}

/// On macOS a process between fork and exec runs the server's executable with the
/// server's arguments and name; exec replaces all of them at once. The executable is
/// compared first (cheap), then the arguments, so that another copy of this program
/// with other arguments (a client run in a pane) is not taken for one.
#[cfg(target_os = "macos")]
pub fn exec_pending(pid: u32) -> bool {
    use std::sync::OnceLock;
    static SERVER: OnceLock<Option<(Vec<u8>, Vec<u8>)>> = OnceLock::new();
    let Some((exe, own)) = SERVER.get_or_init(|| {
        let me = std::process::id();
        Some((darwin::path(me)?, darwin::procargs(me)?))
    }) else {
        return false;
    };
    darwin::path(pid).is_some_and(|p| p == *exe) && darwin::procargs(pid).is_some_and(|a| a == *own)
}

/// Process details from the Darwin kernel (libproc), as osdep-darwin.c reads them.
#[cfg(target_os = "macos")]
mod darwin {
    use std::mem::{size_of, MaybeUninit};

    fn c_str(bytes: &[libc::c_char]) -> Option<Vec<u8>> {
        let bytes: Vec<u8> = bytes.iter().map(|&c| c as u8).take_while(|&b| b != 0).collect();
        (!bytes.is_empty()).then_some(bytes)
    }

    /// proc_pidinfo for a fixed-size answer: the struct when the kernel filled all of it.
    fn pidinfo<T>(pid: u32, flavor: libc::c_int) -> Option<T> {
        let mut out = MaybeUninit::<T>::zeroed();
        let size = size_of::<T>() as libc::c_int;
        // SAFETY: out is size bytes and proc_pidinfo writes at most that many
        let n = unsafe { libc::proc_pidinfo(pid as libc::c_int, flavor, 0, out.as_mut_ptr().cast(), size) };
        // SAFETY: zeroed, then filled by the kernel; plain C data
        (n == size).then(|| unsafe { out.assume_init() })
    }

    /// osdep_get_name: pbsi_comm of PROC_PIDT_SHORTBSDINFO (up to 16 characters).
    pub fn name(pid: u32) -> Option<String> {
        let info: libc::proc_bsdshortinfo = pidinfo(pid, libc::PROC_PIDT_SHORTBSDINFO)?;
        c_str(&info.pbsi_comm).map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    /// osdep_get_cwd: the current directory of PROC_PIDVNODEPATHINFO.
    pub fn cwd(pid: u32) -> Option<String> {
        let info: libc::proc_vnodepathinfo = pidinfo(pid, libc::PROC_PIDVNODEPATHINFO)?;
        // (libc declares the MAXPATHLEN path as 32 rows of 32)
        c_str(info.pvi_cdir.vip_path.as_flattened()).map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    /// The process's executable (proc_pidpath).
    pub fn path(pid: u32) -> Option<Vec<u8>> {
        let mut buf = vec![0 as libc::c_char; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: buf holds PROC_PIDPATHINFO_MAXSIZE bytes
        let n = unsafe { libc::proc_pidpath(pid as libc::c_int, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if n <= 0 {
            return None;
        }
        c_str(&buf[..n as usize])
    }

    /// KERN_PROCARGS2: argc, the executable path, then the arguments and environment.
    pub fn procargs(pid: u32) -> Option<Vec<u8>> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
        let mut len: libc::size_t = 0;
        // SAFETY: a size query with a null buffer
        if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, std::ptr::null_mut(), &mut len, std::ptr::null_mut(), 0) } != 0 || len == 0 {
            return None;
        }
        let mut buf = vec![0u8; len];
        // SAFETY: buf holds len bytes
        if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) } != 0 {
            return None;
        }
        buf.truncate(len);
        Some(buf)
    }
}

/// A process snapshot indexed by parent. Parent PIDs outlive their processes and may
/// name a process that reused the PID, so a process only counts as a child of P when it
/// was not created before P (creation times come from `created`, read lazily; a time
/// that cannot be read never rules a child out). Platform independent so it can be
/// tested everywhere; the Windows code supplies the list and the times.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct ProcessTable {
    names: std::collections::HashMap<u32, String>,
    /// Children of each pid in snapshot order (a process naming itself as its parent is
    /// left out).
    children: std::collections::HashMap<u32, Vec<u32>>,
    created: Box<dyn Fn(u32) -> Option<u64>>,
    times: std::cell::RefCell<std::collections::HashMap<u32, Option<u64>>>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl ProcessTable {
    /// `procs` is (pid, parent pid, executable name).
    pub fn from_list(procs: Vec<(u32, u32, String)>, created: Box<dyn Fn(u32) -> Option<u64>>) -> ProcessTable {
        let mut names = std::collections::HashMap::with_capacity(procs.len());
        let mut children: std::collections::HashMap<u32, Vec<u32>> = std::collections::HashMap::new();
        for (pid, parent, name) in procs {
            if pid != parent {
                children.entry(parent).or_default().push(pid);
            }
            // a pid listed twice keeps its first name, as a linear search would
            names.entry(pid).or_insert(name);
        }
        ProcessTable { names, children, created, times: Default::default() }
    }

    fn time(&self, pid: u32) -> Option<u64> {
        *self.times.borrow_mut().entry(pid).or_insert_with(|| (self.created)(pid))
    }

    /// Descendants of `root` as (pid, depth), parents before their children, skipping
    /// (with their subtrees) those `skip(pid, name)` names. `root_time` is the root's
    /// creation time when known (a root that has exited is not in the snapshot); a live
    /// root whose time differs from it is another process on a reused PID and has no
    /// descendants here. Without any time for the root, an exited root has none either.
    pub fn descendants(&self, root: u32, root_time: Option<u64>, skip: &dyn Fn(u32, &str) -> bool) -> Vec<(u32, usize)> {
        let live = self.names.contains_key(&root);
        let now = if live { self.time(root) } else { None };
        let start = match (root_time, now) {
            (Some(r), Some(n)) if r != n => return Vec::new(),
            (r, n) => n.or(r),
        };
        if !live && start.is_none() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut stack = vec![(root, 0usize, start)];
        // A snapshot can contain cycles through reused PIDs even though a live process
        // tree cannot: visit each PID once.
        let mut visited = std::collections::HashSet::from([root]);
        while let Some((pid, depth, ptime)) = stack.pop() {
            for &child in self.children.get(&pid).map(Vec::as_slice).unwrap_or_default() {
                let name = self.names.get(&child).map(String::as_str).unwrap_or_default();
                if skip(child, name) {
                    continue;
                }
                let ctime = self.time(child);
                if matches!((ctime, ptime), (Some(c), Some(p)) if c < p) {
                    continue; // older than its "parent": that PID was reused
                }
                if !visited.insert(child) {
                    continue;
                }
                out.push((child, depth + 1));
                stack.push((child, depth + 1, ctime.or(ptime)));
            }
        }
        out
    }

    /// Executable name of the deepest descendant of `root` (the latest found among
    /// equally deep ones), ignoring console hosts; `root` itself when it has none.
    #[cfg(test)]
    pub fn deepest_descendant(&self, root: u32) -> Option<String> {
        self.deepest(root).map(|(_, name)| name)
    }

    /// [`deepest_descendant`](Self::deepest_descendant) with its PID.
    pub fn deepest(&self, root: u32) -> Option<(u32, String)> {
        let mut best = (0usize, root);
        let hosts = |_: u32, n: &str| n.eq_ignore_ascii_case("conhost.exe") || n.eq_ignore_ascii_case("openconsole.exe");
        for (pid, depth) in self.descendants(root, None, &hosts) {
            if depth >= best.0 {
                best = (depth, pid);
            }
        }
        self.names.get(&best.1).map(|n| (best.1, n.clone()))
    }

    /// Whether `pid` owns a console of its own: a console host (conhost.exe or
    /// OpenConsole.exe) is its child, created after it (Windows makes the host of a new
    /// console a child of the process that asked for it: `Start-Process ping`,
    /// `-WindowStyle Hidden`, `cmd /c start`). A process attached to its parent's console
    /// (`-NoNewWindow`, a plain command) has none.
    fn owns_console(&self, pid: u32) -> bool {
        let born = self.time(pid);
        self.children.get(&pid).map(Vec::as_slice).unwrap_or_default().iter().any(|&c| {
            let name = self.names.get(&c).map(String::as_str).unwrap_or_default();
            (name.eq_ignore_ascii_case("conhost.exe") || name.eq_ignore_ascii_case("openconsole.exe")) && !matches!((self.time(c), born), (Some(c), Some(b)) if c < b)
        })
    }

    /// The processes to end when the pane whose shell is `root` (created at `root_time`)
    /// is killed, children before their parents: the descendants still attached to the
    /// pane's console, which is what the SIGHUP to the pane's process group reaches on
    /// Unix. Left alone, with their subtrees, as setsid or nohup programs are: a process
    /// with a console of its own ([`Self::owns_console`]), a GUI program (`is_gui`), this
    /// server (`me`) and anything running the server's own image (`own_image`, a
    /// pwsh-tmux client or a server started from the pane, which is not the pane's to end).
    pub fn pane_victims(&self, root: u32, root_time: Option<u64>, me: u32, own_image: &str, is_gui: &dyn Fn(u32) -> bool) -> Vec<u32> {
        let skip = |pid: u32, name: &str| pid == me || (!own_image.is_empty() && name.eq_ignore_ascii_case(own_image)) || self.owns_console(pid) || is_gui(pid);
        let mut v: Vec<u32> = self.descendants(root, root_time, &skip).into_iter().map(|d| d.0).collect();
        v.reverse();
        v
    }
}

/// The Subsystem field of a PE image's optional header (IMAGE_SUBSYSTEM_WINDOWS_GUI is
/// 2, WINDOWS_CUI 3), read through the DOS header's e_lfanew; None for anything that is
/// not a readable PE32 or PE32+ image.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn pe_subsystem<R: std::io::Read + std::io::Seek>(r: &mut R) -> Option<u16> {
    use std::io::SeekFrom;
    let mut dos = [0u8; 64];
    r.read_exact(&mut dos).ok()?;
    if &dos[..2] != b"MZ" {
        return None;
    }
    let lfanew = u32::from_le_bytes(dos[60..64].try_into().ok()?);
    r.seek(SeekFrom::Start(u64::from(lfanew))).ok()?;
    // "PE\0\0", the 20-byte file header, then the optional header up to its Subsystem
    let mut nt = [0u8; 24 + 70];
    r.read_exact(&mut nt).ok()?;
    if &nt[..4] != b"PE\0\0" || !matches!(u16::from_le_bytes([nt[24], nt[25]]), 0x10b | 0x20b) {
        return None;
    }
    // Subsystem is at offset 68 of the optional header in both PE32 and PE32+
    Some(u16::from_le_bytes([nt[24 + 68], nt[24 + 69]]))
}

#[cfg(test)]
mod table_tests {
    use super::ProcessTable;
    use std::collections::HashMap;

    const NO_GUI: fn(u32) -> bool = |_| false;

    fn table(procs: &[(u32, u32, &str)], times: &[(u32, u64)]) -> ProcessTable {
        let times: HashMap<u32, u64> = times.iter().copied().collect();
        ProcessTable::from_list(procs.iter().map(|&(a, b, n)| (a, b, n.to_string())).collect(), Box::new(move |p| times.get(&p).copied()))
    }

    #[test]
    fn reused_parent_ids_cannot_cycle_descendant_traversal() {
        let t = table(&[(1, 3, "shell.exe"), (2, 1, "child.exe"), (3, 2, "leaf.exe")], &[]);
        assert_eq!(t.deepest_descendant(1).as_deref(), Some("leaf.exe"));
    }

    #[test]
    fn cycles_with_times_are_cut_where_a_child_is_older() {
        // 1 -> 2 -> 3 -> 1: pid 1 was reused (newest), so 3 (older) is not its child
        let t = table(&[(1, 3, "a"), (2, 1, "b"), (3, 2, "c")], &[(1, 300), (2, 310), (3, 320)]);
        assert_eq!(t.descendants(1, None, &|_, _| false), vec![(2, 1), (3, 2)]);
        let t = table(&[(1, 3, "a"), (2, 1, "b"), (3, 2, "c")], &[(1, 330), (2, 310), (3, 320)]);
        assert!(t.descendants(1, None, &|_, _| false).is_empty());
    }

    #[test]
    fn ignores_console_hosts_and_keeps_leaf_commands() {
        let t = table(&[(1, 1, "shell.exe"), (2, 1, "conhost.exe"), (3, 1, "child.exe"), (4, 3, "tool.exe")], &[]);
        assert_eq!(t.deepest_descendant(1).as_deref(), Some("tool.exe"));
        assert_eq!(t.deepest_descendant(99), None);
    }

    #[test]
    fn one_table_answers_many_panes() {
        let t = table(
            &[(10, 1, "pwsh.exe"), (11, 10, "OpenConsole.exe"), (12, 10, "vim.exe"), (20, 1, "pwsh.exe"), (21, 20, "node.exe"), (22, 21, "esbuild.exe"), (23, 20, "git.exe"), (30, 1, "pwsh.exe")],
            &[],
        );
        assert_eq!(t.deepest_descendant(10).as_deref(), Some("vim.exe"));
        assert_eq!(t.deepest_descendant(20).as_deref(), Some("esbuild.exe"));
        assert_eq!(t.deepest_descendant(30).as_deref(), Some("pwsh.exe"));
        // a shell with nothing under it is its own deepest: told from one running a shell
        // of the same name by its PID
        assert_eq!(t.deepest(30), Some((30, "pwsh.exe".to_string())));
        let nested = table(&[(30, 1, "pwsh.exe"), (31, 30, "OpenConsole.exe"), (32, 30, "pwsh.exe")], &[]);
        assert_eq!(nested.deepest(30), Some((32, "pwsh.exe".to_string())));
    }

    #[test]
    fn an_orphan_of_a_reused_parent_pid_is_not_a_descendant() {
        // ping (started 100) was a child of pid 50, which died; pid 50 is now a powershell
        // started at 500, and the pane's own shell is 7 (started 90) with child 8 (95)
        let t = table(&[(7, 1, "pwsh.exe"), (8, 7, "ping.exe"), (50, 1, "pwsh.exe"), (51, 50, "ping.exe")], &[(7, 90), (8, 95), (50, 500), (51, 100)]);
        assert_eq!(t.deepest_descendant(50).as_deref(), Some("pwsh.exe"));
        assert_eq!(t.deepest_descendant(7).as_deref(), Some("ping.exe"));
    }

    #[test]
    fn deep_chains_and_missing_times() {
        let procs: Vec<(u32, u32, String)> = (1..=200u32).map(|i| (i, i.saturating_sub(1).max(1), format!("p{i}.exe"))).collect();
        let t = ProcessTable::from_list(procs, Box::new(|p| (p % 2 == 0).then_some(p as u64))); // odd pids: no time
        assert_eq!(t.deepest_descendant(1).as_deref(), Some("p200.exe"));
        assert_eq!(t.descendants(1, None, &|_, _| false).len(), 199);
    }

    #[test]
    fn victims_are_the_panes_descendants_children_first() {
        let t = table(&[(1, 0, "server.exe"), (7, 1, "pwsh.exe"), (8, 7, "ping.exe"), (9, 8, "x.exe"), (10, 7, "pwsh-tmux.exe"), (11, 10, "y.exe"), (12, 1, "other.exe")], &[]);
        assert_eq!(t.pane_victims(7, None, 1, "pwsh-tmux.exe", &NO_GUI), vec![9, 8]);
        // the server itself is never a victim, nor what hangs below it
        assert_eq!(t.pane_victims(7, None, 8, "pwsh-tmux.exe", &NO_GUI), Vec::<u32>::new());
        assert_eq!(t.pane_victims(7, None, 8, "", &NO_GUI), vec![11, 10]);
    }

    #[test]
    fn an_exited_shell_keeps_its_orphans_only_with_its_time_and_not_on_a_reused_pid() {
        let procs = &[(8, 7, "ping.exe"), (20, 7, "old.exe")];
        // shell 7 is gone: the recorded time identifies its children
        let t = table(procs, &[(8, 95), (20, 10)]);
        assert_eq!(t.pane_victims(7, Some(90), 1, "", &NO_GUI), vec![8]);
        assert!(t.pane_victims(7, None, 1, "", &NO_GUI).is_empty());
        // pid 7 now lives again with another start time: not ours
        let t = table(&[(7, 1, "pwsh.exe"), (8, 7, "ping.exe")], &[(7, 500), (8, 95)]);
        assert!(t.pane_victims(7, Some(90), 1, "", &NO_GUI).is_empty());
        // the same process: its tree
        assert_eq!(t.pane_victims(7, Some(500), 1, "", &NO_GUI), Vec::<u32>::new());
    }

    #[test]
    fn programs_with_their_own_console_are_left_with_their_subtree() {
        // pane shell 7; 8 is ping attached to the pane's console (child 40); 20
        // (Start-Process ping) has its own conhost 21 and a child 22; 30 (cmd /c start)
        // has OpenConsole 31 and a child 32
        let t = table(
            &[(7, 1, "pwsh.exe"), (8, 7, "ping.exe"), (20, 7, "ping.exe"), (21, 20, "conhost.exe"), (22, 20, "x.exe"), (30, 7, "cmd.exe"), (31, 30, "OpenConsole.exe"), (32, 30, "y.exe"), (40, 8, "z.exe")],
            &[(7, 10), (8, 20), (20, 30), (21, 31), (22, 32), (30, 40), (31, 41), (32, 42), (40, 50)],
        );
        assert_eq!(t.pane_victims(7, Some(10), 1, "", &NO_GUI), vec![40, 8]);
    }

    #[test]
    fn a_console_host_older_than_its_parent_is_a_reused_pid() {
        // conhost 21 names parent 20 but started before 20: 20 reused a pid, and shares the pane's console
        let t = table(&[(7, 1, "pwsh.exe"), (20, 7, "ping.exe"), (21, 20, "conhost.exe")], &[(7, 10), (20, 300), (21, 100)]);
        assert_eq!(t.pane_victims(7, Some(10), 1, "", &NO_GUI), vec![20]);
        // a host whose time cannot be read counts
        let t = table(&[(7, 1, "pwsh.exe"), (20, 7, "ping.exe"), (21, 20, "conhost.exe")], &[(7, 10), (20, 300)]);
        assert!(t.pane_victims(7, Some(10), 1, "", &NO_GUI).is_empty());
    }

    #[test]
    fn gui_programs_and_their_subtrees_are_left_alone() {
        let t = table(&[(7, 1, "pwsh.exe"), (8, 7, "notepad.exe"), (9, 8, "helper.exe"), (10, 7, "ping.exe")], &[]);
        let gui = |p: u32| p == 8;
        assert_eq!(t.pane_victims(7, None, 1, "", &gui), vec![10]);
    }

    #[test]
    fn a_no_new_window_child_is_ended() {
        // Start-Process -NoNewWindow ping: in the pane's console, no host of its own
        let t = table(&[(7, 1, "pwsh.exe"), (8, 7, "ping.exe"), (3, 1, "conhost.exe"), (4, 1, "OpenConsole.exe")], &[]);
        assert_eq!(t.pane_victims(7, None, 1, "", &NO_GUI), vec![8]);
    }

    #[test]
    fn an_orphan_of_a_dead_shell_is_ended_unless_it_has_its_own_console() {
        let t = table(&[(8, 7, "ping.exe"), (20, 7, "ping.exe"), (21, 20, "conhost.exe")], &[(8, 95), (20, 96), (21, 97)]);
        assert_eq!(t.pane_victims(7, Some(90), 1, "", &NO_GUI), vec![8]);
        // pid 7 reused by a newer process: its children are not the pane's
        let t = table(&[(7, 1, "pwsh.exe"), (8, 7, "ping.exe")], &[(7, 500), (8, 600)]);
        assert!(t.pane_victims(7, Some(90), 1, "", &NO_GUI).is_empty());
    }

    fn pe(magic: u16, subsystem: u16, lfanew: u32) -> Vec<u8> {
        let mut b = vec![0u8; lfanew as usize + 24 + 96];
        b[..2].copy_from_slice(b"MZ");
        b[60..64].copy_from_slice(&lfanew.to_le_bytes());
        let nt = lfanew as usize;
        b[nt..nt + 4].copy_from_slice(b"PE\0\0");
        b[nt + 24..nt + 26].copy_from_slice(&magic.to_le_bytes());
        b[nt + 24 + 68..nt + 24 + 70].copy_from_slice(&subsystem.to_le_bytes());
        b
    }

    #[test]
    fn the_subsystem_is_read_from_the_pe_header() {
        use super::pe_subsystem;
        use std::io::Cursor;
        assert_eq!(pe_subsystem(&mut Cursor::new(pe(0x10b, 2, 0x80))), Some(2));
        assert_eq!(pe_subsystem(&mut Cursor::new(pe(0x20b, 3, 0x100))), Some(3));
        // truncated, not MZ, not PE, unknown optional header magic, empty
        assert_eq!(pe_subsystem(&mut Cursor::new(pe(0x20b, 3, 0x100)[..0x100 + 40].to_vec())), None);
        let mut b = pe(0x20b, 2, 0x80);
        b[0] = b'X';
        assert_eq!(pe_subsystem(&mut Cursor::new(b)), None);
        let mut b = pe(0x20b, 2, 0x80);
        b[0x80] = b'Q';
        assert_eq!(pe_subsystem(&mut Cursor::new(b)), None);
        assert_eq!(pe_subsystem(&mut Cursor::new(pe(0x107, 2, 0x80))), None);
        assert_eq!(pe_subsystem(&mut Cursor::new(Vec::<u8>::new())), None);
        // e_lfanew past the end
        assert_eq!(pe_subsystem(&mut Cursor::new(pe(0x20b, 2, 0x80)[..64].to_vec())), None);
    }
}

#[cfg(windows)]
pub mod win {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };

    /// (pid, parent pid, executable name) of every process.
    pub(crate) fn processes() -> Vec<(u32, u32, String)> {
        let mut out = Vec::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return out;
            }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut e);
            while ok != 0 {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                out.push((e.th32ProcessID, e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..len])));
                ok = Process32NextW(snap, &mut e);
            }
            CloseHandle(snap);
        }
        out
    }

    /// `bytes` in code page `cp` (MultiByteToWideChar), or None when it cannot be read.
    pub fn code_page_text(bytes: &[u8], cp: u32) -> Option<String> {
        use windows_sys::Win32::Globalization::MultiByteToWideChar;
        if bytes.is_empty() {
            return Some(String::new());
        }
        let len = i32::try_from(bytes.len()).ok()?;
        let n = unsafe { MultiByteToWideChar(cp, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
        if n <= 0 {
            return None;
        }
        let mut wide = vec![0u16; n as usize];
        let n = unsafe { MultiByteToWideChar(cp, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), n) };
        (n > 0).then(|| String::from_utf16_lossy(&wide[..n as usize]))
    }

    /// Whether this process is in the console it made for jobs ([`super::job_command`]),
    /// making it the first time: a console without a window, whose input and output
    /// code pages are set to UTF-8 (65001) each time this is asked, as a job may have
    /// changed them (they are the console's, which the jobs share). Only a process that
    /// has no console makes one: the server, which the client starts with
    /// DETACHED_PROCESS. One that has a console (a test run in a terminal, a server
    /// started by hand) leaves it as it is, and its jobs get consoles of their own.
    /// False too when the console can no longer be used, so that jobs still get a
    /// console without a window.
    pub fn jobs_console() -> bool {
        use windows_sys::Win32::Globalization::CP_UTF8;
        use windows_sys::Win32::System::Console::{SetConsoleCP, SetConsoleOutputCP};
        static MADE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *MADE.get_or_init(make_jobs_console) && unsafe { SetConsoleCP(CP_UTF8) != 0 && SetConsoleOutputCP(CP_UTF8) != 0 }
    }

    /// A console without a window for this process, which has none. AllocConsole would
    /// show a window (or open a terminal, where one is the default), so a console program
    /// is started with CREATE_NO_WINDOW, which gives it a console without one, and this
    /// process attaches to that console, which stays while a process is in it. The program
    /// is cmd.exe's `pause`, which waits on its standard input (a pipe) and is ended once
    /// this process is attached; its console is made as it starts, after it is created,
    /// so attaching is retried (for up to five seconds).
    fn make_jobs_console() -> bool {
        use std::os::windows::process::CommandExt;
        use std::process::Stdio;
        use windows_sys::Win32::System::Console::{AttachConsole, GetConsoleCP, SetConsoleCtrlHandler};
        if unsafe { GetConsoleCP() } != 0 {
            return false;
        }
        // the system's cmd.exe (ComSpec may name another shell)
        let cmd = std::env::var_os("SystemRoot").map(|r| std::path::Path::new(&r).join("System32").join("cmd.exe")).filter(|p| p.is_file());
        let mut c = std::process::Command::new(cmd.unwrap_or_else(|| "cmd.exe".into()));
        c.args(["/d", "/c", "pause"]).creation_flags(super::CREATE_NO_WINDOW);
        c.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
        let Ok(mut helper) = c.spawn() else { return false };
        let pid = helper.id();
        let stdin = helper.stdin.take();
        let attached = super::retry(
            500,
            std::time::Duration::from_millis(10),
            || unsafe { AttachConsole(pid) } != 0,
            || helper.try_wait().map_or(true, |s| s.is_some()),
        );
        drop(stdin);
        let _ = helper.kill();
        let _ = helper.wait();
        if attached {
            unsafe { SetConsoleCtrlHandler(Some(goes_on), 1) };
        }
        attached
    }

    /// The jobs' console handler: control events in that console, such as Ctrl+C and
    /// Ctrl+Break a job sends to all of it (GenerateConsoleCtrlEvent with group 0), or a
    /// logoff, reach this process too, which goes on ([`super::survives_ctrl_event`]).
    /// (Not SetConsoleCtrlHandler(NULL, TRUE), which the panes would inherit, and which
    /// covers only Ctrl+C.)
    unsafe extern "system" fn goes_on(kind: u32) -> windows_sys::core::BOOL {
        super::survives_ctrl_event(kind) as windows_sys::core::BOOL
    }

    /// Pids of direct children of `parent` with the given executable name.
    pub fn children_named(parent: u32, name: &str) -> Vec<u32> {
        processes().into_iter().filter(|p| p.1 == parent && p.2.eq_ignore_ascii_case(name)).map(|p| p.0).collect()
    }

    pub fn terminate(pid: u32) {
        use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !h.is_null() {
                TerminateProcess(h, 1);
                CloseHandle(h);
            }
        }
    }

    /// Creation time (FILETIME ticks) of a process, None when it cannot be opened
    /// (exited, or a protected process).
    pub fn created(pid: u32) -> Option<u64> {
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return None;
            }
            let t = created_of(h);
            CloseHandle(h);
            t
        }
    }

    /// Whether the process runs a GUI-subsystem image (read from the PE header of its
    /// file); false when the image cannot be found or read, so it counts as a console
    /// program.
    pub fn is_gui(pid: u32) -> bool {
        use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
        const IMAGE_SUBSYSTEM_WINDOWS_GUI: u16 = 2;
        let path = unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return false;
            }
            let mut buf = vec![0u16; 32768];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(h);
            if ok == 0 {
                return false;
            }
            std::ffi::OsString::from_wide(&buf[..len as usize])
        };
        std::fs::File::open(path).ok().and_then(|mut f| super::pe_subsystem(&mut f)) == Some(IMAGE_SUBSYSTEM_WINDOWS_GUI)
    }

    /// Ends `pid` only while it is still the process created at `created` (FILETIME
    /// ticks): the check and the termination use one handle, so a reused PID is safe.
    pub fn terminate_created(pid: u32, created: u64) {
        use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE};
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return;
            }
            if created_of(h) == Some(created) {
                TerminateProcess(h, 1);
            }
            CloseHandle(h);
        }
    }

    unsafe fn created_of(h: windows_sys::Win32::Foundation::HANDLE) -> Option<u64> {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::GetProcessTimes;
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut c, mut x, mut k, mut u) = (zero, zero, zero, zero);
        (unsafe { GetProcessTimes(h, &mut c, &mut x, &mut k, &mut u) } != 0).then(|| ((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64)
    }

    /// One snapshot of every process; creation times are read only for the processes a
    /// lookup visits.
    pub fn snapshot() -> super::ProcessTable {
        super::ProcessTable::from_list(processes(), Box::new(created))
    }
}

// (Linux and macOS: the process's program, arguments and name are read from /proc or
// libproc)
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;

    #[test]
    fn a_process_that_has_not_exec_yet_has_no_program() {
        // this process stands for the server: its own image is what a pane's process
        // runs between fork and exec
        assert!(exec_pending(std::process::id()));
        // a child forked but not exec'd has the forking thread's name, not a program
        let child = unsafe { libc::fork() };
        assert!(child >= 0);
        if child == 0 {
            loop {
                unsafe { libc::pause() };
            }
        }
        let forked = pane_programs(&[(Some(child as u32), None)]);
        unsafe {
            libc::kill(child, libc::SIGKILL);
            libc::waitpid(child, std::ptr::null_mut(), 0);
        }
        assert_eq!(forked, vec![(None, None)]);
        // a spawned program: nothing (spawn may return while exec is still going on), then
        // the program it runs, never the name it had before exec
        let mut sleep = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let start = std::time::Instant::now();
        let mut seen = Vec::new();
        while start.elapsed() < std::time::Duration::from_secs(5) {
            let name = pane_programs(&[(Some(sleep.id()), None)]).remove(0).0;
            seen.push(name.clone());
            if name.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let _ = sleep.kill();
        let _ = sleep.wait();
        assert!(seen.iter().all(|n| n.is_none() || n.as_deref() == Some("sleep")), "{seen:?}");
        assert_eq!(seen.last(), Some(&Some("sleep".to_string())));
    }
}

#[cfg(test)]
mod shell_tests {
    use super::*;

    /// What cmd.exe runs for its command line `line` after `/s /c `: it takes off the
    /// first character when it is a quote, and the last quote.
    fn cmd_runs(line: &str) -> String {
        let rest = line.strip_prefix("/s /c ").expect("/s /c");
        let rest = rest.strip_prefix('"').expect("a quote first");
        let last = rest.rfind('"').expect("a last quote");
        format!("{}{}", &rest[..last], &rest[last + 1..])
    }

    #[test]
    fn cmd_gets_its_command_line_as_it_is() {
        for command in ["echo \"%%%\" & pause", "\"C:\\Program Files\\x.exe\" \"a b\"", "echo \\\"x\\\" \"", "echo a", "", "echo \u{201c}q\u{201d} \u{2018}r\u{2019}"] {
            let run = via_shell_on("cmd.exe", command, true);
            assert_eq!(run.argv, vec!["cmd.exe".to_string()]);
            let raw = run.raw.expect("cmd.exe gets a raw command line");
            assert_eq!(raw, format!("/s /c \"{command}\""));
            assert_eq!(cmd_runs(&raw), command, "{raw}");
        }
        // any spelling of cmd.exe; not on Unix, where there is no cmd.exe to read it
        assert!(via_shell_on("C:\\Windows\\System32\\CMD.EXE", "x", true).raw.is_some());
        assert_eq!(via_shell_on("cmd", "echo \"a\"", false), ShellCommand::words(vec!["cmd".into(), "/c".into(), "echo \"a\"".into()]));
        // PowerShell and the others take words, which CommandLineToArgvW gives back
        assert_eq!(via_shell_on("powershell.exe", "echo \"a\"", true), ShellCommand::words(vec!["powershell.exe".into(), "-NoLogo".into(), "-Command".into(), "echo \"a\"".into()]));
        assert_eq!(via_shell_on("C:\\Program Files\\Git\\bin\\bash.exe", "echo \"a\"", true).raw, None);
    }

    #[test]
    fn windows_powershell_jobs_pipe_without_a_byte_order_mark() {
        for ps in ["powershell.exe", "powershell", "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe", "POWERSHELL.EXE"] {
            assert_eq!(job_script(ps, "echo x | findstr x", true), format!("{PS51_JOB_PRELUDE}\necho x | findstr x"), "{ps}");
            assert_eq!(job_script(ps, "echo x", false), "echo x", "{ps}: not in the jobs' console");
        }
        for other in ["pwsh.exe", "C:\\Program Files\\PowerShell\\7\\pwsh.exe", "cmd.exe", "/bin/sh", "powershell-preview.exe"] {
            assert_eq!(job_script(other, "echo x", true), "echo x", "{other}");
        }
        // a first statement that must come first keeps its place
        for first in [
            "using namespace System.Text; [UTF8Encoding]::new($false)",
            "  USING module x",
            "# a\n<# b\n #>\n#requires -Version 5\nusing namespace X",
            "param($a) $a",
            "Param ($a)",
            "param\n($a)",
        ] {
            assert_eq!(job_script("powershell.exe", first, true), first, "{first:?}");
        }
        for not_first in ["usingx", "Using-Thing", "parameters", "param", "echo using namespace X", "<# open", "'using x'"] {
            assert_eq!(job_script("powershell.exe", not_first, true), format!("{PS51_JOB_PRELUDE}\n{not_first}"), "{not_first:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_cmd_runs_its_command_as_written() {
        let out = via_shell("cmd.exe", "echo \"%%%\" & echo \"a b\"").command().stdin(std::process::Stdio::null()).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).replace(' ', ""), "\"%%%\"\r\n\"ab\"\r\n");
        let out = via_shell("cmd.exe", "\"cmd.exe\" /c echo \"x\"").command().stdin(std::process::Stdio::null()).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "\"x\"\r\n");
    }

    #[test]
    fn jobs_never_get_a_console_window() {
        // in the jobs' console a job shares it; else it gets one of its own without a window
        assert_eq!(job_creation_flags(true), 0);
        assert_eq!(job_creation_flags(false), CREATE_NO_WINDOW);
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
        #[cfg(windows)]
        assert_eq!(CREATE_NO_WINDOW, windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }

    #[test]
    fn the_server_survives_its_jobs_consoles_events_but_its_closing() {
        let [c, brk, close, logoff, shutdown] = CTRL_EVENTS;
        assert!(survives_ctrl_event(c) && survives_ctrl_event(brk));
        assert!(survives_ctrl_event(logoff) && survives_ctrl_event(shutdown));
        assert!(!survives_ctrl_event(close));
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Console as w;
            assert_eq!(CTRL_EVENTS, [w::CTRL_C_EVENT, w::CTRL_BREAK_EVENT, w::CTRL_CLOSE_EVENT, w::CTRL_LOGOFF_EVENT, w::CTRL_SHUTDOWN_EVENT]);
        }
    }

    #[test]
    fn retry_stops_at_success_or_when_nothing_is_left_to_wait_for() {
        let pause = std::time::Duration::from_millis(1);
        // succeeds on the third attempt
        let mut n = 0;
        assert!(retry(5, pause, || { n += 1; n == 3 }, || false));
        assert_eq!(n, 3);
        // never: every attempt is made
        let mut n = 0;
        assert!(!retry(4, pause, || { n += 1; false }, || false));
        assert_eq!(n, 4);
        // gone after the second attempt: one more try, then no more
        let (mut n, mut checks) = (0, 0);
        assert!(!retry(100, pause, || { n += 1; false }, || { checks += 1; checks == 2 }));
        assert_eq!(n, 3);
        // what was waited for came just before it went
        let mut n = 0;
        assert!(retry(100, pause, || { n += 1; n == 2 }, || true));
        assert_eq!(n, 2);
        assert!(!retry(0, pause, || true, || false));
    }

    /// Runs `command` as the server runs a job: standard input NUL (or a pipe given
    /// `input`), output a pipe, errors NUL (a pipe with `stderr`, as for run-shell -E). Its
    /// exit status and output, read as the server reads it; None when it has not ended
    /// within 30 seconds (it is then ended).
    #[cfg(windows)]
    fn job(command: &str, input: Option<&str>, stderr: bool) -> Option<(Option<i32>, String)> {
        use std::io::{Read, Write};
        use std::process::Stdio;
        let mut c = job_command(command);
        c.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
        c.stdout(Stdio::piped()).stderr(if stderr { Stdio::piped() } else { Stdio::null() });
        let mut child = c.spawn().expect("start the job");
        if let (Some(text), Some(mut si)) = (input, child.stdin.take()) {
            si.write_all(text.as_bytes()).unwrap();
        }
        let read = |r: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut v = Vec::new();
                if let Some(mut r) = r {
                    let _ = r.read_to_end(&mut v);
                }
                v
            })
        };
        let out = read(child.stdout.take().map(|o| Box::new(o) as Box<dyn Read + Send>));
        let err = read(child.stderr.take().map(|e| Box::new(e) as Box<dyn Read + Send>));
        let start = std::time::Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait().unwrap() {
                break s;
            }
            if start.elapsed() > std::time::Duration::from_secs(30) {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let mut bytes = out.join().unwrap();
        bytes.extend(err.join().unwrap());
        Some((status.code(), job_text(&bytes)))
    }

    /// The executable name of a job's process while it runs: the shell's, not pwsh-tmux's.
    #[cfg(windows)]
    fn job_process_name() -> Option<String> {
        use std::process::Stdio;
        let mut c = job_command("Start-Sleep 10");
        let mut child = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("start the job");
        let name = win::processes().into_iter().find(|p| p.0 == child.id()).map(|p| p.2);
        let _ = child.kill();
        let _ = child.wait();
        name
    }

    /// Sets [`detached_job_checks`]'s case.
    #[cfg(windows)]
    const DETACHED_CASE: &str = "PWSH_TMUX_TEST_DETACHED_CASE";

    /// Runs `case` of [`detached_job_checks`] with `shell` as the jobs' shell in a copy of
    /// this test binary started as the client starts the server, with DETACHED_PROCESS,
    /// so without a console: it makes the jobs' console, as the server does.
    #[cfg(windows)]
    fn detached(case: &str, shell: &str) {
        use std::os::windows::process::CommandExt;
        let path = module_path!().split_once("::").map_or(module_path!(), |(_, rest)| rest);
        let name = format!("{path}::detached_job_checks");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([name.as_str(), "--exact", "--nocapture", "--test-threads=1"])
            .env(DETACHED_CASE, case)
            .env("PWSH_TMUX_SHELL", shell)
            .creation_flags(windows_sys::Win32::System::Threading::DETACHED_PROCESS)
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run this test binary without a console");
        let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && text.contains(" 1 passed"), "{case} with {shell}:\n{text}");
    }

    /// The PowerShells installed: Windows PowerShell, and PowerShell 7 when it is there.
    #[cfg(windows)]
    fn powershells() -> Vec<&'static str> {
        let mut v = vec!["powershell.exe"];
        if which("pwsh.exe").is_some() {
            v.push("pwsh.exe");
        }
        v
    }

    /// The checks [`detached`] runs, each in a process without a console (run by itself,
    /// without a case, it checks nothing).
    #[cfg(windows)]
    #[test]
    fn detached_job_checks() {
        use windows_sys::Win32::System::Console::{GetConsoleCP, GetConsoleOutputCP};
        let Ok(case) = std::env::var(DETACHED_CASE) else { return };
        assert_eq!(unsafe { GetConsoleCP() }, 0, "started without a console");
        assert!(win::jobs_console(), "the jobs' console is made");
        assert_eq!(unsafe { (GetConsoleCP(), GetConsoleOutputCP()) }, (65001, 65001));
        let shell = default_shell();
        let pwsh7 = program_name(&shell).eq_ignore_ascii_case("pwsh");
        // Hangul, é and curly double quotes: none of them are in every console code page
        // (é and the quotes are not in 949, Hangul is not in 437)
        let text = "\u{d55c}\u{ae00} \u{e9} \u{201c}q\u{201d}";
        let run = |command: &str| job(command, None, false).unwrap_or_else(|| panic!("{shell}: {command:?} did not end"));
        match case.as_str() {
            "utf8" => {
                // (the user's profile runs first and may print something)
                let (code, out) = run(&format!("echo '{text}'"));
                assert_eq!(code, Some(0));
                assert!(out.ends_with(&format!("{text}\r\n")), "{shell}: {out:?}");
                // the console code page it and its programs start with
                assert!(run("chcp").1.contains("65001"), "{shell}");
                let out = run("[Console]::InputEncoding.CodePage; [Console]::OutputEncoding.CodePage").1;
                assert!(out.ends_with("65001\r\n65001\r\n"), "{shell}: {out:?}");
                // (PowerShell's “ ” are quotes: a program it runs is given Hangul and é)
                let words = "\u{d55c}\u{ae00}\u{e9}";
                assert!(run(&format!("cmd.exe /d /c echo {words}")).1.ends_with(&format!("{words}\r\n")), "{shell}: a program it runs");
                // what it reads (copy-pipe, pipe-pane)
                let (_, out) = job("$input | ForEach-Object { 'got ' + $_ }", Some(&format!("{text}\n")), false).expect("ends");
                assert!(out.contains(&format!("got {text}")), "{shell}, its input: {out:?}");
                // the command as written: a command that must come first still can
                let out = run("using namespace System.Text; [UTF8Encoding]::new($false).GetType().Name").1;
                assert!(out.trim_end().ends_with("UTF8Encoding"), "{shell}: {out:?}");
                assert_eq!(run("exit 7").0, Some(7));
            }
            "cmd" => {
                assert_eq!(run(&format!("echo {text}")).1, format!("{text}\r\n"));
                assert_eq!(run("echo \"%%%\" & echo \"a b\"").1.replace(' ', ""), "\"%%%\"\r\n\"ab\"\r\n");
                assert_eq!(run("\"cmd.exe\" /c echo \"x\"").1, "\"x\"\r\n");
                assert!(run("chcp").1.contains("65001"));
                assert_eq!(run("exit /b 3").0, Some(3));
            }
            // Git Bash: its output and input as they are, its command as written
            "bash" => {
                let (code, out) = run(&format!("echo '{text}' \"%%%\" \\\""));
                assert_eq!((code, out.as_str()), (Some(0), format!("{text} %%% \"\n").as_str()));
                let (_, out) = job("cat", Some(&format!("{text}\n")), false).expect("ends");
                assert_eq!(out, format!("{text}\n"));
                assert_eq!(run("exit 5").0, Some(5));
            }
            // a): the job's process is the shell, started by the server itself
            "pid" => {
                let name = job_process_name();
                let want = std::path::Path::new(&shell).file_name().unwrap().to_string_lossy().into_owned();
                assert!(name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(&want)), "{name:?}, not {want}");
                assert_eq!(run("echo SECURITY_PROOF").1.trim_end().lines().last(), Some("SECURITY_PROOF"));
            }
            // b): what a job starts neither keeps its shell from ending nor ends with it
            "start" => {
                let file = std::env::temp_dir().join(format!("pwsh-tmux-started-{}-{}", std::process::id(), program_name(&shell)));
                let _ = std::fs::remove_file(&file);
                let command = format!(
                    "Start-Process -WindowStyle Hidden -FilePath $env:ComSpec -ArgumentList '/d /c ping -n 3 127.0.0.1 >nul & echo done>\"{}\"'; 'started'",
                    file.display()
                );
                let (code, out) = job(&command, None, false).unwrap_or_else(|| panic!("{shell}: the shell did not end after Start-Process"));
                assert_eq!(code, Some(0), "{shell}: {out:?}");
                assert!(out.contains("started"), "{shell}: {out:?}");
                let start = std::time::Instant::now();
                while !file.exists() && start.elapsed() < std::time::Duration::from_secs(20) {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                assert!(file.exists(), "{shell}: what Start-Process started went on after the shell ended");
                let _ = std::fs::remove_file(&file);
            }
            // c): a failed command's error shows with run-shell -E; without it the error
            // output is NUL, as tmux discards a job's, and whether the error shows then is
            // up to the shell (not checked), but the status is the same
            "error" => {
                let (code, shown) = job("Get-PwshTmuxNoSuchCommand", None, true).expect("ends");
                assert_eq!(code, Some(1), "{shell}: {shown:?}");
                assert!(shown.contains("Get-PwshTmuxNoSuchCommand"), "{shell}, -E: {shown:?}");
                let (code, out) = run("Get-PwshTmuxNoSuchCommand");
                assert_eq!(code, Some(1), "{shell}: {out:?}");
            }
            // d): a program the shell pipes to gets $OutputEncoding (ASCII in Windows
            // PowerShell 5.1, as in a pane; UTF-8 in 7), and reads NUL as the job's input
            "findstr" => {
                // $OutputEncoding is set here, as the shell has it without a profile: a profile
                // runs first and often sets it, to [Text.Encoding]::UTF8, whose mark findstr then
                // reads as part of the line (and finds no x in it, status 1), as it would in a pane
                let encoding = if pwsh7 { "New-Object System.Text.UTF8Encoding $false" } else { "New-Object System.Text.ASCIIEncoding" };
                let (code, out) = run(&format!("$OutputEncoding = {encoding}; echo 'x{text}' | findstr x"));
                assert_eq!(code, Some(0), "{shell}: {out:?}");
                let want = if pwsh7 { format!("x{text}") } else { "x??".to_string() };
                assert!(out.contains(&want), "{shell}: {out:?}");
                let (code, out) = run("findstr x");
                assert_eq!(code, Some(1), "{shell}: findstr on the job's input (NUL): {out:?}");
            }
            other => panic!("no case {other}"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_jobs_print_and_read_utf8_in_the_jobs_console() {
        for ps in powershells() {
            detached("utf8", ps);
        }
        detached("cmd", "cmd.exe");
        let bash = std::path::Path::new("C:\\Program Files\\Git\\bin\\bash.exe");
        if bash.is_file() {
            detached("bash", &bash.to_string_lossy());
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_a_job_is_its_shell() {
        // here, in a test run's console (left as it is), and as the server runs jobs
        let shell = default_shell();
        let want = std::path::Path::new(&shell).file_name().unwrap().to_string_lossy().into_owned();
        let name = job_process_name();
        assert!(name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(&want)), "{name:?}, not {want}");
        for ps in powershells() {
            detached("pid", ps);
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_what_a_job_starts_goes_on_without_holding_it() {
        for ps in powershells() {
            detached("start", ps);
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_a_failed_powershell_command_shows_its_error() {
        for ps in powershells() {
            detached("error", ps);
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_programs_a_job_pipes_to_get_its_output_encoding() {
        for ps in powershells() {
            detached("findstr", ps);
        }
    }

    #[test]
    fn job_output_lines_that_are_not_utf8_are_read_in_the_code_page() {
        // a stand-in for the console code page: Latin-1
        let latin1 = |b: &[u8]| Some(b.iter().map(|&c| c as char).collect::<String>());
        let bytes = [b"utf-8 \xc3\xa9\r\n".as_slice(), b"latin-1 \xe9\r\n", b"\xed\x95\x9c\n", b"last \xe9"].concat();
        assert_eq!(decode_lines(&bytes, latin1), "utf-8 \u{e9}\r\nlatin-1 \u{e9}\r\n\u{d55c}\nlast \u{e9}");
        // what the code page cannot read either is U+FFFD
        assert_eq!(decode_lines(b"a\xff\nb", |_| None), "a\u{fffd}\nb");
        assert_eq!(decode_lines(b"", latin1), "");
        #[cfg(not(windows))]
        assert_eq!(job_text(b"x\xe9\n"), "x\u{fffd}\n");
    }

    #[cfg(windows)]
    #[test]
    fn windows_code_pages_are_read() {
        assert_eq!(win::code_page_text(b"\xc7\xd1\xb1\xdb", 949).as_deref(), Some("\u{d55c}\u{ae00}"));
        assert_eq!(win::code_page_text(b"\x82", 437).as_deref(), Some("\u{e9}"));
        assert_eq!(win::code_page_text(b"", 949).as_deref(), Some(""));
    }
}

#[cfg(all(test, unix))]
mod unix_tests {
    #[test]
    fn a_pane_path_the_foreground_group_hides_is_its_session_leaders() {
        // a group whose directory cannot be read (here: one that does not exist) gives
        // that of the pane's own process, as osdep_get_cwd falls back to (TIOCGSID)
        let mut child = std::process::Command::new("sleep").arg("30").current_dir("/").spawn().unwrap();
        let pid = child.id();
        // (its exec may not have finished as spawn returns: see exec_pending)
        let start = std::time::Instant::now();
        while super::pane_path(Some(pid), None).is_none() && start.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let found = (super::pane_path(Some(pid), None), super::pane_path(Some(pid), Some(i32::MAX)), super::pane_path(None, Some(i32::MAX)));
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(found, (Some("/".into()), Some("/".into()), None));
    }

    #[test]
    fn a_zombie_foreground_leaders_pane_path_is_its_session_leaders() {
        // a zombie's command line is empty, as during exec: its directory cannot be read,
        // so that of the session leader is (osdep_get_cwd's TIOCGSID fallback). Until it
        // has exited the group's own directory (the test's) is found.
        let mut leader = std::process::Command::new("sleep").arg("30").current_dir("/").spawn().unwrap();
        let mut zombie = std::process::Command::new("true").current_dir(env!("CARGO_MANIFEST_DIR")).spawn().unwrap();
        let (sid, pgrp) = (leader.id(), zombie.id() as i32);
        let start = std::time::Instant::now();
        let mut found = None;
        while found.as_deref() != Some("/") && start.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(5));
            found = super::pane_path(Some(sid), Some(pgrp));
        }
        let _ = leader.kill();
        let _ = leader.wait();
        let _ = zombie.wait();
        assert_eq!(found, Some("/".into()));
    }
}

#[cfg(test)]
mod hook_tests {
    use super::{PWSH_HOOK, pwsh_hook};

    /// The prompt wrapper runs the user's prompt before anything else, so that prompt
    /// sees `$?` of the command line; any statement before it would set `$?` to True.
    #[test]
    fn the_powershell_hook_runs_the_users_prompt_first() {
        let body = PWSH_HOOK.split_once("function global:prompt {").unwrap().1;
        assert!(body.trim_start().starts_with("$p = & $global:__pwsh_tmux_prompt;"), "{body}");
        // and it gives back what that prompt gave, after writing the location
        assert!(body.trim_end().ends_with("; $p }"), "{body}");
        assert!(body.find("]7;file://").unwrap() > body.find("& $global:__pwsh_tmux_prompt").unwrap());
    }

    /// With the marks, the user's prompt still runs first; the mark is written after it
    /// and before the prompt's text is given back. Without them the hook is unchanged.
    #[test]
    fn prompt_marks_come_after_the_users_prompt() {
        assert_eq!(pwsh_hook(false), PWSH_HOOK);
        let hook = pwsh_hook(true);
        let body = hook.split_once("function global:prompt {").unwrap().1;
        assert!(body.trim_start().starts_with("$p = & $global:__pwsh_tmux_prompt;"), "{body}");
        assert!(body.trim_end().ends_with("; $p }"), "{body}");
        let mark = body.find("[Console]::Write([char]27 + ']133;A' + [char]7);").unwrap();
        assert!(mark > body.find("& $global:__pwsh_tmux_prompt").unwrap());
        assert_eq!(body.matches("]133;").count(), 1);
    }
}
