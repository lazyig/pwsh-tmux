//! The process tree, for which programs run under each pane: a table of every process
//! (pid, parent, name) read in one pass, the descendants of a pid in it, and per-process
//! details read only for the few processes that need them (start time, working
//! directory, arguments).
//!
//! Linux reads /proc, macOS libproc (proc_listallpids, PROC_PIDTBSDINFO), Windows a
//! ToolHelp snapshot (the one `#{pane_current_command}` uses) and GetProcessTimes.

use std::collections::{HashMap, HashSet};

/// A process in the [`table`].
#[derive(Debug, Clone)]
pub struct Proc {
    pub ppid: u32,
    /// The kernel's name for it (Linux comm, macOS p_name, Windows the executable's file
    /// name, `.exe` and all).
    pub name: String,
}

/// Every process now, by pid.
pub type Table = HashMap<u32, Proc>;

/// `root` and its descendants in `table`, with their depth below `root` (0 for it),
/// nearer ones first. Each pid is visited once (a snapshot can hold parent pids that
/// were reused, which could make a cycle). On Windows a child that started before its
/// parent is not its child: its parent's pid was reused.
pub fn descendants(table: &Table, children: &HashMap<u32, Vec<u32>>, root: u32) -> Vec<(u32, usize)> {
    let mut out = vec![(root, 0)];
    let mut seen = HashSet::from([root]);
    let mut i = 0;
    while i < out.len() {
        let (pid, depth) = out[i];
        i += 1;
        for &child in children.get(&pid).map(Vec::as_slice).unwrap_or_default() {
            if !table.contains_key(&child) || !seen.insert(child) {
                continue;
            }
            if cfg!(windows) && matches!((start_time(pid), start_time(child)), (Some(p), Some(c)) if c < p) {
                continue;
            }
            out.push((child, depth + 1));
        }
    }
    out
}

/// The children of each pid in `table`.
pub fn children(table: &Table) -> HashMap<u32, Vec<u32>> {
    let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&pid, p) in table {
        if p.ppid != pid {
            map.entry(p.ppid).or_default().push(pid);
        }
    }
    for v in map.values_mut() {
        v.sort_unstable();
    }
    map
}

/// Whether a process's name is `program` (case-insensitively, with or without `.exe`).
pub fn named(name: &str, program: &str) -> bool {
    let name = name.strip_suffix(".exe").or_else(|| name.strip_suffix(".EXE")).unwrap_or(name);
    name.eq_ignore_ascii_case(program)
}

// ---- Linux -------------------------------------------------------------------------------

#[cfg(all(unix, not(target_os = "macos")))]
pub fn table() -> Table {
    let mut t = Table::new();
    let Ok(dir) = std::fs::read_dir("/proc") else { return t };
    for e in dir.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if let Some((name, fields)) = stat(pid) {
            if let Some(ppid) = fields.get(1).and_then(|f| f.parse().ok()) {
                t.insert(pid, Proc { ppid, name });
            }
        }
    }
    t
}

/// /proc/<pid>/stat: the name (between the parentheses) and the fields after it (the
/// state is the first of them, the parent second, the start time the 20th).
#[cfg(all(unix, not(target_os = "macos")))]
fn stat(pid: u32) -> Option<(String, Vec<String>)> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let open = s.find('(')?;
    let close = s.rfind(')')?;
    let name = s.get(open + 1..close)?.to_string();
    let fields = s.get(close + 1..)?.split_whitespace().map(str::to_string).collect();
    Some((name, fields))
}

/// When the process started, in clock ticks after boot (/proc/<pid>/stat starttime): what
/// Claude Code records as `procStart`.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn start_ticks(pid: u32) -> Option<u64> {
    stat(pid)?.1.get(19)?.parse().ok()
}

/// When the process started, in seconds since the epoch.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn start_time(pid: u32) -> Option<u64> {
    static BOOT: std::sync::OnceLock<Option<(u64, u64)>> = std::sync::OnceLock::new();
    let (btime, hz) = (*BOOT.get_or_init(|| {
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        let btime = stat.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok()?;
        // SAFETY: sysconf has no preconditions
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        Some((btime, u64::try_from(hz).ok().filter(|&h| h > 0)?))
    }))?;
    Some(btime + start_ticks(pid)? / hz)
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn cwd(pid: u32) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok().map(|p| p.to_string_lossy().into_owned())
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn args(pid: u32) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    Some(raw.split(|&b| b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect())
}

/// This process's pid namespace as Claude Code writes it (`pidDomain`): pids recorded in
/// another namespace (another container sharing the home directory) are not ours.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn pid_domain() -> Option<String> {
    std::fs::read_link("/proc/self/ns/pid").ok().map(|l| format!("linux::{}", l.to_string_lossy()))
}

