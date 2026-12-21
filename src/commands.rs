//! One line per command the guard saw in a terminal: which app, what the
//! command was, and what happened to it. Appended to `commands.jsonl` in
//! the data folder, like `timings.jsonl`.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Start a new file past this size (the old one is kept as `.1`).
const MAX_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    /// Unix time in seconds.
    pub at: f64,
    /// The terminal app's name or Wayland class.
    pub app: String,
    pub command: String,
    /// "approved", "cancelled", "blocked", "allowed" (guard off, or review
    /// countdown ran out) or "stopped".
    pub outcome: String,
}

pub fn path() -> PathBuf {
    crate::config::Config::data_dir().join("commands.jsonl")
}

/// Append one line. Never fails the action: a write error is only logged.
pub fn record(e: &Entry) {
    if cfg!(test) {
        return;
    }
    record_at(&path(), e)
}

/// `record` into a given file, starting a new one past `MAX_BYTES` (the
/// old one is kept as `.1`).
fn record_at(p: &Path, e: &Entry) {
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(p).is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = std::fs::rename(p, p.with_extension("jsonl.1"));
    }
    let line = match serde_json::to_string(e) {
        Ok(l) => l,
        Err(err) => return log::warn!("commands: {err}"),
    };
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        // The log can hold sensitive commands: only the owner may read it.
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        opts.mode(0o600);
        if let Ok(m) = std::fs::metadata(p)
            && m.permissions().mode() & 0o077 != 0
        {
            let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
        }
    }
    let r = opts.open(p).and_then(|mut f| writeln!(f, "{line}"));
    if let Err(err) = r {
        log::warn!("commands: can't write {}: {err}", p.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_written_and_read_back() {
        let dir = std::env::temp_dir().join(format!("osk-commands-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("commands.jsonl");
        let first = Entry { at: 1700000000.0, app: "kitty".into(), command: "ls -la".into(), outcome: "approved".into() };
        let second =
            Entry { at: 1700000001.5, app: "org.gnome.Ptyxis".into(), command: "rm -rf build".into(), outcome: "blocked".into() };
        record_at(&p, &first);
        record_at(&p, &second);
        let text = std::fs::read_to_string(&p).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(serde_json::from_str::<Entry>(lines[0]).unwrap(), first);
        assert_eq!(serde_json::from_str::<Entry>(lines[1]).unwrap(), second);
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn the_log_file_is_only_readable_by_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("osk-commands-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let e = Entry { at: 1700000000.0, app: "kitty".into(), command: "ls".into(), outcome: "allowed".into() };
        let fresh = dir.join("commands.jsonl");
        record_at(&fresh, &e);
        assert_eq!(std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777, 0o600);
        let loose = dir.join("loose.jsonl");
        std::fs::write(&loose, "").unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o644)).unwrap();
        record_at(&loose, &e);
        assert_eq!(std::fs::metadata(&loose).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(dir).ok();
    }
}