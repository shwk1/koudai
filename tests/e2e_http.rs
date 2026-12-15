mod common;

use common::{http_req, send_raw};
use koudai::auth::AuthState;
use koudai::clipboard::ClipboardBridge;
use koudai::config::{ActionConfig, Config};
use koudai::{AppState, build_router};
use std::sync::Arc;
use tokio::net::TcpListener;

#[tokio::test]
async fn e2e_auth_files_clipboard_actions_and_security_boundaries() {
    let tmp = std::env::temp_dir().join(format!("koudai-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let shared_dir = std::fs::canonicalize(&tmp).unwrap();

    let cfg = Config {
        shared_dir: shared_dir.to_string_lossy().into_owned(),
        actions: vec![ActionConfig {
            id: "echo-ok".to_string(),
            label: "Echo".to_string(),
            program: "echo".to_string(),
            args: vec!["hello-deck".to_string()],
            timeout_secs: 5,
            confirm: false,
            group: None,
        }],
        ..Config::default()
    };

    let auth = AuthState::load_or_init(&shared_dir, true, false).unwrap();
    let pair_code = auth.current_pair_code().unwrap();

    let state = Arc::new(AppState {
        config: cfg,
        shared_dir: shared_dir.clone(),
        auth,
        clipboard: ClipboardBridge::new(false),
    });

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });

    // 0. Service Worker is served publicly with application/javascript
    let r = send_raw(addr, &http_req("GET", "/sw.js", addr, &[], &[])).await;
    assert_eq!(r.status, 200);
    let ct = r
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    assert!(
        ct.contains("application/javascript"),
        "unexpected content-type: {ct}"
    );
    assert!(String::from_utf8_lossy(&r.body).contains("koudai-shell-v1"));

    // 1. Unauthenticated API access is rejected
    let r = send_raw(addr, &http_req("GET", "/api/me", addr, &[], &[])).await;
    assert_eq!(r.status, 401);
    let r = send_raw(addr, &http_req("GET", "/api/files", addr, &[], &[])).await;
    assert_eq!(r.status, 401);

    // 2. Wrong pair code is rejected
    let r = send_raw(
        addr,
        &http_req(
            "POST",
            "/api/pair",
            addr,
            &[("Content-Type", "application/json")],
            br#"{"code":"WRONG-CODE"}"#,
        ),
    )
    .await;
    assert_eq!(r.status, 401);

    // 3. Valid single-use pair code sets HttpOnly cookie
    let pair_path = format!("/pair?code={pair_code}");
    let r = send_raw(addr, &http_req("GET", &pair_path, addr, &[], &[])).await;
    assert_eq!(r.status, 303);
    let set_cookie = r.headers.get("set-cookie").expect("missing Set-Cookie");
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Strict"));
    let cookie_pair = set_cookie.split(';').next().unwrap();

    // 4. Reusing same code fails
    let r = send_raw(addr, &http_req("GET", &pair_path, addr, &[], &[])).await;
    assert_eq!(r.status, 401);

    // 5. Authenticated /api/me works
    let r = send_raw(
        addr,
        &http_req("GET", "/api/me", addr, &[("Cookie", cookie_pair)], &[]),
    )
    .await;
    assert_eq!(r.status, 200);

    // 6. Cross-site Origin on mutation is blocked (CSRF defense)
    let r = send_raw(
        addr,
        &http_req(
            "POST",
            "/api/clipboard",
            addr,
            &[
                ("Cookie", cookie_pair),
                ("Origin", "http://evil.example"),
                ("Content-Type", "application/json"),
            ],
            br#"{"text":"pwn"}"#,
        ),
    )
    .await;
    assert_eq!(r.status, 403);

    // 7. Multipart upload, list, download, traversal block, delete
    let boundary = "----pdBoundary";
    let mp_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"nota.txt\"\r\nContent-Type: text/plain\r\n\r\nhola desde iphone\r\n--{boundary}--\r\n"
    );
    let ct = format!("multipart/form-data; boundary={boundary}");
    let r = send_raw(
        addr,
        &http_req(
            "POST",
            "/api/files",
            addr,
            &[("Cookie", cookie_pair), ("Content-Type", &ct)],
            mp_body.as_bytes(),
        ),
    )
    .await;
    assert_eq!(r.status, 201);

    let r = send_raw(
        addr,
        &http_req(
            "GET",
            "/api/files/nota.txt",
            addr,
            &[("Cookie", cookie_pair)],
            &[],
        ),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body, b"hola desde iphone");
    assert_eq!(
        r.headers.get("x-content-type-options").map(String::as_str),
        Some("nosniff")
    );

    let r = send_raw(
        addr,
        &http_req(
            "GET",
            "/api/files/..%2F..%2Fetc%2Fpasswd",
            addr,
            &[("Cookie", cookie_pair)],
            &[],
        ),
    )
    .await;
    assert!(r.status == 400 || r.status == 404 || r.status == 403);

    let r = send_raw(
        addr,
        &http_req(
            "DELETE",
            "/api/files/nota.txt",
            addr,
            &[("Cookie", cookie_pair)],
            &[],
        ),
    )
    .await;
    assert_eq!(r.status, 204);

    // 8. Clipboard push & pull
    let r = send_raw(
        addr,
        &http_req(
            "POST",
            "/api/clipboard",
            addr,
            &[
                ("Cookie", cookie_pair),
                ("Content-Type", "application/json"),
            ],
            br#"{"text":"clip-test"}"#,
        ),
    )
    .await;
    assert_eq!(r.status, 200);
    let r = send_raw(
        addr,
        &http_req(
            "GET",
            "/api/clipboard",
            addr,
            &[("Cookie", cookie_pair)],
            &[],
        ),
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(String::from_utf8_lossy(&r.body).contains("clip-test"));

    // 9. Allowlisted action runs; unknown action fails with 404
    let r = send_raw(
        addr,
        &http_req(
            "POST",
            "/api/actions/echo-ok",
            addr,
            &[("Cookie", cookie_pair)],
            &[],
        ),
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(String::from_utf8_lossy(&r.body).contains("hello-deck"));

    let r = send_raw(
        addr,
        &http_req(
            "POST",
            "/api/actions/bash",
            addr,
            &[("Cookie", cookie_pair)],
            &[],
        ),
    )
    .await;
    assert_eq!(r.status, 404);

    // 10. SSE streaming action returns incremental line + done events
    let r = send_raw(
        addr,
        &http_req(
            "POST",
            "/api/actions/echo-ok/stream",
            addr,
            &[("Cookie", cookie_pair)],
            &[],
        ),
    )
    .await;
    assert_eq!(r.status, 200);
    let ct = r
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    assert!(
        ct.contains("text/event-stream"),
        "unexpected content-type: {ct}"
    );
    let sse_body = String::from_utf8_lossy(&r.body);
    assert!(
        sse_body.contains("event: line"),
        "missing line event: {sse_body}"
    );
    assert!(
        sse_body.contains("hello-deck"),
        "missing output: {sse_body}"
    );
    assert!(
        sse_body.contains("event: done"),
        "missing done event: {sse_body}"
    );
    assert!(
        sse_body.contains("\"ok\":true"),
        "missing ok:true: {sse_body}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}
