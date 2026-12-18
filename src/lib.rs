pub mod actions;
pub mod admin;
pub mod auth;
pub mod clipboard;
pub mod config;
pub mod doctor;
pub mod files;
pub mod quotas;
pub mod running;
pub mod system;

use crate::auth::{AuthState, is_proxied_https, peer_key, verify_same_origin};
use crate::clipboard::ClipboardBridge;
use crate::config::{ActionConfig, Config};
use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Multipart, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

const INDEX_HTML: &str = include_str!("../web/index.html");
const MANIFEST_JSON: &str = include_str!("../web/manifest.webmanifest");
const ICON_SVG: &str = include_str!("../web/icon.svg");
const SW_JS: &str = include_str!("../web/sw.js");

pub struct AppState {
    pub config: Config,
    /// Live action list: starts as `config.actions`, replaced on hot reload.
    pub actions: RwLock<Arc<Vec<ActionConfig>>>,
    pub shared_dir: PathBuf,
    pub auth: AuthState,
    pub clipboard: ClipboardBridge,
    pub quotas: quotas::QuotasCache,
}

impl AppState {
    pub fn new(
        config: Config,
        shared_dir: PathBuf,
        auth: AuthState,
        clipboard: ClipboardBridge,
    ) -> Self {
        Self {
            actions: RwLock::new(Arc::new(config.actions.clone())),
            config,
            shared_dir,
            auth,
            clipboard,
            quotas: quotas::QuotasCache::default(),
        }
    }

    fn actions(&self) -> Arc<Vec<ActionConfig>> {
        self.actions
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Re-read the `[[actions]]` of `path` whenever its mtime changes. Only actions reload
/// (bind, port and shared_dir need a restart); an invalid file keeps the previous list.
pub fn spawn_actions_reload(state: Arc<AppState>, path: PathBuf, every: Duration) {
    let mtime = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    // Read before spawning: an edit between startup and the first poll must not be missed.
    let mut last = mtime(&path);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(every).await;
            let now = mtime(&path);
            if now == last {
                continue;
            }
            last = now;
            match config::load_actions(&path) {
                Ok(a) => {
                    eprintln!("config reloaded: {} actions", a.len());
                    *state.actions.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(a);
                }
                Err(e) => eprintln!("config reload ignored (keeping previous actions): {e}"),
            }
        }
    });
}

#[derive(Deserialize)]
struct PairCode {
    code: String,
}

#[derive(Serialize)]
struct MeInfo {
    max_upload_mb: usize,
}

#[derive(Serialize)]
struct PairCodeResp {
    code: String,
    url: String,
    qr_svg: String,
}

#[derive(Serialize, Deserialize)]
struct ClipboardPayload {
    text: String,
    #[serde(skip_deserializing)]
    backend: &'static str,
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let max_upload = state.config.max_upload_bytes();

    let protected_api = Router::new()
        .route("/api/me", get(get_me))
        .route("/api/status", get(get_status))
        .route("/api/pair/new", post(post_pair_new))
        .route("/api/quotas", get(get_quotas))
        .route("/api/actions", get(get_actions))
        .route("/api/actions/{id}", post(post_run_action))
        .route("/api/actions/{id}/stream", post(post_run_action_stream))
        .route(
            "/api/files",
            get(get_files)
                .post(post_upload_files)
                .layer(DefaultBodyLimit::max(max_upload)),
        )
        .route(
            "/api/files/{name}",
            get(get_download_file).delete(delete_file_handler),
        )
        .route("/api/clipboard", get(get_clipboard).post(post_clipboard))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_auth,
        ));

    Router::new()
        .route("/", get(serve_index))
        .route("/manifest.webmanifest", get(serve_manifest))
        .route("/icon.svg", get(serve_icon))
        .route("/sw.js", get(serve_sw))
        .route("/pair", get(get_pair_redirect))
        .route("/api/pair", post(post_pair_json))
        .route("/api/logout", post(post_logout))
        .merge(protected_api)
        .with_state(state)
}

async fn require_auth(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let method = req.method();
    if method != Method::GET && method != Method::HEAD {
        verify_same_origin(req.headers())?;
    }
    if !state.auth.is_authenticated(req.headers()) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(next.run(req).await)
}

async fn serve_index() -> impl IntoResponse {
    let mut resp = Html(INDEX_HTML).into_response();
    let hdrs = resp.headers_mut();
    hdrs.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    hdrs.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    hdrs.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    hdrs.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; worker-src 'self'; base-uri 'none'; frame-ancestors 'none'",
        ),
    );
    resp
}

async fn serve_manifest() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/manifest+json")],
        MANIFEST_JSON,
    )
}

async fn serve_icon() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "image/svg+xml")], ICON_SVG)
}

