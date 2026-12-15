//! General settings routes of the admin panel (ADR 0004): `bind`, `port`, `shared_dir`
//! and `max_upload_mb`, plus whether the live phone server still runs the old values.

use super::{AdminState, err};
use crate::config::{self, GeneralSettings};
use crate::running::{self, RunningSnapshot};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use std::net::IpAddr;
use std::sync::Arc;

#[derive(Serialize)]
struct SettingsView {
    /// What `config.toml` says now.
    settings: GeneralSettings,
    /// What the live phone server was started with, `None` when it is not running.
    running: Option<RunningSnapshot>,
    /// The file differs from the live server: a restart is needed to apply it.
    pending_restart: bool,
    /// `false` where a live server cannot be detected (non-Linux): `running: null` then
    /// means "unknown", not "stopped".
    detection_supported: bool,
}

pub async fn get_settings(State(s): State<Arc<AdminState>>) -> Response {
    let cfg = match config::load_or_create(&s.config_path) {
        Ok(c) => c,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let settings = GeneralSettings::from(&cfg);
    let running = running::read(&s.state_dir);
    let pending_restart = running.as_ref().is_some_and(|r| differs(&settings, r));
    Json(SettingsView {
        settings,
        running,
        pending_restart,
        detection_supported: cfg!(target_os = "linux"),
    })
    .into_response()
}

pub async fn put_settings(
    State(s): State<Arc<AdminState>>,
    Json(new): Json<GeneralSettings>,
) -> Response {
    match config::save_settings(&s.config_path, &new) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

/// Compare the file with the snapshot after normalizing what the server rewrites: the
/// bound IP, the resolved `shared_dir` (`~` expanded, canonicalized when it exists).
fn differs(file: &GeneralSettings, run: &RunningSnapshot) -> bool {
    let ip = |s: &str| s.trim_matches(['[', ']']).parse::<IpAddr>().ok();
    let dir = |s: &str| {
        let p = config::expand_tilde(s.trim());
        std::fs::canonicalize(&p).unwrap_or(p)
    };
    ip(&file.bind).is_none()
        || ip(&file.bind) != ip(&run.bind)
        || file.port != run.port
        || file.max_upload_mb != run.max_upload_mb
        || dir(&file.shared_dir) != dir(&run.shared_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(s: &GeneralSettings) -> RunningSnapshot {
        RunningSnapshot::for_current_process(
            s.bind.clone(),
            s.port,
            s.shared_dir.clone(),
            s.max_upload_mb,
        )
    }

    fn base() -> GeneralSettings {
        GeneralSettings {
            bind: "0.0.0.0".into(),
            port: 9876,
            shared_dir: "/tmp".into(),
            max_upload_mb: 200,
        }
    }

    #[test]
    fn identical_settings_are_not_pending() {
        let b = base();
        assert!(!differs(&b, &snap(&b)));
        // The server stores the address it bound, the file may bracket an IPv6 one.
        let v6 = GeneralSettings {
            bind: "[::]".into(),
            ..b
        };
        let mut r = snap(&v6);
        r.bind = "::".into();
        assert!(!differs(&v6, &r));
    }

    #[test]
    fn each_setting_that_changes_marks_a_restart() {
        let b = base();
        let r = snap(&b);
        for changed in [
            GeneralSettings {
                bind: "127.0.0.1".into(),
                ..b.clone()
            },
            GeneralSettings {
                port: 1234,
                ..b.clone()
            },
            GeneralSettings {
                max_upload_mb: 5,
                ..b.clone()
            },
            GeneralSettings {
                shared_dir: "/var".into(),
                ..b.clone()
            },
        ] {
            assert!(differs(&changed, &r), "{changed:?}");
        }
    }

    #[test]
    fn a_tilde_dir_matches_its_resolved_form() {
        let home = config::home_dir();
        let b = GeneralSettings {
            shared_dir: "~".into(),
            ..base()
        };
        let r = snap(&GeneralSettings {
            shared_dir: home.display().to_string(),
            ..base()
        });
        assert!(!differs(&b, &r));
    }
}
