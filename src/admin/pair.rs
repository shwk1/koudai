//! `POST /api/admin/pair`: ask the RUNNING phone server for a fresh single-use pairing code,
//! exactly like `koudai pair` does (state-dir session token + `POST /api/pair/new`), and
//! return it with a server-rendered QR.
//!
//! Security notes: this adds nothing to the phone server and the admin process never mints
//! codes itself. The code lives only in this response body (`Cache-Control: no-store` comes
//! from the admin guard); nothing here logs, and error messages never include the token,
//! the code or the raw server reply.

use super::{AdminState, err};
use crate::auth::PAIR_CODE_TTL;
use crate::doctor::pair_qr_url;
use crate::running;
use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const NOT_RUNNING: &str = "Start koudai first: no running phone server was found.";

#[derive(serde::Deserialize)]
pub(super) struct PairQuery {
    via: Option<String>,
}

pub(super) async fn post_pair(
    State(s): State<Arc<AdminState>>,
    Query(q): Query<PairQuery>,
) -> Response {
    let via_tailscale = q.via.as_deref() == Some("tailscale");
    let Some(snap) = running::read(&s.state_dir) else {
        return err(StatusCode::SERVICE_UNAVAILABLE, NOT_RUNNING);
    };
    let Some(bound) = snap
        .bind
        .trim_matches(['[', ']'])
        .parse::<IpAddr>()
        .ok()
        .map(|ip| SocketAddr::new(ip, snap.port))
    else {
        return err(
            StatusCode::BAD_GATEWAY,
            "The running server reported an unusable bind address.",
        );
    };
    // Same file `koudai pair` reads; absent under `--ephemeral` (token only in RAM).
    let token = match std::fs::read_to_string(s.state_dir.join("session.token")) {
        Ok(t) if !t.trim().is_empty() => t.trim().to_string(),
        _ => {
            return err(
                StatusCode::CONFLICT,
                "Cannot read the session token. Pairing from the panel does not work when \
                 koudai runs with --ephemeral; use + Device in the web UI instead.",
            );
        }
    };
    // Check before minting: a new code replaces the one that may be on screen.
    let ts_ip = detect_tailscale_ip().await;
    if via_tailscale && ts_ip.is_none() {
        return err(
            StatusCode::CONFLICT,
            pair_qr_url("", None, true).unwrap_err(),
        );
    }
    let code = match request_code(connect_addr(bound), &token).await {
        Ok(c) => c,
        Err(msg) => return err(StatusCode::BAD_GATEWAY, msg),
    };

    let display = display_addr(bound, detect_lan_ip());
    let url = format!("http://{display}/pair?code={code}");
    let tailscale_url = ts_ip.map(|ip| format!("http://{ip}:{}/pair?code={code}", display.port()));
    // Unreachable error: Tailscale presence was checked above.
    let qr_url = pair_qr_url(&url, tailscale_url.as_deref(), via_tailscale).unwrap_or_default();
    let qr_svg = qrcode::QrCode::new(qr_url.as_bytes())
        .map(|qr| {
            qr.render::<qrcode::render::svg::Color>()
                .min_dimensions(200, 200)
                .build()
        })
        .unwrap_or_default();
    Json(serde_json::json!({
        "code": code,
        "url": url,
        "tailscale_url": tailscale_url,
        "qr_via": if via_tailscale { "tailscale" } else { "lan" },
        "expires_in_secs": PAIR_CODE_TTL.as_secs(),
        "qr_svg": qr_svg,
    }))
    .into_response()
}

/// Minimal HTTP/1.1 call mirroring `request_and_print_pair_qr` in `main.rs`. Returns only the
/// `code` field; every error string is generic on purpose (no token, no reply body).
async fn request_code(addr: SocketAddr, token: &str) -> Result<String, String> {
    const UNREACHABLE: &str = "Cannot reach the running koudai server. Is it still up?";
    let call = async {
        let mut stream = TcpStream::connect(addr).await.map_err(|_| UNREACHABLE)?;
        let req = format!(
            "POST /api/pair/new HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|_| UNREACHABLE)?;
        let mut raw = Vec::new();
        // Cap the reply: the real body is ~2 KiB.
        (&mut stream)
            .take(1 << 20)
            .read_to_end(&mut raw)
            .await
            .map_err(|_| UNREACHABLE)?;
        Ok::<_, &str>(raw)
    };
    let raw = tokio::time::timeout(Duration::from_secs(4), call)
        .await
        .map_err(|_| UNREACHABLE.to_string())?
        .map_err(str::to_string)?;
    let bad = || "The server gave an unexpected reply to the pairing request.".to_string();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(bad)?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head.lines().next().unwrap_or("");
    if status.contains(" 401 ") {
        return Err(
            "The server rejected the saved session token (was it rotated?). Restart koudai.".into(),
        );
    }
    if !status.contains(" 200 ") {
        return Err("The server rejected the pairing request.".into());
    }
    let v: serde_json::Value = serde_json::from_slice(&raw[split + 4..]).map_err(|_| bad())?;
    v.get("code")
        .and_then(|c| c.as_str())
        .map(str::to_string)
        .ok_or_else(bad)
}

// The helpers below mirror the private ones in `main.rs` (the bin crate), which `koudai pair`
// uses. shortcut: duplicated, move to the lib and share when main.rs next changes.

fn loopback_for(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
    }
}

fn connect_addr(bound: SocketAddr) -> SocketAddr {
    if bound.ip().is_unspecified() {
        SocketAddr::new(loopback_for(bound.ip()), bound.port())
    } else {
        bound
    }
}

fn display_addr(bound: SocketAddr, lan: Option<IpAddr>) -> SocketAddr {
    if bound.ip().is_unspecified() {
        SocketAddr::new(lan.unwrap_or(loopback_for(bound.ip())), bound.port())
    } else {
        bound
    }
}

fn detect_lan_ip() -> Option<IpAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        ip @ IpAddr::V4(_) => Some(ip),
        IpAddr::V6(_) => None,
    }
}

async fn detect_tailscale_ip() -> Option<String> {
    let out = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::process::Command::new("tailscale")
            .args(["ip", "-4"])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let ip = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .trim()
        .to_string();
    // Only ever embed something that parses as an IP address in a URL/QR.
    ip.parse::<Ipv4Addr>().ok().map(|_| ip)
}
