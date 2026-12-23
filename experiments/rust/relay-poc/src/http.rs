//! REST API (subset needed by the PoC): register / token rotate / pairing / healthz.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use rd_protocol::errors::ErrorCode;
use rd_protocol::PAIR_CODE_TTL_MS;

use crate::hub::{notify_session_closed, Hub};
use crate::store::{ApiError, Device, Store};
use crate::util::now_ms;
use crate::ws;

pub struct AppState {
    pub store: Arc<Store>,
    pub hub: Arc<Hub>,
    pub enroll_secret: Option<String>,
    /// host_id -> last pairing-code creation time (ms) for the 1/5 s limit.
    pub code_last_created: Mutex<HashMap<String, u64>>,
}

impl AppState {
    pub fn new(store: Store, enroll_secret: Option<String>) -> Arc<Self> {
        Arc::new(AppState {
            store: Arc::new(store),
            hub: Hub::new(),
            enroll_secret,
            code_last_created: Mutex::new(HashMap::new()),
        })
    }
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/devices/register", post(register))
        .route("/api/v1/devices/token/rotate", post(rotate_token))
        .route("/api/v1/pairing/codes", post(create_code))
        .route("/api/v1/pairing/claim", post(claim))
        .route("/api/v1/controller/pairings", get(list_pairings))
        .route("/api/v1/controller/pairings/{device_id}", delete(unpair))
        .route("/ws", get(ws::ws_handler))
        .with_state(state)
}

fn json_resp(status: u16, body: Value) -> Response {
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (code, Json(body)).into_response()
}

fn err_resp(e: ApiError) -> Response {
    json_resp(e.status, e.body())
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(|s| s.trim().to_string())
}

fn authed(state: &AppState, headers: &HeaderMap, role: &str) -> Result<Device, ApiError> {
    let token = bearer(headers)
        .ok_or_else(|| ApiError::of(ErrorCode::AuthRequired, "missing bearer token"))?;
    let dev = state
        .store
        .auth_bearer(&token)
        .ok_or_else(|| ApiError::of(ErrorCode::AuthFailed, "invalid or rotated token"))?;
    if dev.role != role {
        return Err(ApiError::of(
            ErrorCode::AuthFailed,
            "token role does not match endpoint",
        ));
    }
    Ok(dev)
}

fn parse_body(body: Result<Json<Value>, JsonRejection>) -> Result<Value, ApiError> {
    match body {
        Ok(Json(v)) if v.is_object() => Ok(v),
        Ok(_) => Err(ApiError::of(
            ErrorCode::InvalidRequest,
            "request body must be a JSON object",
        )),
        Err(e) => Err(ApiError::of(
            ErrorCode::InvalidRequest,
            format!("invalid JSON body: {e}"),
        )),
    }
}

async fn healthz(State(st): State<Arc<AppState>>) -> Response {
    json_resp(
        200,
        json!({
            "status": "ok",
            "proto": rd_protocol::PROTO_VERSION,
            "time": now_ms(),
            "devices_online": st.hub.online_count(),
        }),
    )
}

/// `POST /api/v1/devices/register` — host registration.
async fn register(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Some(secret) = &st.enroll_secret {
        let got = headers
            .get("x-enroll-secret")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if got != secret {
            return err_resp(ApiError::of(
                ErrorCode::AuthFailed,
                "invalid or missing X-Enroll-Secret",
            ));
        }
    }
    let body = match parse_body(body) {
        Ok(v) => v,
        Err(e) => return err_resp(e),
    };
    let name = match body.get("name").and_then(|v| v.as_str()) {
        Some(s) if !s.trim().is_empty() && s.chars().count() <= 64 => s.trim().to_string(),
        _ => {
            return err_resp(ApiError::of(
                ErrorCode::InvalidRequest,
                "name must be a 1..64 character string",
            ))
        }
    };
    let platform = match body.get("platform").and_then(|v| v.as_str()) {
        Some(p) if matches!(p, "windows" | "android_phone" | "android_tv") => p.to_string(),
        _ => {
            return err_resp(ApiError::of(
                ErrorCode::InvalidRequest,
                "platform must be windows|android_phone|android_tv",
            ))
        }
    };
    match st.store.register_host(&name, &platform) {
        Ok((dev, token)) => json_resp(
            201,
            json!({
                "device_id": dev.id,
                "device_token": token,
                "proto": rd_protocol::PROTO_VERSION,
                "server_time": now_ms(),
            }),
        ),
        Err(e) => err_resp(e),
    }
}

