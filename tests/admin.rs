mod common;

use common::{http_req, send_raw};
use std::net::SocketAddr;
use tokio::net::TcpListener;

struct Admin {
    addr: SocketAddr,
    token: String,
    cfg: std::path::PathBuf,
}

async fn start() -> Admin {
    let dir = std::env::temp_dir().join(format!(
        "koudai-admin-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("config.toml");
    std::fs::write(
        &cfg,
        "# keep me\nport = 4321\n\n[[actions]]\nid = \"old\"\nlabel = \"Old\"\nprogram = \"true\"\n",
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (app, token) = koudai::admin::router(cfg.clone(), addr.port()).unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Admin { addr, token, cfg }
}

impl Admin {
    async fn req(&self, m: &str, p: &str, h: &[(&str, &str)], b: &[u8]) -> common::RawResp {
        send_raw(self.addr, &http_req(m, p, self.addr, h, b)).await
    }

    /// Redeem the login token and return the session cookie pair.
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

    fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }
}

const NEW: &str = r#"[{"id":"vol-50","label":"Vol 50","program":"true","args":["x"],"timeout_secs":5,"confirm":false}]"#;

#[tokio::test]
async fn nothing_works_without_the_login_token_and_it_is_single_use() {
    let a = start().await;
    assert_eq!(a.req("GET", "/", &[], b"").await.status, 401);
    assert_eq!(
        a.req("GET", "/api/admin/actions", &[], b"").await.status,
        401
    );
    assert_eq!(
        a.req("GET", "/login?token=wrong", &[], b"").await.status,
        401
    );
    let _ = a.login().await;
    let again = format!("/login?token={}", a.token);
    assert_eq!(
        a.req("GET", &again, &[], b"").await.status,
        401,
        "token is single-use"
    );
}

#[tokio::test]
async fn foreign_host_or_origin_is_refused_even_with_a_valid_session() {
    let a = start().await;
    let cookie = a.login().await;

    // DNS rebinding: right socket, attacker's Host header.
    let raw = format!(
        "GET /api/admin/actions HTTP/1.1\r\nHost: evil.example:{}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n",
        a.addr.port()
    );
    assert_eq!(send_raw(a.addr, raw.as_bytes()).await.status, 403);

    // CSRF: missing and foreign Origin on a mutation.
    let json = ("Content-Type", "application/json");
    let ck = ("Cookie", cookie.as_str());
    assert_eq!(
        a.req("PUT", "/api/admin/actions", &[ck, json], NEW.as_bytes())
            .await
            .status,
        403
    );
    let evil = ("Origin", "http://evil.example");
    assert_eq!(
        a.req(
            "PUT",
            "/api/admin/actions",
            &[ck, json, evil],
            NEW.as_bytes()
        )
        .await
        .status,
        403
    );
    assert!(
        std::fs::read_to_string(&a.cfg)
            .unwrap()
            .contains("id = \"old\""),
        "nothing written"
    );
}

#[tokio::test]
async fn save_keeps_header_applies_and_rejects_bad_input_with_a_message() {
    let a = start().await;
    let cookie = a.login().await;
    let origin = a.origin();
    let h = [
        ("Cookie", cookie.as_str()),
        ("Origin", origin.as_str()),
        ("Content-Type", "application/json"),
    ];

    let r = a.req("PUT", "/api/admin/actions", &h, NEW.as_bytes()).await;
    assert_eq!(r.status, 204);
    let saved = std::fs::read_to_string(&a.cfg).unwrap();
    assert!(
        saved.starts_with("# keep me\nport = 4321"),
        "header preserved: {saved}"
    );
    let r = a.req("GET", "/api/admin/actions", &h[..1], b"").await;
    assert!(String::from_utf8_lossy(&r.body).contains("vol-50"));

    let bad = r#"[{"id":"BAD ID","label":"x","program":"true","timeout_secs":5}]"#;
    let r = a.req("PUT", "/api/admin/actions", &h, bad.as_bytes()).await;
    assert_eq!(r.status, 400);
    assert!(String::from_utf8_lossy(&r.body).contains("error"));
}

#[tokio::test]
async fn test_endpoint_runs_the_command_without_saving() {
    let a = start().await;
    let cookie = a.login().await;
    let origin = a.origin();
    let h = [
        ("Cookie", cookie.as_str()),
        ("Origin", origin.as_str()),
        ("Content-Type", "application/json"),
    ];
    let act = r#"{"id":"t","label":"T","program":"echo","args":["hola"],"timeout_secs":5}"#;
    let r = a.req("POST", "/api/admin/test", &h, act.as_bytes()).await;
    assert_eq!(r.status, 200);
    let body = String::from_utf8_lossy(&r.body);
    assert!(
        body.contains("\"ok\":true") && body.contains("hola"),
        "{body}"
    );
    assert!(
        std::fs::read_to_string(&a.cfg)
            .unwrap()
            .contains("id = \"old\"")
    );
}
