mod common;

use common::{http_req, send_raw};
use koudai::auth::AuthState;
use koudai::clipboard::ClipboardBridge;
use koudai::config::Config;
use koudai::running::{self, RunningSnapshot};
use koudai::{AppState, build_router};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;

struct Admin {
    addr: SocketAddr,
    token: String,
    state_dir: PathBuf,
}

fn tmp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "koudai-adminpair-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

async fn start() -> Admin {
    let dir = tmp_dir("admin");
    let cfg = dir.join("config.toml");
    std::fs::write(&cfg, "port = 4321\n").unwrap();
    let state_dir = dir.join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (app, token) =
        koudai::admin::router_with_state_dir(cfg, addr.port(), state_dir.clone()).unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Admin {
        addr,
        token,
        state_dir,
    }
}

/// A real phone server (persistent token in `state_dir`) plus a live `running.json` for it.
async fn start_phone_server(state_dir: &std::path::Path) -> (SocketAddr, Arc<AppState>) {
    let shared = tmp_dir("shared");
    let auth = AuthState::load_or_init(state_dir, false, false).unwrap();
    let state = Arc::new(AppState::new(
        Config::default(),
        shared,
        auth,
        ClipboardBridge::new(false),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let snap =
        RunningSnapshot::for_current_process("127.0.0.1".into(), addr.port(), "/tmp/x".into(), 50);
    running::write(state_dir, &snap).unwrap();
    (addr, state)
}

impl Admin {
    async fn req(&self, m: &str, p: &str, h: &[(&str, &str)], b: &[u8]) -> common::RawResp {
        send_raw(self.addr, &http_req(m, p, self.addr, h, b)).await
    }

    async fn login(&self) -> String {
        let r = self
            .req("GET", &format!("/login?token={}", self.token), &[], b"")
            .await;
        assert_eq!(r.status, 303);
        r.headers["set-cookie"]
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }

    async fn pair(&self, cookie: &str) -> common::RawResp {
        let origin = format!("http://{}", self.addr);
        self.req(
            "POST",
            "/api/admin/pair",
            &[("Cookie", cookie), ("Origin", &origin)],
            b"",
        )
        .await
    }
}

fn json(r: &common::RawResp) -> serde_json::Value {
    serde_json::from_slice(&r.body).unwrap()
}

#[tokio::test]
async fn requires_session_exact_host_and_origin() {
    let a = start().await;
    let origin = format!("http://{}", a.addr);

    // No session cookie.
    let r = a
        .req("POST", "/api/admin/pair", &[("Origin", &origin)], b"")
        .await;
    assert_eq!(r.status, 401);

    let cookie = a.login().await;
    // Wrong Host (DNS rebinding).
    let raw = format!(
        "POST /api/admin/pair HTTP/1.1\r\nHost: evil.example:{}\r\nCookie: {cookie}\r\nOrigin: http://evil.example:{}\r\nConnection: close\r\n\r\n",
        a.addr.port(),
        a.addr.port()
    );
    assert_eq!(send_raw(a.addr, raw.as_bytes()).await.status, 403);
    // Missing and foreign Origin on the POST (CSRF).
    let r = a
        .req("POST", "/api/admin/pair", &[("Cookie", &cookie)], b"")
        .await;
    assert_eq!(r.status, 403);
    let r = a
        .req(
            "POST",
            "/api/admin/pair",
            &[("Cookie", &cookie), ("Origin", "http://evil.example")],
            b"",
        )
        .await;
    assert_eq!(r.status, 403);
    // GET is not a route for this: a code can never be minted by a simple navigation.
    let r = a
        .req("GET", "/api/admin/pair", &[("Cookie", &cookie)], b"")
        .await;
    assert_eq!(r.status, 405);
}

#[tokio::test]
async fn server_not_running_is_a_clear_error() {
    let a = start().await;
    let cookie = a.login().await;
    let r = a.pair(&cookie).await;
    assert_eq!(r.status, 503);
    assert_eq!(r.headers["cache-control"], "no-store");
    let e = json(&r)["error"].as_str().unwrap().to_string();
    assert!(e.starts_with("Start koudai first"), "{e}");

    // Stale snapshot (dead pid) counts as not running.
    let mut snap = RunningSnapshot::for_current_process("127.0.0.1".into(), 1, "/x".into(), 1);
    snap.pid = u32::MAX - 1;
    running::write(&a.state_dir, &snap).unwrap();
    assert_eq!(a.pair(&cookie).await.status, 503);
}

#[tokio::test]
async fn running_but_unreachable_or_ephemeral_gives_readable_errors() {
    let a = start().await;
    let cookie = a.login().await;

    // Live pid, but no session.token (what --ephemeral looks like from here).
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = dead.local_addr().unwrap().port();
    drop(dead);
    let snap = RunningSnapshot::for_current_process("127.0.0.1".into(), dead_port, "/x".into(), 1);
    running::write(&a.state_dir, &snap).unwrap();
    let r = a.pair(&cookie).await;
    assert_eq!(r.status, 409);
    assert!(json(&r)["error"].as_str().unwrap().contains("--ephemeral"));

    // Token present but nothing listens on the port: 502, no token in the message.
    let secret = "s3cret-token-value-that-must-not-leak-0123456789";
    std::fs::write(a.state_dir.join("session.token"), secret).unwrap();
    let r = a.pair(&cookie).await;
    assert_eq!(r.status, 502);
    assert!(!String::from_utf8_lossy(&r.body).contains(secret));
    assert!(json(&r)["error"].as_str().unwrap().contains("Cannot reach"));
}

#[tokio::test]
async fn two_calls_give_two_valid_single_use_codes_and_no_store() {
    let a = start().await;
    let (phone, _state) = start_phone_server(&a.state_dir).await;
    let cookie = a.login().await;

    let r1 = a.pair(&cookie).await;
    assert_eq!(r1.status, 200);
    assert_eq!(r1.headers["cache-control"], "no-store");
    let r2 = a.pair(&cookie).await;
    assert_eq!(r2.status, 200);
    let (j1, j2) = (json(&r1), json(&r2));
    let (c1, c2) = (j1["code"].as_str().unwrap(), j2["code"].as_str().unwrap());
    assert_ne!(c1, c2, "two calls must give two different codes");
    assert_eq!(j1["expires_in_secs"], 120);
    let url = j1["url"].as_str().unwrap();
    assert!(
        url.ends_with(&format!(":{}/pair?code={c1}", phone.port())),
        "{url}"
    );
    let svg = j1["qr_svg"].as_str().unwrap();
    assert!(svg.contains("<svg"), "QR is an SVG string");

    // The latest code really redeems on the phone server, once.
    let origin = format!("http://{phone}");
    let body = format!(r#"{{"code":"{c2}"}}"#);
    let h = [
        ("Origin", origin.as_str()),
        ("Content-Type", "application/json"),
    ];
    let ok = send_raw(
        phone,
        &http_req("POST", "/api/pair", phone, &h, body.as_bytes()),
    )
    .await;
    assert_eq!(ok.status, 204);
    let again = send_raw(
        phone,
        &http_req("POST", "/api/pair", phone, &h, body.as_bytes()),
    )
    .await;
    assert_ne!(again.status, 204, "a code is single-use");
}

#[test]
fn handler_has_no_logging_or_printing() {
    // The code and token must never reach a log. The handler holds both, so it must not
    // print anything at all; this guards against a future debug line.
    let src = include_str!("../src/admin/pair.rs");
    let code: String = src
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect();
    for m in [
        "println!",
        "eprintln!",
        "dbg!",
        "print!",
        "eprint!",
        "tracing::",
        "log::",
    ] {
        assert!(!code.contains(m), "pair.rs must not use {m}");
    }
}
