//! `running.json`: a small snapshot of what the live phone server was started with.
//!
//! The server writes it at startup and removes it on clean shutdown; the separate
//! `koudai admin` process reads it to know whether a server is running and whether the
//! config on disk differs from what that server uses. It never contains secrets.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const FILE_NAME: &str = "running.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningSnapshot {
    pub pid: u32,
    pub version: String,
    pub bind: String,
    pub port: u16,
    pub shared_dir: String,
    pub max_upload_mb: usize,
    /// Unix seconds.
    pub started_at: u64,
}

impl RunningSnapshot {
    /// Snapshot of the current process. `bind`/`port` should be the address actually bound.
    pub fn for_current_process(
        bind: String,
        port: u16,
        shared_dir: String,
        max_upload_mb: usize,
    ) -> Self {
        Self {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            bind,
            port,
            shared_dir,
            max_upload_mb,
            started_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        }
    }
}

pub fn path(state_dir: &Path) -> PathBuf {
    state_dir.join(FILE_NAME)
}

/// Atomic write (tmp + rename) with mode 0600.
pub fn write(state_dir: &Path, snap: &RunningSnapshot) -> std::io::Result<()> {
    std::fs::create_dir_all(state_dir)?;
    let tmp = state_dir.join(format!("{FILE_NAME}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    let json = serde_json::to_vec_pretty(snap).map_err(std::io::Error::other)?;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(&json)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path(state_dir))
}

/// Remove the snapshot, but only if it belongs to this process.
pub fn remove(state_dir: &Path) {
    if let Some(s) = read_raw(state_dir)
        && s.pid == std::process::id()
    {
        let _ = std::fs::remove_file(path(state_dir));
    }
}

/// The snapshot of a live server, or `None` if absent, unreadable or stale (pid not alive).
pub fn read(state_dir: &Path) -> Option<RunningSnapshot> {
    read_raw(state_dir).filter(|s| pid_alive(s.pid))
}

fn read_raw(state_dir: &Path) -> Option<RunningSnapshot> {
    serde_json::from_slice(&std::fs::read(path(state_dir)).ok()?).ok()
}

// shortcut: /proc check (Linux only, koudai's target), PID reuse can give a false "alive".
fn pid_alive(pid: u32) -> bool {
    pid != 0 && Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("koudai-running-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn snap() -> RunningSnapshot {
        RunningSnapshot::for_current_process("127.0.0.1".into(), 9876, "/srv/share".into(), 50)
    }

    #[test]
    fn write_then_read_roundtrip_and_remove() {
        let d = tmp("rw");
        write(&d, &snap()).unwrap();
        assert_eq!(read(&d), Some(snap_with(&d)));
        assert!(!d.join("running.json.tmp").exists());
        remove(&d);
        assert!(!path(&d).exists());
        assert_eq!(read(&d), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn snap_with(d: &Path) -> RunningSnapshot {
        read_raw(d).unwrap()
    }

    #[test]
    fn stale_pid_is_ignored() {
        let d = tmp("stale");
        let mut s = snap();
        s.pid = u32::MAX - 1;
        write(&d, &s).unwrap();
        assert_eq!(read(&d), None);
        // A foreign pid's snapshot is also not removed by us.
        remove(&d);
        assert!(path(&d).exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn file_is_0600_and_overwrite_keeps_it() {
        let d = tmp("mode");
        write(&d, &snap()).unwrap();
        write(&d, &snap()).unwrap();
        let mode = std::fs::metadata(path(&d)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn contains_only_expected_keys_no_secrets() {
        let d = tmp("keys");
        write(&d, &snap()).unwrap();
        let v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path(&d)).unwrap()).unwrap();
        let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "bind",
                "max_upload_mb",
                "pid",
                "port",
                "shared_dir",
                "started_at",
                "version"
            ]
        );
        let text = std::fs::read_to_string(path(&d)).unwrap().to_lowercase();
        assert!(!text.contains("token") && !text.contains("secret") && !text.contains("code"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
