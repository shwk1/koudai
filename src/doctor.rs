//! Diagnostics shared by `koudai doctor` (terminal) and `GET /api/admin/status` (admin panel).
//!
//! One collector, two renderers: the CLI prints [`Doctor::render`], the admin API serializes
//! the struct. It never contains secrets (no token, session or pairing code).

use crate::clipboard::ClipboardBridge;
use crate::config::Config;
use crate::files::ensure_shared_dir;
use serde::Serialize;
use std::net::{IpAddr, UdpSocket};
use std::path::Path;

pub const CODENAME: &str = "Akari";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorAction {
    pub id: String,
    pub program: String,
    /// Whether `program` resolves to an executable (PATH lookup, or the path itself).
    pub found: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Doctor {
    pub version: String,
    pub codename: String,
    pub config_path: String,
    pub shared_dir: String,
    pub shared_dir_writable: bool,
    pub bind: String,
    pub port: u16,
    pub lan_url: Option<String>,
    pub tailscale_url: Option<String>,
    pub clipboard_backend: String,
    pub actions: Vec<DoctorAction>,
}

impl Doctor {
    /// Gathers everything. Blocking (file probe, a UDP connect and a `tailscale` subprocess),
    /// so async callers should use `spawn_blocking`. Like the CLI always did, it creates
    /// `shared_dir` if missing and writes/removes a probe file there.
    pub fn collect(cfg: &Config, config_path: &Path) -> Self {
        let shared = cfg.resolved_shared_dir();
        let writable = ensure_shared_dir(&shared)
            .and_then(|dir| {
                let probe = dir.join(".koudai-doctor-probe");
                std::fs::write(&probe, b"ok")
                    .and_then(|_| std::fs::remove_file(&probe))
                    .map_err(|e| e.to_string())
            })
            .is_ok();
        Self {
            version: env!("CARGO_PKG_VERSION").to_string(),
            codename: CODENAME.to_string(),
            config_path: config_path.display().to_string(),
            shared_dir: shared.display().to_string(),
            shared_dir_writable: writable,
            bind: cfg.bind.clone(),
            port: cfg.port,
            lan_url: detect_lan_ip().map(|ip| format!("http://{ip}:{}", cfg.port)),
            tailscale_url: detect_tailscale_ip().map(|ip| format!("http://{ip}:{}", cfg.port)),
            clipboard_backend: ClipboardBridge::new(true).backend_name().to_string(),
            actions: cfg
                .actions
                .iter()
                .map(|a| DoctorAction {
                    id: a.id.clone(),
                    program: a.program.clone(),
                    found: crate::actions::program_exists(&a.program),
                })
                .collect(),
        }
    }

    /// The exact text `koudai doctor` prints (every line ends with a newline).
    pub fn render(&self) -> String {
        let mut out = format!("koudai {} \"{}\" doctor\n", self.version, self.codename);
        out += &format!("config:     {}\n", self.config_path);
        out += &format!(
            "shared dir: {} ({})\n",
            self.shared_dir,
            if self.shared_dir_writable {
                "ok, writable"
            } else {
                "NOT writable"
            }
        );
        out += &format!("bind:       {}:{}\n", self.bind, self.port);
        if let Some(lan) = &self.lan_url {
            out += &format!("lan url:    {lan}\n");
        }
        if let Some(ts) = &self.tailscale_url {
            out += &format!("tailscale:  {ts}\n");
        }
        out += &format!("clipboard:  {}\n", self.clipboard_backend);
        let missing: Vec<&str> = self
            .actions
            .iter()
            .filter(|a| !a.found)
            .map(|a| a.program.as_str())
            .collect();
        if missing.is_empty() {
            out += &format!("actions:    {} (all binaries found)\n", self.actions.len());
        } else {
            out += &format!(
                "actions:    {} (missing in PATH: {})\n",
                self.actions.len(),
                missing.join(", ")
            );
        }
        out
    }
}

pub fn detect_lan_ip() -> Option<IpAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        ip @ IpAddr::V4(_) => Some(ip),
        IpAddr::V6(_) => None,
    }
}

/// Link the pairing QR encodes. Phones keep one session per address, so LAN and Tailscale each
/// need their own pairing; `via_tailscale` picks the Tailscale link and fails without one.
pub fn pair_qr_url(
    lan: &str,
    tailscale: Option<&str>,
    via_tailscale: bool,
) -> Result<String, &'static str> {
    match (via_tailscale, tailscale) {
        (false, _) => Ok(lan.to_string()),
        (true, Some(ts)) => Ok(ts.to_string()),
        (true, None) => {
            Err("Tailscale is not up on this host (no Tailscale IPv4); use the local QR instead.")
        }
    }
}

pub fn detect_tailscale_ip() -> Option<String> {
    let out = std::process::Command::new("tailscale")
        .args(["ip", "-4"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let ip = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .trim()
        .to_string();
    if ip.is_empty() { None } else { Some(ip) }
}

#[cfg(test)]
mod tests {

    #[test]
    fn pair_qr_url_picks_lan_or_tailscale_and_never_falls_back() {
        let (lan, ts) = (
            "http://192.168.1.2:9876/pair?code=A",
            "http://100.1.2.3:9876/pair?code=A",
        );
        assert_eq!(pair_qr_url(lan, Some(ts), false).unwrap(), lan);
        assert_eq!(pair_qr_url(lan, None, false).unwrap(), lan);
        assert_eq!(pair_qr_url(lan, Some(ts), true).unwrap(), ts);
        // Asked for Tailscale but it is down: error, not a silent LAN QR.
        assert!(pair_qr_url(lan, None, true).is_err());
    }

    use super::*;

    fn act(id: &str, program: &str, found: bool) -> DoctorAction {
        DoctorAction {
            id: id.into(),
            program: program.into(),
            found,
        }
    }

    fn sample() -> Doctor {
        Doctor {
            version: "1.2.3".into(),
            codename: "Kaze".into(),
            config_path: "/c/config.toml".into(),
            shared_dir: "/srv/share".into(),
            shared_dir_writable: true,
            bind: "127.0.0.1".into(),
            port: 9999,
            lan_url: Some("http://192.168.1.5:9999".into()),
            tailscale_url: Some("http://100.64.0.1:9999".into()),
            clipboard_backend: "wl-clipboard".into(),
            actions: vec![act("a", "true", true), act("b", "nope", false)],
        }
    }

    // Pins the CLI output byte for byte (this is the pre-extraction format).
    #[test]
    fn render_is_byte_identical_to_the_old_cli_output() {
        assert_eq!(
            sample().render(),
            "koudai 1.2.3 \"Kaze\" doctor\n\
             config:     /c/config.toml\n\
             shared dir: /srv/share (ok, writable)\n\
             bind:       127.0.0.1:9999\n\
             lan url:    http://192.168.1.5:9999\n\
             tailscale:  http://100.64.0.1:9999\n\
             clipboard:  wl-clipboard\n\
             actions:    2 (missing in PATH: nope)\n"
        );
        let mut d = sample();
        d.shared_dir_writable = false;
        d.lan_url = None;
        d.tailscale_url = None;
        d.actions = vec![act("a", "true", true)];
        assert_eq!(
            d.render(),
            "koudai 1.2.3 \"Kaze\" doctor\n\
             config:     /c/config.toml\n\
             shared dir: /srv/share (NOT writable)\n\
             bind:       127.0.0.1:9999\n\
             clipboard:  wl-clipboard\n\
             actions:    1 (all binaries found)\n"
        );
    }
}
