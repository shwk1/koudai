mod common;

use common::{http_req, send_raw};
use koudai::running::{self, RunningSnapshot};
use std::net::SocketAddr;
use std::path::PathBuf;
use tokio::net::TcpListener;

struct Admin {
    addr: SocketAddr,
    token: String,
    cfg: PathBuf,
    state: PathBuf,
}

async fn start() -> Admin {
    let dir = std::env::temp_dir().join(format!(
        "koudai-admin-settings-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos()
    ));
    let state = dir.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let cfg = dir.join("config.toml");
    std::fs::write(
        &cfg,
        "# keep me\nbind = \"0.0.0.0\"\nport = 4321\nshared_dir = \"/tmp\"\nmax_upload_mb = 200\n\n[[actions]]\nid = \"old\"\nlabel = \"Old\"\nprogram = \"true\"\n",
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (app, token) =
        koudai::admin::router_with_state_dir(cfg.clone(), addr.port(), state.clone()).unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Admin {
        addr,
        token,
        cfg,
        state,
    }
}

impl Admin {
    async fn req(&self, m: &str, h: &[(&str, &str)], b: &[u8]) -> common::RawResp {
        send_raw(
            self.addr,
            &http_req(m, "/api/admin/settings", self.addr, h, b),
        )
        .await
    }

    async fn login(&self) -> String {
        let r = send_raw(
            self.addr,
            &http_req(
                "GET",
                &format!("/login?token={}", self.token),
                self.addr,
                &[],
                b"",
            ),
        )
        .await;
        r.headers["set-cookie"]
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }
}

const GOOD: &str = r#"{"bind":"127.0.0.1","port":5555,"shared_dir":"/tmp","max_upload_mb":500}"#;

#[tokio::test]
async fn needs_a_session_and_the_right_host_and_origin() {
    let a = start().await;
    assert_eq!(a.req("GET", &[], b"").await.status, 401);
    let cookie = a.login().await;
    let ck = ("Cookie", cookie.as_str());
    let json = ("Content-Type", "application/json");
    // Mutation without Origin, and with a foreign one.
    assert_eq!(a.req("PUT", &[ck, json], GOOD.as_bytes()).await.status, 403);
    let evil = ("Origin", "http://evil.example");
    assert_eq!(
        a.req("PUT", &[ck, json, evil], GOOD.as_bytes())
            .await
            .status,
        403
    );
    // DNS rebinding.
    let raw = format!(
        "GET /api/admin/settings HTTP/1.1\r\nHost: evil.example:{}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n",
        a.addr.port()
    );
    assert_eq!(send_raw(a.addr, raw.as_bytes()).await.status, 403);
    assert!(
        std::fs::read_to_string(&a.cfg)
            .unwrap()
            .contains("port = 4321")
    );
}

#[tokio::test]
async fn reads_saves_and_flags_a_pending_restart() {
    let a = start().await;
    let cookie = a.login().await;
    let origin = format!("http://{}", a.addr);
    let h = [
        ("Cookie", cookie.as_str()),
        ("Origin", origin.as_str()),
        ("Content-Type", "application/json"),
    ];

    // No live server: nothing pending.
    let v: serde_json::Value = serde_json::from_slice(&a.req("GET", &h, b"").await.body).unwrap();
    assert_eq!(v["settings"]["port"], 4321);
    assert!(v["running"].is_null());
    assert_eq!(v["pending_restart"], false);

    // A live server (this very process) started with the current file values.
    let snap = RunningSnapshot::for_current_process("0.0.0.0".into(), 4321, "/tmp".into(), 200);
    running::write(&a.state, &snap).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&a.req("GET", &h, b"").await.body).unwrap();
    assert_eq!(v["running"]["pid"], std::process::id());
    assert_eq!(v["pending_restart"], false);

    // Save: file changes, comments and actions survive, restart now pending.
    assert_eq!(a.req("PUT", &h, GOOD.as_bytes()).await.status, 204);
    let text = std::fs::read_to_string(&a.cfg).unwrap();
    assert!(text.contains("# keep me") && text.contains("id = \"old\"") && text.contains("5555"));
    let v: serde_json::Value = serde_json::from_slice(&a.req("GET", &h, b"").await.body).unwrap();
    assert_eq!(v["settings"]["port"], 5555);
    assert_eq!(v["pending_restart"], true);
}

#[tokio::test]
async fn invalid_settings_get_a_message_and_leave_the_file_untouched() {
    let a = start().await;
    let cookie = a.login().await;
    let origin = format!("http://{}", a.addr);
    let h = [
        ("Cookie", cookie.as_str()),
        ("Origin", origin.as_str()),
        ("Content-Type", "application/json"),
    ];
    let before = std::fs::read(&a.cfg).unwrap();
    let bad = r#"{"bind":"not-an-ip","port":0,"shared_dir":"/","max_upload_mb":0}"#;
    let r = a.req("PUT", &h, bad.as_bytes()).await;
    assert_eq!(r.status, 400);
    assert!(String::from_utf8_lossy(&r.body).contains("error"));
    assert_eq!(std::fs::read(&a.cfg).unwrap(), before);
}
