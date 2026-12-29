//! Loopback HTTP dashboard server with strict CSP, CSRF checks, embedded original UI,
//! theme persistence, and live custom pricing overrides.

use std::sync::{Arc, Mutex};

use axum::extract::{Path as AxumPath, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::engine::UsageIndex;
use crate::pricing::{PricingOverrides, Rates};

const THEMES: &[&str] = &["obsidian", "paper", "phosphor", "cobalt", "aurora"];
const DEFAULT_THEME: &str = "obsidian";

const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

const EMBED_INDEX_HTML: &[u8] = include_bytes!("../ui/index.html");
const EMBED_THEMES_CSS: &[u8] = include_bytes!("../ui/themes.css");
const EMBED_STYLES_CSS: &[u8] = include_bytes!("../ui/styles.css");
const EMBED_APP_JS: &[u8] = include_bytes!("../ui/app.js");
const EMBED_ICON_SVG: &[u8] = include_bytes!("../ui/icon.svg");
const EMBED_ICON_PNG: &[u8] = include_bytes!("../ui/icon.png");

#[derive(Clone)]
pub struct AppState {
    pub index: UsageIndex,
    pub prefix: String,
    pub expected_host: String,
    pub expected_origin: String,
    pub preference_path: std::path::PathBuf,
    pub preference_lock: Arc<Mutex<()>>,
    pub shutdown: Arc<Notify>,
}

impl AppState {
    pub fn new(
        index: UsageIndex,
        prefix: String,
        port: u16,
        preference_path: std::path::PathBuf,
        shutdown: Arc<Notify>,
    ) -> Self {
        let expected_host = format!("127.0.0.1:{port}");
        let expected_origin = format!("http://{expected_host}");
        Self {
            index,
            prefix,
            expected_host,
            expected_origin,
            preference_path,
            preference_lock: Arc::new(Mutex::new(())),
            shutdown,
        }
    }

    fn load_theme(&self) -> &'static str {
        let Ok(raw) = std::fs::read_to_string(&self.preference_path) else {
            return DEFAULT_THEME;
        };
        let t = raw.trim();
        THEMES
            .iter()
            .copied()
            .find(|&candidate| candidate == t)
            .unwrap_or(DEFAULT_THEME)
    }

    fn check_host(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|h| h == self.expected_host)
    }

    fn check_origin(&self, headers: &HeaderMap) -> bool {
        self.check_host(headers)
            && headers
                .get(header::ORIGIN)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|o| o == self.expected_origin)
    }
}

fn with_security_headers(mut resp: Response, content_type: &'static str) -> Response {
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    resp
}

fn reply_bytes(bytes: Vec<u8>, content_type: &'static str) -> Response {
    with_security_headers((StatusCode::OK, bytes).into_response(), content_type)
}

fn reply_json(val: &Value) -> Response {
    let body = serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec());
    reply_bytes(body, "application/json; charset=utf-8")
}

fn embedded_asset(target: &str) -> Option<(&'static [u8], &'static str)> {
    match target {
        "index.html" => Some((EMBED_INDEX_HTML, "text/html; charset=utf-8")),
        "themes.css" => Some((EMBED_THEMES_CSS, "text/css; charset=utf-8")),
        "styles.css" => Some((EMBED_STYLES_CSS, "text/css; charset=utf-8")),
        "app.js" => Some((EMBED_APP_JS, "text/javascript; charset=utf-8")),
        "icon.svg" => Some((EMBED_ICON_SVG, "image/svg+xml")),
        "icon.png" => Some((EMBED_ICON_PNG, "image/png")),
        _ => None,
    }
}

async fn api_status(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !st.check_host(&headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let (snap, progress) = st.index.data();
    let scanned_at = snap
        .as_ref()
        .and_then(|s| s.get("scannedAt"))
        .cloned()
        .unwrap_or(Value::Null);
    reply_json(&json!({ "progress": progress, "scannedAt": scanned_at }))
}

async fn api_data(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !st.check_host(&headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let (snap, progress) = st.index.data();
    let scanned_at = snap
        .as_ref()
        .and_then(|s| s.get("scannedAt"))
        .cloned()
        .unwrap_or(Value::Null);
    reply_json(&json!({
        "snapshot": snap,
        "progress": progress,
        "scannedAt": scanned_at,
    }))
}

async fn api_refresh(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !st.check_origin(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    st.index.start_scan();
    reply_bytes(br#"{"ok":true}"#.to_vec(), "application/json")
}

async fn api_quit(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !st.check_origin(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (_, progress) = st.index.data();
    if progress.running {
        return StatusCode::CONFLICT.into_response();
    }
    st.shutdown.notify_one();
    reply_bytes(br#"{"ok":true}"#.to_vec(), "application/json")
}

async fn api_theme(
    State(st): State<AppState>,
    headers: HeaderMap,
    AxumPath(theme): AxumPath<String>,
) -> Response {
    if !st.check_origin(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !THEMES.iter().any(|&t| t == theme) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let write_res = {
        let _guard = st.preference_lock.lock().unwrap();
        let tmp = st.preference_path.with_extension("tmp");
        std::fs::write(&tmp, format!("{theme}\n")).and_then(|_| std::fs::rename(&tmp, &st.preference_path))
    };
    if write_res.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    reply_bytes(br#"{"ok":true}"#.to_vec(), "application/json")
}

async fn api_get_overrides(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !st.check_host(&headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let overrides = PricingOverrides::load(st.index.state_dir());
    reply_json(&json!({ "overrides": overrides.entries() }))
}

#[derive(Deserialize)]
struct OverridePayload {
    model: String,
    rates: Option<Rates>,
}

async fn api_set_override(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<OverridePayload>,
) -> Response {
    if !st.check_origin(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (_, progress) = st.index.data();
    if progress.running {
        return StatusCode::CONFLICT.into_response();
    }
    let result = {
        let _guard = st.preference_lock.lock().unwrap();
        let mut overrides = PricingOverrides::load(st.index.state_dir());
        overrides
            .set(&payload.model, payload.rates)
            .map_err(|_| StatusCode::BAD_REQUEST)
            .and_then(|()| {
                overrides
                    .save(st.index.state_dir())
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
            })
    };
    if let Err(code) = result {
        return code.into_response();
    }
    if st.index.reprice().is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    reply_bytes(br#"{"ok":true}"#.to_vec(), "application/json")
}

async fn serve_asset(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if !st.check_host(&headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = uri.path();
    let Some(rest) = path.strip_prefix(&st.prefix) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let target = if rest.is_empty() { "index.html" } else { rest };
    let Some((raw_bytes, content_type)) = embedded_asset(target) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let bytes = if target == "index.html" {
        let theme = st.load_theme();
        String::from_utf8_lossy(raw_bytes)
            .replacen(
                r#"data-theme="obsidian""#,
                &format!(r#"data-theme="{theme}""#),
                1,
            )
            .into_bytes()
    } else {
        raw_bytes.to_vec()
    };
    reply_bytes(bytes, content_type)
}

pub fn build_router(state: AppState) -> Router {
    let p = state.prefix.trim_end_matches('/');
    Router::new()
        .route(&format!("{p}/api/status"), get(api_status))
        .route(&format!("{p}/api/data"), get(api_data))
        .route(&format!("{p}/api/refresh"), post(api_refresh))
        .route(&format!("{p}/api/quit"), post(api_quit))
        .route(&format!("{p}/api/theme/:theme"), post(api_theme))
        .route(
            &format!("{p}/api/pricing/overrides"),
            get(api_get_overrides).post(api_set_override),
        )
        .fallback(get(serve_asset))
        .with_state(state)
}
