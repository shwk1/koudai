//! `GET /api/admin/status`: the `koudai doctor` report plus whether a phone server is running.
//! Read-only; sits behind the same Host guard and session check as every other admin route.

use super::AdminState;
use crate::config::{self, Config};
use crate::doctor::Doctor;
use crate::running;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, Serialize)]
pub struct ServerInfo {
    pub running: bool,
    pub pid: Option<u32>,
    pub started_at: Option<u64>,
    pub version: Option<String>,
    pub bind: Option<String>,
    pub port: Option<u16>,
    /// Set only when "not running" cannot be trusted (see `server_info`).
    pub detail: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Status {
    #[serde(flatten)]
    pub doctor: Doctor,
    pub server: ServerInfo,
}

fn server_info(state_dir: &Path) -> ServerInfo {
    // `running::read` checks pid liveness through /proc, so off Linux it always reports
    // "absent". Say so instead of claiming the server is stopped.
    let snap = running::read(state_dir);
    let detail = (snap.is_none() && !cfg!(target_os = "linux")).then(|| {
        "Running-state detection needs /proc (Linux only); the server may be running anyway."
            .to_string()
    });
    ServerInfo {
        running: snap.is_some(),
        pid: snap.as_ref().map(|s| s.pid),
        started_at: snap.as_ref().map(|s| s.started_at),
        version: snap.as_ref().map(|s| s.version.clone()),
        bind: snap.as_ref().map(|s| s.bind.clone()),
        port: snap.as_ref().map(|s| s.port),
        detail,
    }
}

/// Read-only parse: unlike `load_or_create`, never writes a default config.
fn read_config(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read config {}: {e}", path.display()))?;
    toml::from_str(&text).map_err(|e| format!("invalid TOML in {}: {e}", path.display()))
}

pub fn build(config_path: &Path, state_dir: &Path) -> Result<Status, String> {
    let cfg = read_config(config_path)?;
    Ok(Status {
        doctor: Doctor::collect(&cfg, config_path),
        server: server_info(state_dir),
    })
}

pub async fn get_status(State(s): State<Arc<AdminState>>) -> Response {
    let path = s.config_path.clone();
    // Blocking work: file probe, `tailscale ip` subprocess.
    let res = tokio::task::spawn_blocking(move || build(&path, &config::default_state_dir())).await;
    match res {
        Ok(Ok(st)) => Json(st).into_response(),
        Ok(Err(e)) => super::err(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(_) => super::err(StatusCode::INTERNAL_SERVER_ERROR, "status task failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("koudai-status-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn server_info_follows_running_json() {
        let d = tmp("srv");
        let none = server_info(&d);
        assert!(!none.running && none.pid.is_none());
        assert_eq!(none.detail.is_some(), !cfg!(target_os = "linux"));

        let snap =
            running::RunningSnapshot::for_current_process("127.0.0.1".into(), 4242, "/s".into(), 5);
        running::write(&d, &snap).unwrap();
        let s = server_info(&d);
        if cfg!(target_os = "linux") {
            assert!(s.running);
            assert_eq!(s.pid, Some(std::process::id()));
            assert_eq!((s.bind.as_deref(), s.port), (Some("127.0.0.1"), Some(4242)));
            assert_eq!(s.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn build_reports_config_errors_without_creating_the_file() {
        let d = tmp("cfg");
        let missing = d.join("nope.toml");
        assert!(build(&missing, &d).is_err());
        assert!(!missing.exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
