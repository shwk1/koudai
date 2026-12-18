//! ADR 0002 security-boundary regression suite (issue #8).
//! Every test boots a real router on an ephemeral port and speaks raw HTTP.

mod common;

use koudai::auth::AuthState;
use koudai::clipboard::ClipboardBridge;
use koudai::config::{Config, QuotasConfig};
use koudai::{AppState, build_router};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::net::TcpListener;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Harness {
    addr: SocketAddr,
    /// Canonical shared dir.
    shared: PathBuf,
    /// Sibling dir outside shared_dir (holds symlink targets).
    outside: PathBuf,
    root: PathBuf,
    cookie: String,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn harness(max_upload_mb: usize) -> Harness {
    harness_with(max_upload_mb, QuotasConfig::default()).await
}

async fn harness_with(max_upload_mb: usize, quotas: QuotasConfig) -> Harness {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("koudai-sec-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let shared = root.join("shared");
    let outside = root.join("outside");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let root = std::fs::canonicalize(&root).unwrap();
    let shared = std::fs::canonicalize(&shared).unwrap();
    let outside = std::fs::canonicalize(&outside).unwrap();

    let cfg = Config {
        shared_dir: shared.to_string_lossy().into_owned(),
        max_upload_mb,
        actions: vec![],
        quotas,
        ..Config::default()
    };

    // Ephemeral auth: token lives in memory only; obtain it by redeeming the pair code.
    let auth = AuthState::load_or_init(&shared, true, false).unwrap();
    let code = auth.current_pair_code().unwrap();
    let state = Arc::new(AppState::new(
        cfg,
        shared.clone(),
        auth,
        ClipboardBridge::new(false),
    ));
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

    let (status, headers, _) = send(addr, "GET", &format!("/pair?code={code}"), &[], &[]).await;
    assert_eq!(status, 303);
    let cookie = headers
        .iter()
        .find(|(k, _)| k == "set-cookie")
        .map(|(_, v)| v.split(';').next().unwrap().to_string())
        .expect("Set-Cookie after pairing");

    Harness {
        addr,
        shared,
        outside,
        root,
        cookie,
    }
}

type Resp = (u16, Vec<(String, String)>, Vec<u8>);

async fn send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Resp {
    let req = common::http_req(method, path, addr, headers, body);
    let resp = common::send_raw(addr, &req).await;
    (resp.status, resp.headers.into_iter().collect(), resp.body)
}

impl Harness {
    async fn auth(&self, method: &str, path: &str, extra: &[(&str, &str)], body: &[u8]) -> Resp {
        let mut h = vec![("Cookie", self.cookie.as_str())];
        h.extend_from_slice(extra);
        send(self.addr, method, path, &h, body).await
    }
}

fn entries(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

#[tokio::test]
async fn symlink_escaping_shared_dir_is_rejected_on_download_and_delete() {
    let h = harness(1).await;
    let target = h.outside.join("secret.txt");
    std::fs::write(&target, "top-secret").unwrap();
    std::os::unix::fs::symlink(&target, h.shared.join("link.txt")).unwrap();

    let (st, _, body) = h.auth("GET", "/api/files/link.txt", &[], &[]).await;
    assert!(!(200..300).contains(&st), "download via symlink got {st}");
    assert!(!String::from_utf8_lossy(&body).contains("top-secret"));
    assert_eq!(st, 403); // resolve_existing_child: canonical path escapes root

    let (st, _, _) = h.auth("DELETE", "/api/files/link.txt", &[], &[]).await;
    assert_eq!(st, 403);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "top-secret");
    assert!(h.shared.join("link.txt").symlink_metadata().is_ok());
}

#[tokio::test]
async fn encoded_traversal_and_dotfiles_are_rejected() {
    let h = harness(1).await;
    // Decoy next to (outside) shared_dir that traversal would reach.
    std::fs::write(h.outside.join("decoy.txt"), "decoy").unwrap();
    std::fs::write(h.shared.join(".env"), "SECRET=1").unwrap();
    std::fs::write(h.shared.join(".uploading-deadbeef-x"), "partial").unwrap();

    let names = [
        "..%2Foutside%2Fdecoy.txt",
        "..%2f..%2fetc%2fpasswd",
        "%2e%2e%2foutside%2fdecoy.txt",
        "%2e%2e",
        "%2e%2e%2f",
        "..",
        "%2e",
        "..%5Coutside%5Cdecoy.txt",
        "%252e%252e%252foutside%252fdecoy.txt",
        "%00",
        ".env",
        "%2eenv",
        ".uploading-deadbeef-x",
    ];
    for name in names {
        let path = format!("/api/files/{name}");
        for method in ["GET", "DELETE"] {
            let (st, _, body) = h.auth(method, &path, &[], &[]).await;
            assert!(
                !(200..300).contains(&st),
                "{method} {path} unexpectedly succeeded with {st}"
            );
            assert!(!String::from_utf8_lossy(&body).contains("SECRET=1"));
        }
    }
    assert!(h.outside.join("decoy.txt").exists());
    assert!(h.shared.join(".env").exists());
    assert!(h.shared.join(".uploading-deadbeef-x").exists());
}

#[tokio::test]
async fn oversized_upload_returns_413_and_leaves_no_temp_file() {
    let h = harness(1).await; // 1 MiB limit
    let boundary = "----pdSecBoundary";
    let payload = vec![b'A'; 2 * 1024 * 1024];
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"big.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(&payload);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let ct = format!("multipart/form-data; boundary={boundary}");

    let (st, _, _) = h
        .auth("POST", "/api/files", &[("Content-Type", &ct)], &body)
        .await;
    // The route body limit surfaces as 413 via files::multipart_status (fixed in #13).
    assert_eq!(st, 413, "oversized upload must be 413");
    // Give the handler a moment to finish cleanup after the response.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(entries(&h.shared), Vec::<String>::new(), "orphaned files");
}

#[tokio::test]
async fn pairing_locks_out_with_429_after_five_failures() {
    let h = harness(1).await;
    // harness() consumed the real code, so every attempt here is a failure.
    for i in 0..5 {
        let (st, _, _) = send(
            h.addr,
            "POST",
            "/api/pair",
            &[("Content-Type", "application/json")],
            br#"{"code":"WRONG-CODE"}"#,
        )
        .await;
        assert_eq!(st, 401, "attempt {i}");
    }
    let (st, _, _) = send(
        h.addr,
        "POST",
        "/api/pair",
        &[("Content-Type", "application/json")],
        br#"{"code":"WRONG-CODE"}"#,
    )
    .await;
    assert_eq!(st, 429);
    // GET /pair shares the same limiter.
    let (st, _, _) = send(h.addr, "GET", "/pair?code=WRONG-CODE", &[], &[]).await;
    assert_eq!(st, 429);
}

#[tokio::test]
async fn lockout_is_per_tailscale_user_behind_a_loopback_proxy() {
    let h = harness(1).await;
    let json = ("Content-Type", "application/json");
    // Mint a fresh code through the authenticated API (harness() used the first one).
    let (st, _, body) = h.auth("POST", "/api/pair/new", &[], &[]).await;
    assert_eq!(st, 200);
    let code = String::from_utf8_lossy(&body)
        .split("\"code\":\"")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .unwrap()
        .to_string();

    // Mallory (via the proxy, peer 127.0.0.1) burns her 5 attempts.
    let mallory = ("Tailscale-User-Login", "mallory@example.com");
    for _ in 0..5 {
        let (st, _, _) = send(
            h.addr,
            "POST",
            "/api/pair",
            &[json, mallory],
            br#"{"code":"WRONG-CODE"}"#,
        )
        .await;
        assert_eq!(st, 401);
    }
    let (st, _, _) = send(
        h.addr,
        "POST",
        "/api/pair",
        &[json, mallory],
        br#"{"code":"WRONG-CODE"}"#,
    )
    .await;
    assert_eq!(st, 429);

    // Alice, same peer IP, is not locked out and can pair with the real code.
    let alice = ("Tailscale-User-Login", "alice@example.com");
    let body = format!("{{\"code\":\"{code}\"}}");
    let (st, _, _) = send(h.addr, "POST", "/api/pair", &[json, alice], body.as_bytes()).await;
    assert_eq!(st, 204);
}

#[tokio::test]
async fn forwarded_proto_https_from_loopback_proxy_yields_https_url() {
    // The harness connects from 127.0.0.1, i.e. like `tailscale serve` would.
    let h = harness(1).await;
    let url_of = |body: &[u8]| {
        let s = String::from_utf8_lossy(body).into_owned();
        s.split("\"url\":\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap()
            .to_string()
    };
    let (_, _, plain) = h.auth("POST", "/api/pair/new", &[], &[]).await;
    assert!(url_of(&plain).starts_with("http://"));
    let (_, _, tls) = h
        .auth(
            "POST",
            "/api/pair/new",
            &[("X-Forwarded-Proto", "https")],
            &[],
        )
        .await;
    assert!(url_of(&tls).starts_with("https://"));
}

#[tokio::test]
async fn index_csp_lets_the_page_register_its_own_service_worker() {
    // Without worker-src, the browser falls back to script-src ('unsafe-inline' only) and
    // blocks /sw.js, silently disabling the offline PWA.
    let h = harness(1).await;
    let (st, headers, _) = send(h.addr, "GET", "/", &[], b"").await;
    assert_eq!(st, 200);
    let csp = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-security-policy"))
        .map(|(_, v)| v.as_str())
        .unwrap();
    assert!(csp.contains("worker-src 'self'"), "{csp}");
    let (st, _, _) = send(h.addr, "GET", "/sw.js", &[], b"").await;
    assert_eq!(st, 200, "sw.js must be reachable without a session");
}

#[tokio::test]
async fn mutations_with_foreign_origin_or_cross_site_are_forbidden() {
    let h = harness(1).await;
    std::fs::write(h.shared.join("keep.txt"), "x").unwrap();
    let json = ("Content-Type", "application/json");

    let bad_headers: [&[(&str, &str)]; 3] = [
        &[("Origin", "http://evil.example")],
        &[("Sec-Fetch-Site", "cross-site")],
        &[
            ("Origin", "http://evil.example"),
            ("Sec-Fetch-Site", "cross-site"),
        ],
    ];
    for extra in bad_headers {
        let mut hdrs = vec![json];
        hdrs.extend_from_slice(extra);
        let reqs: [(&str, &str, &[u8]); 4] = [
            ("POST", "/api/clipboard", br#"{"text":"pwn"}"#),
            ("POST", "/api/pair/new", b""),
            ("POST", "/api/actions/anything", b""),
            ("DELETE", "/api/files/keep.txt", b""),
        ];
        for (m, p, b) in reqs {
            let (st, _, _) = h.auth(m, p, &hdrs, b).await;
            assert_eq!(st, 403, "{m} {p} with {extra:?}");
        }
    }
    assert!(h.shared.join("keep.txt").exists());

    // Unauthenticated public mutators are also CSRF-guarded.
    let (st, _, _) = send(
        h.addr,
        "POST",
        "/api/logout",
        &[("Origin", "http://evil.example")],
        &[],
    )
    .await;
    assert_eq!(st, 403);

    // Sanity: same-origin DELETE still works.
    let origin = format!("http://{}", h.addr);
    let (st, _, _) = h
        .auth("DELETE", "/api/files/keep.txt", &[("Origin", &origin)], &[])
        .await;
    assert_eq!(st, 204);
}

#[tokio::test]
async fn api_requires_valid_session_cookie_or_bearer() {
    let h = harness(1).await;
    let token = h.cookie.split_once('=').unwrap().1.to_string();
    let wrong_bearer = format!("Bearer {}", "0".repeat(token.len()));
    let wrong_cookie = format!("pd_session={}", "0".repeat(token.len()));
    let truncated_cookie = format!("pd_session={}", &token[..token.len() - 1]);
    let other_cookie = format!("other={token}");

    let cases: [Vec<(&str, &str)>; 6] = [
        vec![],
        vec![("Authorization", wrong_bearer.as_str())],
        vec![("Authorization", "Bearer ")],
        vec![("Cookie", wrong_cookie.as_str())],
        vec![("Cookie", truncated_cookie.as_str())],
        // Right token under the wrong cookie name.
        vec![("Cookie", other_cookie.as_str())],
    ];
    let routes = [
        ("GET", "/api/me"),
        ("GET", "/api/files"),
        ("GET", "/api/files/x.txt"),
        ("GET", "/api/clipboard"),
        ("GET", "/api/actions"),
        ("POST", "/api/pair/new"),
    ];
    for hdrs in &cases {
        for (m, p) in routes {
            let (st, _, _) = send(h.addr, m, p, hdrs, &[]).await;
            assert_eq!(st, 401, "{m} {p} with {hdrs:?}");
        }
    }

    // Positive controls: valid cookie and valid Bearer both pass.
    let (st, _, _) = send(h.addr, "GET", "/api/me", &[("Cookie", &h.cookie)], &[]).await;
    assert_eq!(st, 200);
    let bearer = format!("Bearer {token}");
    let (st, _, _) = send(h.addr, "GET", "/api/me", &[("Authorization", &bearer)], &[]).await;
    assert_eq!(st, 200);
}

#[tokio::test]
async fn quotas_requires_auth_and_leaks_no_secret_or_path() {
    // Every provider on: missing CLIs/keys must surface only fixed error strings.
    let quotas = QuotasConfig {
        agy: true,
        deepseek: true,
        claude_code: true,
        claude_plan: true,
        ..QuotasConfig::default()
    };
    let h = harness_with(1, quotas).await;

    for hdrs in [vec![], vec![("Cookie", "pd_session=bogus")]] {
        let (st, _, body) = send(h.addr, "GET", "/api/quotas?refresh=1", &hdrs, &[]).await;
        assert_eq!(st, 401, "{hdrs:?}");
        assert!(!String::from_utf8_lossy(&body).contains("fetched_at"));
    }

    let (st, _, body) = h.auth("GET", "/api/quotas", &[], &[]).await;
    assert_eq!(st, 200);
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("fetched_at"), "{text}");

    let mut secrets = vec![
        h.root.to_string_lossy().into_owned(),
        std::env::temp_dir().to_string_lossy().into_owned(),
        std::env::var("HOME").unwrap_or_default(),
    ];
    secrets.extend(std::env::var("DEEPSEEK_API_KEY").ok()); // the real key, if the dev has one
    // The real Claude Code login token, if this machine has one (claude_plan reads it).
    let creds = std::path::Path::new(&std::env::var("HOME").unwrap_or_default())
        .join(".claude/.credentials.json");
    if let Ok(raw) = std::fs::read_to_string(creds)
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw)
        && let Some(t) = v["claudeAiOauth"]["accessToken"].as_str()
    {
        secrets.push(t.to_string());
    }
    for s in secrets.iter().filter(|s| s.len() > 1) {
        assert!(!text.contains(s.as_str()), "response leaked {s:?}: {text}");
    }
}
