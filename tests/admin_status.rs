mod common;

use common::{http_req, send_raw};
use std::net::SocketAddr;
use tokio::net::TcpListener;

struct Admin {
    addr: SocketAddr,
    token: String,
}

async fn start() -> Admin {
    let dir = std::env::temp_dir().join(format!(
        "koudai-admin-status-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("config.toml");
    let shared = dir.join("shared");
    std::fs::write(
        &cfg,
        format!(
            "port = 4321\nshared_dir = \"{}\"\n\n[[actions]]\nid = \"ok\"\nlabel = \"Ok\"\nprogram = \"sh\"\n\n[[actions]]\nid = \"gone\"\nlabel = \"Gone\"\nprogram = \"koudai-no-such-program\"\n",
            shared.display()
        ),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (app, token) = koudai::admin::router(cfg, addr.port()).unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Admin { addr, token }
}

impl Admin {
    async fn req(&self, p: &str, h: &[(&str, &str)]) -> common::RawResp {
        send_raw(self.addr, &http_req("GET", p, self.addr, h, b"")).await
    }

    async fn login(&self) -> String {
        let r = self.req(&format!("/login?token={}", self.token), &[]).await;
        assert_eq!(r.status, 303);
        r.headers["set-cookie"]
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }
}

#[tokio::test]
async fn status_needs_a_session_and_the_exact_host() {
    let a = start().await;
    assert_eq!(a.req("/api/admin/status", &[]).await.status, 401);
    let cookie = a.login().await;

    let raw = format!(
        "GET /api/admin/status HTTP/1.1\r\nHost: evil.example:{}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n",
        a.addr.port()
    );
    assert_eq!(send_raw(a.addr, raw.as_bytes()).await.status, 403);
}

#[tokio::test]
async fn status_reports_doctor_fields_and_server_without_secrets() {
    let a = start().await;
    let cookie = a.login().await;
    let session = cookie.split_once('=').unwrap().1.to_string();
    let r = a
        .req("/api/admin/status", &[("Cookie", cookie.as_str())])
        .await;
    assert_eq!(r.status, 200);
    let body = String::from_utf8(r.body).unwrap();
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();

    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(v["codename"], koudai::doctor::CODENAME);
    assert_eq!(v["port"], 4321);
    assert_eq!(v["shared_dir_writable"], true);
    assert!(v["clipboard_backend"].is_string());
    assert_eq!(v["actions"][0]["program"], "sh");
    assert_eq!(v["actions"][0]["found"], true);
    assert_eq!(v["actions"][1]["program"], "koudai-no-such-program");
    assert_eq!(v["actions"][1]["found"], false);
    assert!(v["server"]["running"].is_boolean());

    // No login token, session secret or pairing material anywhere in the payload.
    assert!(!body.contains(&a.token), "login token leaked");
    assert!(!body.contains(&session), "session secret leaked");
    for needle in ["token", "secret", "pair", "cookie"] {
        assert!(
            !body.to_lowercase().contains(needle),
            "unexpected {needle:?} in status payload: {body}"
        );
    }
}