// ---- macOS -------------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod darwin {
    use std::mem::{size_of, MaybeUninit};

    pub fn c_str(bytes: &[libc::c_char]) -> Option<String> {
        let bytes: Vec<u8> = bytes.iter().map(|&c| c as u8).take_while(|&b| b != 0).collect();
        (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
    }

    /// proc_pidinfo for a fixed-size answer: the struct when the kernel filled all of it.
    pub fn pidinfo<T>(pid: u32, flavor: libc::c_int) -> Option<T> {
        let mut out = MaybeUninit::<T>::zeroed();
        let size = size_of::<T>() as libc::c_int;
        // SAFETY: out is size bytes and proc_pidinfo writes at most that many
        let n = unsafe { libc::proc_pidinfo(pid as libc::c_int, flavor, 0, out.as_mut_ptr().cast(), size) };
        // SAFETY: zeroed, then filled by the kernel; plain C data
        (n == size).then(|| unsafe { out.assume_init() })
    }

    pub fn bsdinfo(pid: u32) -> Option<libc::proc_bsdinfo> {
        pidinfo(pid, libc::PROC_PIDTBSDINFO)
    }

    pub fn all_pids() -> Vec<u32> {
        // SAFETY: a size query with a null buffer
        let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if n <= 0 {
            return Vec::new();
        }
        // room for processes started since
        let mut buf = vec![0 as libc::pid_t; n as usize + 64];
        let bytes = (buf.len() * size_of::<libc::pid_t>()) as libc::c_int;
        // SAFETY: buf holds `bytes` bytes
        let n = unsafe { libc::proc_listallpids(buf.as_mut_ptr().cast(), bytes) };
        buf.truncate(n.max(0) as usize);
        buf.into_iter().filter(|&p| p > 0).map(|p| p as u32).collect()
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

#[cfg(target_os = "macos")]
pub fn table() -> Table {
    darwin::all_pids()
        .into_iter()
        .filter_map(|pid| {
            let info = darwin::bsdinfo(pid)?;
            let name = darwin::c_str(&info.pbi_name).or_else(|| darwin::c_str(&info.pbi_comm)).unwrap_or_default();
            Some((pid, Proc { ppid: info.pbi_ppid, name }))
        })
        .collect()
}

#[cfg(target_os = "macos")]
pub fn start_time(pid: u32) -> Option<u64> {
    darwin::bsdinfo(pid).map(|i| i.pbi_start_tvsec)
}

#[cfg(target_os = "macos")]
pub fn cwd(pid: u32) -> Option<String> {
    let info: libc::proc_vnodepathinfo = darwin::pidinfo(pid, libc::PROC_PIDVNODEPATHINFO)?;
    darwin::c_str(info.pvi_cdir.vip_path.as_flattened())
}

#[cfg(target_os = "macos")]
pub fn args(pid: u32) -> Option<Vec<String>> {
    let buf = darwin::procargs(pid)?;
    let argc = u32::from_ne_bytes(buf.get(..4)?.try_into().ok()?) as usize;
    // the executable path, then NULs, then argc arguments
    let rest = &buf[4..];
    let exe_end = rest.iter().position(|&b| b == 0)?;
    let mut words = rest[exe_end..].split(|&b| b == 0).filter(|w| !w.is_empty());
    Some((0..argc).map_while(|_| words.next()).map(|w| String::from_utf8_lossy(w).into_owned()).collect())
}

// ---- Windows -----------------------------------------------------------------------------

#[cfg(windows)]
pub fn table() -> Table {
    crate::server::procinfo::win::processes().into_iter().map(|(pid, ppid, name)| (pid, Proc { ppid, name })).collect()
}

/// The process's creation time, in seconds since the epoch (GetProcessTimes).
#[cfg(windows)]
pub fn start_time(pid: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: plain Win32 calls on a handle opened (and closed) here
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        let ok = GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user);
        CloseHandle(h);
        if ok == 0 {
            return None;
        }
        // 100 ns intervals since 1601
        let t = ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64;
        (t / 10_000_000).checked_sub(11_644_473_600)
    }
}

/// Another process's directory is not read on Windows (the pane's is used instead).
#[cfg(windows)]
pub fn cwd(_pid: u32) -> Option<String> {
    None
}

/// Another process's arguments are not read on Windows.
#[cfg(windows)]
pub fn args(_pid: u32) -> Option<Vec<String>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(list: &[(u32, u32, &str)]) -> Table {
        list.iter().map(|&(pid, ppid, name)| (pid, Proc { ppid, name: name.into() })).collect()
    }

    #[test]
    fn descendants_are_nearest_first_and_bounded() {
        let table = t(&[(1, 0, "init"), (10, 1, "sh"), (11, 10, "node"), (12, 11, "codex"), (13, 10, "claude"), (20, 1, "sh")]);
        let kids = children(&table);
        assert_eq!(descendants(&table, &kids, 10), vec![(10, 0), (11, 1), (13, 1), (12, 2)]);
        assert_eq!(descendants(&table, &kids, 20), vec![(20, 0)]);
        // a reused parent pid that closes a cycle
        let table = t(&[(1, 3, "a"), (2, 1, "b"), (3, 2, "c")]);
        assert_eq!(descendants(&table, &children(&table), 1).len(), 3);
    }

    #[test]
    fn names_match_with_or_without_exe() {
        assert!(named("codex", "codex") && named("codex.exe", "codex") && named("Codex.EXE", "codex"));
        assert!(!named("codex-x", "codex") && !named("node", "codex"));
    }

    #[test]
    fn this_process_is_in_the_table() {
        let me = std::process::id();
        let table = table();
        assert!(table.contains_key(&me));
        let start = start_time(me).unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert!(start <= now && now - start < 24 * 3600, "{start} {now}");
        #[cfg(unix)]
        {
            assert_eq!(cwd(me).map(std::path::PathBuf::from), std::env::current_dir().ok());
            assert!(args(me).is_some_and(|a| !a.is_empty()));
        }
    }
}