/// `POST /api/v1/devices/token/rotate` — host token rotation.
async fn rotate_token(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let host = match authed(&st, &headers, "host") {
        Ok(d) => d,
        Err(e) => return err_resp(e),
    };
    match st.store.rotate_token(&host.id) {
        Ok(Some(token)) => json_resp(
            200,
            json!({
                "device_token": token,
                "proto": rd_protocol::PROTO_VERSION,
                "server_time": now_ms(),
            }),
        ),
        Ok(None) => err_resp(ApiError::of(ErrorCode::NotFound, "host not found")),
        Err(e) => err_resp(e),
    }
}

/// `POST /api/v1/pairing/codes` — host creates a 6-digit pairing code.
async fn create_code(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let host = match authed(&st, &headers, "host") {
        Ok(d) => d,
        Err(e) => return err_resp(e),
    };
    {
        let mut map = st.code_last_created.lock().unwrap();
        let now = now_ms();
        if let Some(last) = map.get(&host.id) {
            if now.saturating_sub(*last) < 5_000 {
                return err_resp(ApiError::of(
                    ErrorCode::RateLimited,
                    "pairing code creation is limited to 1 per 5 s per device",
                ));
            }
        }
        map.insert(host.id.clone(), now);
    }
    match st.store.create_pair_code(&host.id) {
        Ok((code, expires_at)) => json_resp(
            201,
            json!({
                "code": code,
                "expires_at": expires_at,
                "ttl_s": PAIR_CODE_TTL_MS / 1000,
            }),
        ),
        Err(e) => err_resp(e),
    }
}

/// `POST /api/v1/pairing/claim` — controller claims a pairing code.
async fn claim(
    State(st): State<Arc<AppState>>,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    let body = match parse_body(body) {
        Ok(v) => v,
        Err(e) => return err_resp(e),
    };
    let code = match body.get("code").and_then(|v| v.as_str()) {
        Some(s) if s.len() == 6 && s.chars().all(|c| c.is_ascii_digit()) => s.to_string(),
        _ => {
            return err_resp(ApiError::of(
                ErrorCode::PairCodeInvalid,
                "pairing code is incorrect",
            ))
        }
    };
    let ctrl = match body.get("controller").and_then(|v| v.as_object()) {
        Some(c) => c,
        None => {
            return err_resp(ApiError::of(
                ErrorCode::InvalidRequest,
                "controller object required",
            ))
        }
    };
    let name = match ctrl.get("name").and_then(|v| v.as_str()) {
        Some(s) if !s.trim().is_empty() && s.chars().count() <= 64 => s.trim().to_string(),
        _ => {
            return err_resp(ApiError::of(
                ErrorCode::InvalidRequest,
                "controller.name must be a 1..64 character string",
            ))
        }
    };
    let platform = match ctrl.get("platform").and_then(|v| v.as_str()) {
        Some(p) if matches!(p, "web" | "ios" | "windows" | "android") => p.to_string(),
        _ => {
            return err_resp(ApiError::of(
                ErrorCode::InvalidRequest,
                "controller.platform must be web|ios|windows|android",
            ))
        }
    };
    match st.store.claim_pair_code(&code, &name, &platform) {
        Ok((controller, token, host)) => json_resp(
            200,
            json!({
                "controller_id": controller.id,
                "controller_token": token,
                "host": {"device_id": host.id, "name": host.name, "platform": host.platform},
                "proto": rd_protocol::PROTO_VERSION,
            }),
        ),
        Err(e) => err_resp(e),
    }
}

/// `GET /api/v1/controller/pairings` — list hosts paired with the controller.
async fn list_pairings(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ctrl = match authed(&st, &headers, "controller") {
        Ok(d) => d,
        Err(e) => return err_resp(e),
    };
    let rows = st.store.list_pairings(&ctrl.id);
    let out: Vec<Value> = rows
        .into_iter()
        .map(|p| {
            json!({
                "device_id": p.device_id,
                "name": p.name,
                "platform": p.platform,
                "online": st.hub.conn(&p.device_id).is_some(),
            })
        })
        .collect();
    json_resp(200, json!({ "pairings": out }))
}

/// `DELETE /api/v1/controller/pairings/{device_id}` — revoke one pairing.
async fn unpair(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(device_id): Path<String>,
) -> Response {
    let ctrl = match authed(&st, &headers, "controller") {
        Ok(d) => d,
        Err(e) => return err_resp(e),
    };
    if !st.store.unpair(&ctrl.id, &device_id) {
        return err_resp(ApiError::of(ErrorCode::NotFound, "pairing not found"));
    }
    if let Some(session) = st.hub.session_by_identity(&ctrl.id) {
        if session.host_id == device_id && st.hub.remove_session(&session.id).is_some() {
            notify_session_closed(&st.hub, &session, "rejected", Some("unpaired"));
        }
    }
    StatusCode::NO_CONTENT.into_response()
}
