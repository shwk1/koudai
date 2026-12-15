//! `koudai admin`: a local-only editor for the action allowlist.
//!
//! Editing the allowlist is arbitrary command execution, so this is NOT part of the phone
//! server. It runs as a separate short-lived process on 127.0.0.1 (ephemeral port) and is
//! never reachable through the PWA session. Because `tailscale serve` also arrives from
//! loopback, "is the peer local" proves nothing here; access instead needs a single-use
//! token (printed to the terminal), plus Host/Origin checks against DNS rebinding and CSRF.

use crate::actions;
use crate::config::{self, ActionConfig};
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq;

mod pair;
mod settings;
mod status;

const ADMIN_HTML: &str = include_str!("../web/admin.html");
const COOKIE: &str = "kd_admin";

pub struct AdminState {
    config_path: PathBuf,
    /// Where the live server leaves `running.json`.
    state_dir: PathBuf,
    /// Redeemable once at `/login`; afterwards only the session cookie works.
    login_token: Mutex<Option<String>>,
    session: String,
    port: u16,
}

fn random_hex(n: usize) -> Result<String, String> {
    let mut b = vec![0u8; n];
    getrandom::getrandom(&mut b).map_err(|e| format!("no randomness: {e}"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

pub fn router(config_path: PathBuf, port: u16) -> Result<(Router, String), String> {
    router_with_state_dir(config_path, port, config::default_state_dir())
}

/// Same as [`router`] with an explicit state dir (tests, or a server started with another one).
pub fn router_with_state_dir(
    config_path: PathBuf,
    port: u16,
    state_dir: PathBuf,
) -> Result<(Router, String), String> {
    let login = random_hex(24)?;
    let state = Arc::new(AdminState {
        config_path,
        state_dir,
        login_token: Mutex::new(Some(login.clone())),
        session: random_hex(32)?,
        port,
    });
    let api = Router::new()
        .route("/api/admin/actions", get(get_actions).put(put_actions))
        .route("/api/admin/test", post(post_test))
        .route("/api/admin/pair", post(pair::post_pair))
        .route(
            "/api/admin/settings",
            get(settings::get_settings).put(settings::put_settings),
        )
        .route("/api/admin/status", get(status::get_status))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_session,
        ));
    let app = Router::new()
        .route("/", get(index))
        .route("/login", get(login_handler))
        .merge(api)
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state);
    Ok((app, login))
}

fn cookie_ok(state: &AdminState, headers: &HeaderMap) -> bool {
    headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .into_iter()
        .flat_map(|c| c.split(';'))
        .filter_map(|p| p.trim().strip_prefix(&format!("{COOKIE}=")))
        .any(|v| eq(v, &state.session))
}

/// Host must be exactly our loopback origin (DNS rebinding); mutations must also carry a
/// matching `Origin` (CSRF). Applied to every route, including `/login`.
async fn guard(State(s): State<Arc<AdminState>>, req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let ok_host = [
        format!("127.0.0.1:{}", s.port),
        format!("localhost:{}", s.port),
    ]
    .iter()
    .any(|h| h == host);
    if !ok_host {
        return StatusCode::FORBIDDEN.into_response();
    }
    if req.method() != Method::GET {
        let origin = req
            .headers()
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok());
        if origin != Some(format!("http://{host}").as_str()) {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
             connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; \
             frame-ancestors 'none'",
        ),
    );
    resp
}

async fn require_session(State(s): State<Arc<AdminState>>, req: Request, next: Next) -> Response {
    if cookie_ok(&s, req.headers()) {
        next.run(req).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

#[derive(Deserialize)]
struct LoginQ {
    token: String,
}

async fn login_handler(State(s): State<Arc<AdminState>>, Query(q): Query<LoginQ>) -> Response {
    // take(): the token works once, so a copy left in shell history or `ps` is dead.
    let ok = {
        let mut slot = s.login_token.lock().unwrap_or_else(|e| e.into_inner());
        match slot.as_deref() {
            Some(t) if eq(t, &q.token) => slot.take().is_some(),
            _ => false,
        }
    };
    if !ok {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let cookie = format!("{COOKIE}={}; HttpOnly; SameSite=Strict; Path=/", s.session);
    let mut resp = Redirect::to("/").into_response();
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    resp
}

async fn index(State(s): State<Arc<AdminState>>, headers: HeaderMap) -> Response {
    if cookie_ok(&s, &headers) {
        Html(ADMIN_HTML).into_response()
    } else {
        (
            StatusCode::UNAUTHORIZED,
            "Open the one-time URL printed by `koudai admin`.",
        )
            .into_response()
    }
}

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(serde_json::json!({ "error": msg.into() }))).into_response()
}

async fn get_actions(State(s): State<Arc<AdminState>>) -> Response {
    match config::load_actions(&s.config_path) {
        Ok(a) => Json(a).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn put_actions(
    State(s): State<Arc<AdminState>>,
    Json(list): Json<Vec<ActionConfig>>,
) -> Response {
    match config::save_actions(&s.config_path, &list) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

async fn post_test(Json(action): Json<ActionConfig>) -> Response {
    if let Err(e) = config::validate_actions(std::slice::from_ref(&action)) {
        return err(StatusCode::BAD_REQUEST, e);
    }
    let id = action.id.clone();
    match actions::run_allowlisted(&[action], &id).await {
        Some(r) => Json(r).into_response(),
        None => err(StatusCode::INTERNAL_SERVER_ERROR, "action not found"),
    }
}