async fn serve_sw() -> impl IntoResponse {
    (
        [
            (
                header::CONTENT_TYPE,
                "application/javascript; charset=utf-8",
            ),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        SW_JS,
    )
}

async fn get_pair_redirect(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<PairCode>,
) -> Result<Response, StatusCode> {
    state
        .auth
        .redeem_pair_code(&q.code, peer_key(peer.ip().to_canonical(), &headers))?;
    let cookie = state
        .auth
        .build_session_cookie(peer.ip().to_canonical(), &headers)?;
    let mut resp = Redirect::to("/").into_response();
    resp.headers_mut().insert(header::SET_COOKIE, cookie);
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    Ok(resp)
}

async fn post_pair_json(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<PairCode>,
) -> Result<Response, StatusCode> {
    verify_same_origin(&headers)?;
    state
        .auth
        .redeem_pair_code(&body.code, peer_key(peer.ip().to_canonical(), &headers))?;
    let cookie = state
        .auth
        .build_session_cookie(peer.ip().to_canonical(), &headers)?;
    let mut resp = StatusCode::NO_CONTENT.into_response();
    resp.headers_mut().insert(header::SET_COOKIE, cookie);
    Ok(resp)
}

async fn post_logout(headers: HeaderMap) -> Result<Response, StatusCode> {
    verify_same_origin(&headers)?;
    let mut resp = StatusCode::NO_CONTENT.into_response();
    resp.headers_mut()
        .insert(header::SET_COOKIE, AuthState::clear_session_cookie());
    Ok(resp)
}

async fn post_pair_new(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<PairCodeResp>, StatusCode> {
    let code = state
        .auth
        .mint_pair_code()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            // SocketAddr's Display brackets IPv6, unlike formatting bind/port by hand.
            state.config.socket_addr().map_or_else(
                |_| format!("{}:{}", state.config.bind, state.config.port),
                |a| a.to_string(),
            )
        });
    let scheme = if is_proxied_https(peer.ip().to_canonical(), &headers) {
        "https"
    } else {
        "http"
    };
    let url = format!("{scheme}://{host}/pair?code={code}");
    let qr_svg = qrcode::QrCode::new(url.as_bytes())
        .map(|qr| {
            qr.render::<qrcode::render::svg::Color>()
                .min_dimensions(160, 160)
                .build()
        })
        .unwrap_or_default();
    Ok(Json(PairCodeResp { code, url, qr_svg }))
}

async fn get_me(State(state): State<Arc<AppState>>) -> Json<MeInfo> {
    Json(MeInfo {
        max_upload_mb: state.config.max_upload_mb,
    })
}

async fn get_status() -> Json<system::SystemStatus> {
    Json(system::collect_status().await)
}

#[derive(Deserialize)]
struct QuotasQuery {
    refresh: Option<String>,
}

async fn get_quotas(
    State(state): State<Arc<AppState>>,
    Query(q): Query<QuotasQuery>,
) -> Json<serde_json::Value> {
    let refresh = q.refresh.as_deref() == Some("1");
    Json(state.quotas.get(&state.config.quotas, refresh).await)
}

async fn get_actions(State(state): State<Arc<AppState>>) -> Json<Vec<actions::ActionSummary>> {
    Json(actions::list_summaries(&state.actions()))
}

async fn post_run_action(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<actions::ActionRunResult>, StatusCode> {
    let res = actions::run_allowlisted(&state.actions(), &id)
        .await
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(res))
}

async fn post_run_action_stream(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Response, StatusCode> {
    let reader =
        actions::spawn_allowlisted_stream(&state.actions(), &id).ok_or(StatusCode::NOT_FOUND)?;
    let stream = tokio_util::io::ReaderStream::new(reader);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(stream))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

async fn get_files(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<files::FileEntry>>, StatusCode> {
    let list = files::list_files(&state.shared_dir).await?;
    Ok(Json(list))
}

async fn post_upload_files(
    State(state): State<Arc<AppState>>,
    multipart: Multipart,
) -> Result<(StatusCode, Json<Vec<files::FileEntry>>), StatusCode> {
    let max_bytes = state.config.max_upload_bytes();
    let saved = files::upload_multipart(&state.shared_dir, multipart, max_bytes).await?;
    Ok((StatusCode::CREATED, Json(saved)))
}

async fn get_download_file(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> Result<Response, StatusCode> {
    files::download_file(&state.shared_dir, &name).await
}

async fn delete_file_handler(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> Result<StatusCode, StatusCode> {
    files::delete_file(&state.shared_dir, &name).await
}

async fn get_clipboard(State(state): State<Arc<AppState>>) -> Json<ClipboardPayload> {
    let (text, backend) = state.clipboard.get().await;
    Json(ClipboardPayload { text, backend })
}

async fn post_clipboard(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<ClipboardPayload>,
) -> Result<Json<ClipboardPayload>, StatusCode> {
    let backend = state
        .clipboard
        .set(payload.text.clone())
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(ClipboardPayload {
        text: payload.text,
        backend,
    }))
}
