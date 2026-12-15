use koudai::auth::AuthState;
use koudai::clipboard::ClipboardBridge;
use koudai::config::{ActionConfig, Config};
use koudai::{AppState, build_router};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct RawResp {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn send_raw(addr: SocketAddr, req_bytes: &[u8]) -> RawResp {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(req_bytes).await.unwrap();
    stream.flush().await.unwrap();

    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();

    let split = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("missing HTTP header terminator");
    let head = String::from_utf8_lossy(&buf[..split]);
    let body = buf[split + 4..].to_vec();

    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    RawResp {
        status,
        headers,
        body,
    }
}

fn http_req(
    method: &str,
    path: &str,
    host: SocketAddr,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> Vec<u8> {
    let mut out = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    for (k, v) in extra_headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        out.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    out.push_str("\r\n");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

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

/// Regression: an upload over `max_upload_mb` must answer exactly 413 (ADR 0002), not 400,
/// even though the route-level body limit trips before the per-file byte counter.
#[tokio::test]
async fn oversized_upload_is_413_and_leaves_no_temp_file() {
    let tmp = std::env::temp_dir().join(format!("koudai-e2e-413-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let shared_dir = std::fs::canonicalize(&tmp).unwrap();

    let cfg = Config {
        shared_dir: shared_dir.to_string_lossy().into_owned(),
        max_upload_mb: 1,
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

    let pair_path = format!("/pair?code={pair_code}");
    let r = send_raw(addr, &http_req("GET", &pair_path, addr, &[], &[])).await;
    assert_eq!(r.status, 303);
    let set_cookie = r.headers.get("set-cookie").expect("missing Set-Cookie");
    let cookie_pair = set_cookie.split(';').next().unwrap().to_string();

    let boundary = "----pdBigBoundary";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"big.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(&vec![b'A'; 2 * 1024 * 1024]);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let ct = format!("multipart/form-data; boundary={boundary}");
    let req = http_req(
        "POST",
        "/api/files",
        addr,
        &[("Cookie", &cookie_pair), ("Content-Type", &ct)],
        &body,
    );

    // The server may answer and stop reading before the whole body is sent, so a failed
    // write is expected; only the response status matters.
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let _ = stream.write_all(&req).await;
    let _ = stream.flush().await;
    let mut buf = Vec::new();
    let _ = stream.read_to_end(&mut buf).await;
    let head = String::from_utf8_lossy(&buf);
    let status = head.split_whitespace().nth(1).expect("no status line");
    assert_eq!(
        status,
        "413",
        "response head: {}",
        head.lines().next().unwrap_or("")
    );

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let leftovers: Vec<_> = std::fs::read_dir(&shared_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".uploading-") || n.starts_with("big"))
        .collect();
    assert!(leftovers.is_empty(), "orphaned files: {leftovers:?}");

    let _ = std::fs::remove_dir_all(&tmp);
}
