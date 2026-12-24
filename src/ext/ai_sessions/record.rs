//! What a Claude Code session record (`sessions/<pid>.json`) says the session is doing,
//! for ext-ai-agents: `status` is `busy` (a turn runs), `waiting` (for its user;
//! `waitingFor` says for what), `idle`, or `shell` (idle, with a background command
//! running).

use super::{json, snapshot};
use json::Json;
use std::path::PathBuf;
use std::time::SystemTime;

/// In the order one record's wins over another's (the sessions of one pane).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Status {
    Idle,
    Busy,
    Waiting,
}

/// The status a record's text says. None when it says none or one not known (the screen
/// is looked at then), or is not whole.
fn status(text: &str) -> Option<Status> {
    let v = json::parse(text)?;
    Some(match v.get("status").and_then(Json::as_str)? {
        "busy" => Status::Busy,
        // (a dialog the user opened, such as a picker, asks them nothing)
        "waiting" if v.get("waitingFor").and_then(Json::as_str) != Some("dialog open") => Status::Waiting,
        "waiting" | "idle" | "shell" => Status::Idle,
        _ => return None,
    })
}

struct File {
    path: PathBuf,
    /// When it was changed and how long it was, as last read.
    read: Option<(SystemTime, u64)>,
    status: Option<Status>,
}

/// The records of one pane, each read again when it changed.
#[derive(Default)]
pub(crate) struct Records(Vec<File>);

impl Records {
    /// Takes `paths` as the pane's records (what was read of one kept stays).
    pub fn set(&mut self, paths: &[PathBuf]) {
        if self.0.iter().map(|f| &f.path).eq(paths) {
            return;
        }
        let mut old = std::mem::take(&mut self.0);
        self.0 = paths
            .iter()
            .map(|p| old.iter().position(|f| f.path == *p).map_or_else(|| File { path: p.clone(), read: None, status: None }, |i| old.swap_remove(i)))
            .collect();
    }

    /// Reads the records changed since they were last read.
    pub fn read(&mut self) {
        for f in &mut self.0 {
            let Ok(meta) = std::fs::metadata(&f.path) else {
                (f.read, f.status) = (None, None);
                continue;
            };
            let now = meta.modified().ok().map(|t| (t, meta.len()));
            if now.is_some() && now == f.read {
                continue;
            }
            // (one that is being written is read again, and says what it said meanwhile)
            let Some(text) = snapshot::read_capped(&f.path, 1 << 20).ok().flatten().filter(|t| json::parse(t).is_some()) else { continue };
            (f.read, f.status) = (now, status(&text));
        }
    }

    /// What the pane's sessions do: one that waits, else one that is busy, else idle.
    /// None when no record says.
    pub fn status(&self) -> Option<Status> {
        self.0.iter().filter_map(|f| f.status).max()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses() {
        for (text, want) in [
            (r#"{"status":"busy"}"#, Some(Status::Busy)),
            (r#"{"status":"idle"}"#, Some(Status::Idle)),
            (r#"{"status":"shell"}"#, Some(Status::Idle)),
            (r#"{"status":"waiting","waitingFor":"permission prompt"}"#, Some(Status::Waiting)),
            (r#"{"status":"waiting","waitingFor":"input needed"}"#, Some(Status::Waiting)),
            (r#"{"status":"waiting"}"#, Some(Status::Waiting)),
            (r#"{"status":"waiting","waitingFor":"dialog open"}"#, Some(Status::Idle)),
            (r#"{"status":"new-thing"}"#, None),
            (r#"{"pid":1}"#, None),
            (r#"{"status":"bu"#, None),
        ] {
            assert_eq!(status(text), want, "{text}");
        }
    }

    #[test]
    fn records_are_read_when_changed_and_the_busiest_counts() {
        let dir = std::env::temp_dir().join(format!("pwsh-tmux-ai-status-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("1.json"), dir.join("2.json"));
        // (each write with a time of its own, however coarse the file system's clock is)
        let mut at = 0;
        let mut write = |p: &PathBuf, s: &str| {
            std::fs::write(p, s).unwrap();
            at += 1;
            std::fs::File::options().write(true).open(p).unwrap().set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(at)).unwrap();
        };
        let mut r = Records::default();
        r.set(&[a.clone(), b.clone()]);
        r.read();
        assert_eq!(r.status(), None);
        write(&a, r#"{"status":"idle"}"#);
        r.read();
        assert_eq!(r.status(), Some(Status::Idle));
        write(&b, r#"{"status":"busy"}"#);
        r.read();
        assert_eq!(r.status(), Some(Status::Busy));
        // half written: as before
        write(&b, r#"{"status":"#);
        r.read();
        assert_eq!(r.status(), Some(Status::Busy));
        write(&b, r#"{"status":"idle"}"#);
        r.read();
        assert_eq!(r.status(), Some(Status::Idle));
        write(&a, r#"{"status":"waiting"}"#);
        r.read();
        assert_eq!(r.status(), Some(Status::Waiting));
        r.set(std::slice::from_ref(&b));
        assert_eq!(r.status(), Some(Status::Idle));
        std::fs::remove_file(&b).unwrap();
        r.read();
        assert_eq!(r.status(), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
