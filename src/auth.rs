use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, COOKIE, SET_COOKIE};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::config::{hash_password, save_config, verify_password};
use crate::AppState;

pub const SESSION_COOKIE_NAME: &str = "gs_session";
const MAX_SESSIONS: usize = 64;

#[derive(Default)]
pub struct SessionStore {
    sessions: RwLock<HashMap<String, Instant>>,
    failed_attempts: RwLock<Vec<Instant>>,
}

impl SessionStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn create(&self, ttl: Duration) -> String {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        let token = hex::encode(bytes);

        let now = Instant::now();
        let expires = now + ttl;
        let mut map = self.sessions.write().await;
        map.retain(|_, exp| *exp > now);
        if map.len() >= MAX_SESSIONS {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, exp)| *exp)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        map.insert(token.clone(), expires);
        token
    }

    pub async fn validate(&self, token: &str) -> bool {
        let now = Instant::now();
        let map = self.sessions.read().await;
        matches!(map.get(token), Some(exp) if *exp > now)
    }

    pub async fn remove(&self, token: &str) {
        let mut map = self.sessions.write().await;
        map.remove(token);
    }

    pub async fn clear_except(&self, keep_token: Option<&str>) {
        let mut map = self.sessions.write().await;
        match keep_token {
            Some(t) => map.retain(|k, _| k == t),
            None => map.clear(),
        }
    }

    pub async fn check_rate_limit(&self) -> bool {
        let cutoff = Instant::now() - Duration::from_secs(60);
        let mut attempts = self.failed_attempts.write().await;
        attempts.retain(|t| *t > cutoff);
        attempts.len() < 12
    }

    pub async fn record_failed_attempt(&self) {
        let mut attempts = self.failed_attempts.write().await;
        attempts.push(Instant::now());
    }
}

pub fn extract_token_from_headers(headers: &axum::http::HeaderMap) -> Option<String> {
    if let Some(cookie_hdr) = headers.get(COOKIE).and_then(|v| v.to_str().ok()) {
        for part in cookie_hdr.split(';') {
            let trimmed = part.trim();
            if let Some(val) = trimmed.strip_prefix(&format!("{}=", SESSION_COOKIE_NAME)) {
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    if let Some(auth_hdr) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(val) = auth_hdr.strip_prefix("Bearer ") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub async fn require_auth(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    let token = extract_token_from_headers(request.headers());
    if let Some(t) = token {
        if state.sessions.validate(&t).await {
            return next.run(request).await;
        }
    }
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({ "error": "Nicht angemeldet." })),
    )
        .into_response()
}

#[derive(Serialize)]
pub struct AuthStatusResponse {
    pub authenticated: bool,
}

pub async fn auth_status(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
) -> Json<AuthStatusResponse> {
    let authenticated = match extract_token_from_headers(&headers) {
        Some(t) => state.sessions.validate(&t).await,
        None => false,
    };
    Json(AuthStatusResponse { authenticated })
}

#[derive(Deserialize)]
pub struct LoginRequest {
    pub password: String,
}

pub async fn login(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<LoginRequest>,
) -> Response {
    if !state.sessions.check_rate_limit().await {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({ "error": "Zu viele Fehlversuche. Bitte 1 Minute warten." })),
        )
            .into_response();
    }

    let (stored_hash, ttl_hours) = {
        let cfg = state.config.read().await;
        (cfg.password_hash.clone(), cfg.session_ttl_hours)
    };

    let pw = payload.password;
    let valid = tokio::task::spawn_blocking(move || verify_password(&pw, &stored_hash))
        .await
        .unwrap_or(false);

    if !valid {
        state.sessions.record_failed_attempt().await;
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Falsches Passwort." })),
        )
            .into_response();
    }

    let ttl = Duration::from_secs(ttl_hours.max(1) * 3600);
    let token = state.sessions.create(ttl).await;
    let cookie = format!(
        "{}={}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}",
        SESSION_COOKIE_NAME,
        token,
        ttl.as_secs()
    );

    let mut resp = Json(serde_json::json!({ "ok": true })).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(SET_COOKIE, val);
    }
    resp
}

pub async fn logout(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Some(t) = extract_token_from_headers(&headers) {
        state.sessions.remove(&t).await;
    }
    let cookie = format!(
        "{}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0",
        SESSION_COOKIE_NAME
    );
    let mut resp = Json(serde_json::json!({ "ok": true })).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(SET_COOKIE, val);
    }
    resp
}

#[derive(Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

pub async fn change_password(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<ChangePasswordRequest>,
) -> Response {
    if payload.new_password.len() < 6 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Neues Passwort muss mindestens 6 Zeichen lang sein." })),
        )
            .into_response();
    }

    let stored_hash = {
        let cfg = state.config.read().await;
        cfg.password_hash.clone()
    };

    let current_pw = payload.current_password;
    let new_pw = payload.new_password;

    let result = tokio::task::spawn_blocking(move || {
        if !verify_password(&current_pw, &stored_hash) {
            return None;
        }
        Some(hash_password(&new_pw))
    })
    .await
    .unwrap_or(None);

    let Some(new_hash) = result else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Aktuelles Passwort ist falsch." })),
        )
            .into_response();
    };

    {
        let mut cfg = state.config.write().await;
        cfg.password_hash = new_hash;
        if let Err(e) = save_config(&state.config_path, &cfg) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e })),
            )
                .into_response();
        }
    }

    let current_token = extract_token_from_headers(&headers);
    state.sessions.clear_except(current_token.as_deref()).await;

    Json(serde_json::json!({ "ok": true })).into_response()
}
