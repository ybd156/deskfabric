//! HTTP surface of the relay: REST API (`/api/v1`), health, WS upgrade, security
//! headers and static hosting of the built PWA (`clients/web`).

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, Path, Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_SECURITY_POLICY, HOST, ORIGIN};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, patch, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tower_http::services::{ServeDir, ServeFile};

use rd_protocol::envelope::rest_error_body;
use rd_protocol::errors::{close_code, ErrorCode};
use rd_protocol::PROTO_VERSION;

use crate::auth;
use crate::config::{origin_of, Config};
use crate::hub::{self, notify_session_closed, Hub, Role};
use crate::limits::RateLimiter;
use crate::store::{CreateUserError, Principal, Store, User};
use crate::util::{ct_eq, random_user_token, sha256_hex, Clock};
use crate::ws;

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
img-src 'self' blob: data:; connect-src 'self' ws: wss:; worker-src 'self'; manifest-src 'self'; \
frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

pub struct AppState {
    pub config: Config,
    pub store: Arc<Store>,
    pub hub: Arc<Hub>,
    pub limiter: RateLimiter,
    pub clock: Clock,
}

impl AppState {
    pub fn new(config: Config, store: Store) -> Arc<Self> {
        let clock = store.clock();
        Self::new_with_clock(config, store, clock)
    }

    pub fn new_with_clock(config: Config, store: Store, clock: Clock) -> Arc<Self> {
        Arc::new(AppState {
            config,
            store: Arc::new(store),
            hub: Hub::new(),
            limiter: RateLimiter::new(clock.clone()),
            clock,
        })
    }

    pub fn now_ms(&self) -> u64 {
        (self.clock)()
    }

    /// Append an audit row (structured log + `audit_log` table). Never pass tokens,
    /// pairing codes, input text or frame payloads here.
    pub fn audit(
        &self,
        event: &str,
        actor_type: &str,
        actor_id: Option<&str>,
        peer_id: Option<&str>,
        ip: Option<&str>,
        detail: Value,
    ) {
        self.store
            .audit(event, actor_type, actor_id, peer_id, ip, detail);
    }

    /// Graceful shutdown: close every session (`relay_shutdown`) and every WS
    /// connection (error `SHUTDOWN` + close 4014), then audit.
    pub fn shutdown(&self) {
        for s in self.hub.sessions_snapshot() {
            if self.hub.remove_session(&s.id).is_some() {
                notify_session_closed(&self.hub, &s, "relay_shutdown", None);
                self.audit(
                    "session_close",
                    "system",
                    None,
                    None,
                    None,
                    json!({"session_id": s.id, "reason": "relay_shutdown", "detail": null}),
                );
            }
        }
        for c in self.hub.conns_snapshot() {
            hub::send_error(&c, ErrorCode::Shutdown, "relay is shutting down", None);
            c.outbox.close(close_code::SHUTDOWN, "SHUTDOWN");
        }
        self.audit("shutdown", "system", None, None, None, json!({}));
    }
}

/// Client IP for rate limiting / audit: `X-Forwarded-For` first hop when
/// `RELAY_TRUST_PROXY` is on, else the TCP peer address.
#[derive(Debug, Clone)]
pub struct ClientIp(pub String);

impl FromRequestParts<Arc<AppState>> for ClientIp {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        Ok(ClientIp(resolve_client_ip(parts, state)))
    }
}

pub fn resolve_client_ip(parts: &Parts, state: &Arc<AppState>) -> String {
    if state.config.trust_proxy {
        if let Some(xff) = parts
            .headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
        {
            if let Some(first) = xff.split(',').next().map(|s| s.trim()) {
                if !first.is_empty()
                    && first.len() <= 64
                    && first
                        .chars()
                        .all(|c| c.is_ascii_hexdigit() || c == '.' || c == ':')
                {
                    return first.to_string();
                }
            }
        }
    }
    if let Some(ConnectInfo(addr)) = parts.extensions.get::<ConnectInfo<SocketAddr>>() {
        return addr.ip().to_string();
    }
    "unknown".to_string()
}

/// Browser-origin check (SECURITY.md §4): requests without an `Origin` header
/// (non-browser clients) pass; browser origins must equal `RELAY_PUBLIC_URL`, be
/// listed in `RELAY_ALLOWED_ORIGINS`, or match the request `Host`.
pub fn origin_allowed(cfg: &Config, headers: &HeaderMap) -> bool {
    let Some(origin_hv) = headers.get(ORIGIN) else {
        return true;
    };
    let Ok(origin_raw) = origin_hv.to_str() else {
        return false;
    };
    let origin = origin_of(origin_raw);
    if origin.is_empty() || origin == "null" {
        return false;
    }
    if origin == origin_of(&cfg.public_url) {
        return true;
    }
    if cfg
        .allowed_origins
        .iter()
        .any(|o| origin_of(o) == origin)
    {
        return true;
    }
    if let Some(host) = headers.get(HOST).and_then(|v| v.to_str().ok()) {
        if let Some(authority) = origin.split("://").nth(1) {
            if authority.eq_ignore_ascii_case(host.trim()) {
                return true;
            }
        }
    }
    false
}

pub fn json_resp(status: u16, body: Value) -> Response {
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (code, Json(body)).into_response()
}

pub fn err_response(code: ErrorCode, message: &str) -> Response {
    let status = code.http_status().unwrap_or(500);
    json_resp(status, rest_error_body(code, message))
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Authenticate a REST caller by bearer token and require the given role.
fn authed(state: &AppState, headers: &HeaderMap, want_role: &str) -> Result<Principal, Response> {
    let token = bearer(headers)
        .ok_or_else(|| err_response(ErrorCode::AuthRequired, "missing bearer token"))?;
    let principal = state
        .store
        .auth_token(&token)
        .ok_or_else(|| err_response(ErrorCode::AuthFailed, "invalid or rotated token"))?;
    if principal.role() != want_role {
        return Err(err_response(
            ErrorCode::AuthFailed,
            "token role does not match endpoint",
        ));
    }
    Ok(principal)
}

/// Authenticate a relay account session (`Authorization: Bearer rdu_...`).
fn user_authed(state: &AppState, headers: &HeaderMap) -> Result<User, Response> {
    let token = bearer(headers).ok_or_else(|| {
        err_response(
            ErrorCode::AuthRequired,
            "missing bearer token (relay account login required)",
        )
    })?;
    if !token.starts_with("rdu_") {
        return Err(err_response(
            ErrorCode::AuthFailed,
            "not an account session token",
        ));
    }
    state.store.resolve_user_session(&token).ok_or_else(|| {
        err_response(
            ErrorCode::AuthFailed,
            "invalid or expired account session; please log in again",
        )
    })
}

/// Account auth for endpoints that allow anonymous use when
/// `RELAY_REQUIRE_ACCOUNT=0`: no `Authorization` header → `Ok(None)`, a present
/// header must be a valid account session.
fn optional_user(state: &AppState, headers: &HeaderMap) -> Result<Option<User>, Response> {
    if headers.get(AUTHORIZATION).is_none() {
        return Ok(None);
    }
    user_authed(state, headers).map(Some)
}

/// Browser-origin guard shared by the account endpoints (SECURITY.md §4.4).
fn origin_guard(st: &AppState, headers: &HeaderMap, ip: &str, scope: &str) -> Option<Response> {
    if origin_allowed(&st.config, headers) {
        return None;
    }
    let origin = headers
        .get(ORIGIN)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_string();
    st.audit(
        "forbidden_route",
        "anonymous",
        None,
        None,
        Some(ip),
        json!({"scope": scope, "origin": origin}),
    );
    Some(err_response(ErrorCode::Forbidden, "origin not allowed"))
}

/// Per-IP rate limit for registration / login / account endpoints.
fn auth_rate_limit(st: &AppState, ip: &str, scope: &str) -> Option<Response> {
    if st
        .limiter
        .allow(&format!("{scope}:{ip}"), st.config.auth_per_min, 60_000)
    {
        return None;
    }
    st.audit(
        "rate_limit",
        "anonymous",
        None,
        None,
        Some(ip),
        json!({"scope": scope}),
    );
    Some(err_response(
        ErrorCode::RateLimited,
        "too many account requests from this IP; try again later",
    ))
}

fn issue_user_session(st: &AppState, user: &User) -> Result<(String, u64), Response> {
    let token = random_user_token();
    let ttl_ms = st
        .config
        .session_ttl_days
        .saturating_mul(86_400_000);
    let expires_at = st.now_ms().saturating_add(ttl_ms);
    if !st
        .store
        .create_user_session(&user.user_id, &sha256_hex(&token), expires_at)
    {
        return Err(err_response(
            ErrorCode::Internal,
            "failed to create account session",
        ));
    }
    Ok((token, expires_at))
}

fn session_response(status: u16, user: &User, token: &str, expires_at: u64) -> Response {
    json_resp(
        status,
        json!({
            "user_id": user.user_id,
            "username": user.username,
            "role": user.role,
            "created_at": user.created_at,
            "user_token": token,
            "expires_at": expires_at,
            "proto": PROTO_VERSION,
        }),
    )
}

fn parse_body(body: Result<Json<Value>, JsonRejection>) -> Result<Value, Response> {
    match body {
        Ok(Json(v)) if v.is_object() => Ok(v),
        Ok(_) => Err(err_response(
            ErrorCode::InvalidRequest,
            "request body must be a JSON object",
        )),
        Err(e) => {
            if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
                Err(err_response(
                    ErrorCode::PayloadTooLarge,
                    "request body too large",
                ))
            } else {
                Err(err_response(
                    ErrorCode::InvalidRequest,
                    &format!("invalid JSON body: {e}"),
                ))
            }
        }
    }
}

/// 1..=64 chars after trimming, no control characters.
fn valid_display_name(s: &str) -> Option<String> {
    let t = s.trim();
    let n = t.chars().count();
    if n == 0 || n > 64 || t.chars().any(|c| c.is_control()) {
        None
    } else {
        Some(t.to_string())
    }
}

/// 0..=32 chars, no control characters.
fn valid_client_version(s: &str) -> Option<String> {
    let n = s.chars().count();
    if n > 32 || s.chars().any(|c| c.is_control()) {
        None
    } else {
        Some(s.to_string())
    }
}

pub fn router(state: Arc<AppState>) -> Router {
    let api = Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/devices/register", post(register))
        .route("/api/v1/devices/token/rotate", post(rotate_token))
        .route("/api/v1/auth/register", post(auth_register))
        .route("/api/v1/auth/login", post(auth_login))
        .route("/api/v1/auth/me", get(auth_me))
        .route("/api/v1/auth/logout", post(auth_logout))
        .route("/api/v1/pairing/codes", post(create_code))
        .route("/api/v1/pairing/claim", post(claim))
        .route("/api/v1/host/pairings", get(host_pairings))
        .route("/api/v1/host/pairings/{controller_id}", delete(host_unpair))
        .route("/api/v1/controller/pairings", get(controller_pairings))
        .route(
            "/api/v1/controller/pairings/{device_id}",
            delete(controller_unpair),
        )
        .route("/api/v1/controller/session", post(controller_session))
        .route("/api/v1/account/devices", get(account_devices))
        .route(
            "/api/v1/account/devices/{device_id}",
            delete(account_delete_device),
        )
        .route("/api/v1/admin/overview", get(admin_overview))
        .route("/api/v1/admin/users", get(admin_users))
        .route(
            "/api/v1/admin/users/{user_id}",
            patch(admin_patch_user).delete(admin_delete_user),
        )
        .route("/api/v1/admin/devices", get(admin_devices))
        .route(
            "/api/v1/admin/devices/{device_id}",
            delete(admin_delete_device),
        )
        .route("/api/{*rest}", any(api_not_found))
        .route("/ws", get(ws::ws_handler))
        .layer(DefaultBodyLimit::max(state.config.max_control_bytes))
        .with_state(state.clone());

    let app = match state.config.static_dir.clone() {
        Some(dir) => {
            let index = dir.join("index.html");
            api.fallback_service(ServeDir::new(&dir).fallback(ServeFile::new(index)))
        }
        None => api.fallback(static_unavailable),
    };
    app.layer(middleware::from_fn_with_state(
        state,
        security_headers,
    ))
}

async fn security_headers(
    State(st): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let static_get = matches!(req.method().as_str(), "GET" | "HEAD") && is_static_path(req.uri().path());
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    if static_get {
        // Never let an edge/browser cache serve a stale PWA shell or bundle:
        // index.html, app.js, sw.js, manifest and icons must be revalidated
        // (docs/PROTOCOL.md v1.5). API, /ws and /healthz are not affected.
        h.insert("cache-control", HeaderValue::from_static("no-cache"));
    }
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=(), payment=()"),
    );
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    if !h.contains_key(CONTENT_SECURITY_POLICY) {
        h.insert(
            CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CSP),
        );
    }
    if st.config.public_url.to_ascii_lowercase().starts_with("https://")
        && !h.contains_key("strict-transport-security")
    {
        h.insert(
            "strict-transport-security",
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    res
}

/// True for requests that may be answered by the static PWA hosting (built
/// assets + SPA fallback), i.e. everything that is not the REST API, the
/// WebSocket endpoint or the health probe.
fn is_static_path(path: &str) -> bool {
    !(path == "/api"
        || path.starts_with("/api/")
        || path == "/ws"
        || path.starts_with("/ws/")
        || path == "/healthz")
}

async fn healthz(State(st): State<Arc<AppState>>) -> Response {
    json_resp(
        200,
        json!({
            "status": "ok",
            "proto": PROTO_VERSION,
            "time": st.now_ms(),
            "devices_online": st.hub.online_count(),
        }),
    )
}

async fn api_not_found() -> Response {
    err_response(ErrorCode::NotFound, "unknown API endpoint")
}

async fn static_unavailable() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"error": {"code": "NOT_FOUND", "message": "PWA static files are not installed (clients/web missing)", "retryable": false}})),
    )
        .into_response()
}

/// `POST /api/v1/devices/register` — host registration (§4.2).
async fn register(
    State(st): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    if !st
        .limiter
        .allow(&format!("register:{ip}"), st.config.register_per_min, 60_000)
    {
        st.audit(
            "rate_limit",
            "anonymous",
            None,
            None,
            Some(&ip),
            json!({"scope": "register"}),
        );
        return err_response(
            ErrorCode::RateLimited,
            "registration rate limit exceeded for this IP",
        );
    }

    if let Some(secret) = &st.config.enroll_secret {
        let got = headers
            .get("x-enroll-secret")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !ct_eq(sha256_hex(got).as_bytes(), sha256_hex(secret).as_bytes()) {
            return err_response(
                ErrorCode::Forbidden,
                "invalid or missing X-Enroll-Secret",
            );
        }
    }

    // Relay accounts: when required, registration must carry an account session;
    // otherwise a valid account session is optional and binds ownership.
    let owner = if st.config.require_account {
        match user_authed(&st, &headers) {
            Ok(u) => Some(u),
            Err(e) => return e,
        }
    } else {
        match optional_user(&st, &headers) {
            Ok(u) => u,
            Err(e) => return e,
        }
    };
    if let Some(u) = &owner {
        if st.store.count_hosts_for_user(&u.user_id) >= st.config.max_hosts_per_user as i64 {
            return err_response(
                ErrorCode::Forbidden,
                "host limit reached for this account",
            );
        }
    }

    let body = match parse_body(body) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let name = match body.get("name").and_then(|v| v.as_str()).and_then(valid_display_name) {
        Some(n) => n,
        None => {
            return err_response(
                ErrorCode::InvalidRequest,
                "name must be a 1..64 character string without control characters",
            )
        }
    };
    let platform = match body.get("platform").and_then(|v| v.as_str()) {
        Some(p) if matches!(p, "windows" | "android_phone" | "android_tv") => p.to_string(),
        _ => {
            return err_response(
                ErrorCode::InvalidRequest,
                "platform must be windows|android_phone|android_tv",
            )
        }
    };
    let client_version = match body.get("client_version") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => match valid_client_version(s) {
            Some(v) => v,
            None => {
                return err_response(
                    ErrorCode::InvalidRequest,
                    "client_version must be at most 32 characters without control characters",
                )
            }
        },
        Some(_) => {
            return err_response(ErrorCode::InvalidRequest, "client_version must be a string")
        }
    };

    match st.store.register_host_for_user(
        &name,
        &platform,
        &client_version,
        owner.as_ref().map(|u| u.user_id.as_str()),
    ) {
        Ok((host, token)) => {
            st.audit(
                "register",
                "host",
                Some(&host.device_id),
                None,
                Some(&ip),
                json!({
                    "platform": host.platform,
                    "client_version": host.client_version,
                    "user_id": owner.as_ref().map(|u| u.user_id.as_str()),
                }),
            );
            json_resp(
                201,
                json!({
                    "device_id": host.device_id,
                    "device_token": token,
                    "proto": PROTO_VERSION,
                    "server_time": st.now_ms(),
                }),
            )
        }
        Err(e) => err_response(e, "failed to register device"),
    }
}

/// `POST /api/v1/devices/token/rotate` — rotate the host token; the old token and
/// any WS connection authenticated with it are invalidated immediately (§4.3).
async fn rotate_token(
    State(st): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> Response {
    let host = match authed(&st, &headers, "host") {
        Ok(Principal::Host(h)) => h,
        Ok(_) => unreachable!(),
        Err(e) => return e,
    };
    let Some(token) = st.store.rotate_token(&host.device_id) else {
        return err_response(ErrorCode::NotFound, "host not found");
    };
    st.audit(
        "token_rotate",
        "host",
        Some(&host.device_id),
        None,
        Some(&ip),
        json!({}),
    );

    // Kick the connection authenticated with the old token (close 4002) and end its
    // sessions immediately.
    if let Some(conn) = st.hub.conn(&host.device_id) {
        hub::send_error(
            &conn,
            ErrorCode::AuthFailed,
            "token rotated; reconnect with the new token",
            None,
        );
        conn.outbox
            .close(close_code::AUTH_FAILED, "AUTH_FAILED: token rotated");
    }
    end_sessions_for(&st, &host.device_id, "host_disconnected", Some("token_rotated"), &ip);

    json_resp(
        200,
        json!({
            "device_id": host.device_id,
            "device_token": token,
            "proto": PROTO_VERSION,
            "server_time": st.now_ms(),
        }),
    )
}

/// `POST /api/v1/pairing/codes` — host creates a 6-digit pairing code (§4.4).
async fn create_code(
    State(st): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> Response {
    let host = match authed(&st, &headers, "host") {
        Ok(Principal::Host(h)) => h,
        Ok(_) => unreachable!(),
        Err(e) => return e,
    };
    let key_short = format!("code:5s:{}", host.device_id);
    let key_hour = format!("code:1h:{}", host.device_id);
    let ok = st.limiter.check(
        &key_short,
        1,
        st.config.code_min_interval_ms,
    ) && st
        .limiter
        .check(&key_hour, st.config.code_hourly, 3_600_000);
    if !ok {
        st.audit(
            "rate_limit",
            "host",
            Some(&host.device_id),
            None,
            Some(&ip),
            json!({"scope": "pair_code_create"}),
        );
        return err_response(
            ErrorCode::RateLimited,
            "pairing code creation is rate limited (1 per 5 s, 10 per hour)",
        );
    }
    st.limiter.record(&key_short);
    st.limiter.record(&key_hour);

    match st.store.create_pair_code(&host.device_id, st.config.pair_code_ttl_ms) {
        Ok((code, expires_at)) => {
            st.audit(
                "pair_code_create",
                "host",
                Some(&host.device_id),
                None,
                Some(&ip),
                json!({"expires_at": expires_at}),
            );
            json_resp(
                201,
                json!({
                    "code": code,
                    "expires_at": expires_at,
                    "ttl_s": st.config.pair_code_ttl_ms / 1000,
                }),
            )
        }
        Err(e) => err_response(e, "failed to create pairing code"),
    }
}

fn claim_err_message(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::PairCodeInvalid => "pairing code is incorrect",
        ErrorCode::PairCodeExpired => "pairing code has expired",
        ErrorCode::PairCodeUsed => "pairing code has already been used",
        ErrorCode::PairAttemptsExceeded => "pairing code attempt limit exceeded",
        _ => "failed to claim pairing code",
    }
}

/// `POST /api/v1/pairing/claim` — controller redeems a pairing code (§4.5).
async fn claim(
    State(st): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    if !origin_allowed(&st.config, &headers) {
        let origin = headers
            .get(ORIGIN)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_string();
        st.audit(
            "forbidden_route",
            "anonymous",
            None,
            None,
            Some(&ip),
            json!({"scope": "pairing/claim", "origin": origin}),
        );
        return err_response(ErrorCode::Forbidden, "origin not allowed");
    }
    if !st
        .limiter
        .allow(&format!("claim:{ip}"), st.config.claim_per_min, 60_000)
    {
        st.audit(
            "rate_limit",
            "anonymous",
            None,
            None,
            Some(&ip),
            json!({"scope": "pairing/claim"}),
        );
        return err_response(
            ErrorCode::RateLimited,
            "pairing claim rate limit exceeded for this IP",
        );
    }

    // Relay accounts: when required, a claim must carry an account session and
    // the target host must belong to that account (or be unowned / legacy).
    let user = if st.config.require_account {
        match user_authed(&st, &headers) {
            Ok(u) => Some(u),
            Err(e) => return e,
        }
    } else {
        match optional_user(&st, &headers) {
            Ok(u) => u,
            Err(e) => return e,
        }
    };

    let body = match parse_body(body) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let code = match body.get("code").and_then(|v| v.as_str()) {
        Some(s) if s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit()) => s.to_string(),
        _ => {
            st.audit(
                "pair_code_claim_fail",
                "anonymous",
                None,
                None,
                Some(&ip),
                json!({"reason": "PAIR_CODE_INVALID"}),
            );
            return err_response(ErrorCode::PairCodeInvalid, claim_err_message(ErrorCode::PairCodeInvalid));
        }
    };
    let Some(ctrl) = body.get("controller").and_then(|v| v.as_object()) else {
        return err_response(ErrorCode::InvalidRequest, "controller object required");
    };
    let Some(name) = ctrl.get("name").and_then(|v| v.as_str()).and_then(valid_display_name) else {
        return err_response(
            ErrorCode::InvalidRequest,
            "controller.name must be a 1..64 character string without control characters",
        );
    };
    let platform = match ctrl.get("platform").and_then(|v| v.as_str()) {
        Some(p) if matches!(p, "web" | "ios" | "windows" | "android" | "android_tv") => p.to_string(),
        _ => {
            return err_response(
                ErrorCode::InvalidRequest,
                "controller.platform must be web|ios|windows|android|android_tv",
            )
        }
    };

    match st
        .store
        .claim_pair_code_for_user(
            &code,
            &name,
            &platform,
            st.config.pair_max_attempts,
            user.as_ref().map(|u| u.user_id.as_str()),
        )
    {
        Ok(claimed) => {
            st.audit(
                "pair_code_claim_ok",
                "controller",
                Some(&claimed.controller.controller_id),
                Some(&claimed.host.device_id),
                Some(&ip),
                json!({
                    "controller_platform": claimed.controller.platform,
                    "host_platform": claimed.host.platform,
                    "user_id": user.as_ref().map(|u| u.user_id.as_str()),
                }),
            );
            json_resp(
                200,
                json!({
                    "controller_id": claimed.controller.controller_id,
                    "controller_token": claimed.controller_token,
                    "host": {
                        "device_id": claimed.host.device_id,
                        "name": claimed.host.name,
                        "platform": claimed.host.platform,
                    },
                    "proto": PROTO_VERSION,
                }),
            )
        }
        Err(code) => {
            st.audit(
                "pair_code_claim_fail",
                "anonymous",
                None,
                None,
                Some(&ip),
                json!({"reason": code.as_str()}),
            );
            err_response(code, claim_err_message(code))
        }
    }
}

fn is_online_as(st: &AppState, id: &str, role: Role) -> bool {
    st.hub
        .conn(id)
        .map(|c| c.role == role)
        .unwrap_or(false)
}

/// `GET /api/v1/host/pairings` — controllers paired with this host.
async fn host_pairings(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let host = match authed(&st, &headers, "host") {
        Ok(Principal::Host(h)) => h,
        Ok(_) => unreachable!(),
        Err(e) => return e,
    };
    let out: Vec<Value> = st
        .store
        .list_host_pairings(&host.device_id)
        .into_iter()
        .map(|p| {
            json!({
                "controller_id": p.controller_id,
                "name": p.name,
                "platform": p.platform,
                "paired_at": p.paired_at,
                "online": is_online_as(&st, &p.controller_id, Role::Controller),
            })
        })
        .collect();
    json_resp(200, json!({ "controllers": out }))
}

/// `GET /api/v1/controller/pairings` — hosts paired with this controller.
async fn controller_pairings(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let ctrl = match authed(&st, &headers, "controller") {
        Ok(Principal::Controller(c)) => c,
        Ok(_) => unreachable!(),
        Err(e) => return e,
    };
    struct Entry {
        device_id: String,
        name: String,
        platform: String,
        paired_at: Option<u64>,
        online: bool,
        source: &'static str,
    }
    let mut entries: Vec<Entry> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Explicit pairings win over account ownership on dedupe, and sort first.
    for p in st.store.list_controller_pairings(&ctrl.controller_id) {
        if seen.insert(p.device_id.clone()) {
            entries.push(Entry {
                online: is_online_as(&st, &p.device_id, Role::Host),
                device_id: p.device_id,
                name: p.name,
                platform: p.platform,
                paired_at: Some(p.paired_at),
                source: "pairing",
            });
        }
    }
    if let Some(user_id) = &ctrl.user_id {
        for h in st.store.list_account_hosts(user_id) {
            if seen.insert(h.device_id.clone()) {
                entries.push(Entry {
                    online: is_online_as(&st, &h.device_id, Role::Host),
                    device_id: h.device_id,
                    name: h.name,
                    platform: h.platform,
                    paired_at: None,
                    source: "account",
                });
            }
        }
    }
    entries.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.device_id.cmp(&b.device_id))
    });
    let out: Vec<Value> = entries
        .into_iter()
        .map(|e| {
            json!({
                "device_id": e.device_id,
                "name": e.name,
                "platform": e.platform,
                "paired_at": e.paired_at,
                "online": e.online,
                "source": e.source,
            })
        })
        .collect();
    json_resp(200, json!({ "hosts": out }))
}

/// Close the PENDING/ACTIVE session between a host and a controller after an
/// unpair (reason `rejected`, detail `unpaired`) and audit it.
fn close_session_between(st: &AppState, device_id: &str, controller_id: &str, ip: &str) {
    if let Some(s) = st.hub.session_between(device_id, controller_id) {
        if st.hub.remove_session(&s.id).is_some() {
            notify_session_closed(&st.hub, &s, "rejected", Some("unpaired"));
            st.audit(
                "session_close",
                "system",
                None,
                None,
                Some(ip),
                json!({"session_id": s.id, "reason": "rejected", "detail": "unpaired"}),
            );
        }
    }
}

/// `DELETE /api/v1/host/pairings/{controller_id}` — host revokes a controller.
async fn host_unpair(
    State(st): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(controller_id): Path<String>,
) -> Response {
    let host = match authed(&st, &headers, "host") {
        Ok(Principal::Host(h)) => h,
        Ok(_) => unreachable!(),
        Err(e) => return e,
    };
    if !st.store.unpair(&host.device_id, &controller_id) {
        return err_response(ErrorCode::NotFound, "pairing not found");
    }
    close_session_between(&st, &host.device_id, &controller_id, &ip);
    st.audit(
        "unpair",
        "host",
        Some(&host.device_id),
        Some(&controller_id),
        Some(&ip),
        json!({}),
    );
    StatusCode::NO_CONTENT.into_response()
}

/// `DELETE /api/v1/controller/pairings/{device_id}` — controller drops a host.
async fn controller_unpair(
    State(st): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(device_id): Path<String>,
) -> Response {
    let ctrl = match authed(&st, &headers, "controller") {
        Ok(Principal::Controller(c)) => c,
        Ok(_) => unreachable!(),
        Err(e) => return e,
    };
    if !st.store.unpair(&device_id, &ctrl.controller_id) {
        return err_response(ErrorCode::NotFound, "pairing not found");
    }
    close_session_between(&st, &device_id, &ctrl.controller_id, &ip);
    st.audit(
        "unpair",
        "controller",
        Some(&ctrl.controller_id),
        Some(&device_id),
        Some(&ip),
        json!({}),
    );
    StatusCode::NO_CONTENT.into_response()
}

/// Remove and close every session bound to `identity`, notifying the peer with
/// `session.closed{reason, detail}` and auditing each close.
pub(crate) fn end_sessions_for(
    st: &AppState,
    identity: &str,
    reason: &str,
    detail: Option<&str>,
    ip: &str,
) {
    for s in st.hub.take_sessions_for(identity) {
        notify_session_closed(&st.hub, &s, reason, detail);
        st.audit(
            "session_close",
            "system",
            None,
            None,
            Some(ip),
            json!({"session_id": s.id, "reason": reason, "detail": detail}),
        );
    }
}

// ---------------------------------------------------------------------------
// Relay accounts: register / login / me / logout
// ---------------------------------------------------------------------------

/// `POST /api/v1/auth/register` — create an account and return a session token.
async fn auth_register(
    State(st): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Some(r) = origin_guard(&st, &headers, &ip, "auth/register") {
        return r;
    }
    if let Some(r) = auth_rate_limit(&st, &ip, "auth_register") {
        return r;
    }
    if !st.config.allow_registration {
        return err_response(
            ErrorCode::Forbidden,
            "account registration is disabled on this relay",
        );
    }
    let body = match parse_body(body) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let username = match body
        .get("username")
        .and_then(|v| v.as_str())
        .and_then(auth::normalize_username)
    {
        Some(u) => u,
        None => {
            return err_response(
                ErrorCode::InvalidRequest,
                "username must be 3..32 chars of lowercase letters, digits, '_', '.', '-' and start with a letter or digit",
            )
        }
    };
    let password = match body.get("password").and_then(|v| v.as_str()) {
        Some(p) if auth::valid_password(p) => p.to_string(),
        _ => {
            return err_response(
                ErrorCode::InvalidRequest,
                "password must be 8..128 characters without control characters",
            )
        }
    };
    if let Some(expected) = &st.config.signup_code {
        let got = body
            .get("signup_code")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !ct_eq(sha256_hex(got).as_bytes(), sha256_hex(expected).as_bytes()) {
            st.audit(
                "user_register_fail",
                "anonymous",
                None,
                None,
                Some(&ip),
                json!({"reason": "signup_code"}),
            );
            return err_response(ErrorCode::Forbidden, "invalid or missing signup code");
        }
    }
    let hash = match auth::hash_password(&password) {
        Ok(h) => h,
        Err(e) => return err_response(e, "failed to hash password"),
    };
    let role = if st.store.count_users() == 0 || !st.store.has_admin() {
        "admin"
    } else if st.config.admin_username.as_deref() == Some(username.as_str()) {
        "admin"
    } else {
        "user"
    };
    let user = match st.store.create_user(&username, &hash, role) {
        Ok(u) => u,
        Err(CreateUserError::Taken) => {
            return json_resp(
                409,
                rest_error_body(ErrorCode::InvalidRequest, "username is already taken"),
            )
        }
        Err(CreateUserError::Internal) => {
            return err_response(ErrorCode::Internal, "failed to create account")
        }
    };
    match issue_user_session(&st, &user) {
        Ok((token, expires_at)) => {
            st.audit(
                "user_register",
                "user",
                Some(&user.user_id),
                None,
                Some(&ip),
                json!({"username": user.username, "role": user.role}),
            );
            session_response(201, &user, &token, expires_at)
        }
        Err(r) => r,
    }
}

/// `POST /api/v1/auth/login` — exchange username + password for a session token.
async fn auth_login(
    State(st): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Some(r) = origin_guard(&st, &headers, &ip, "auth/login") {
        return r;
    }
    if let Some(r) = auth_rate_limit(&st, &ip, "auth_login") {
        return r;
    }
    let body = match parse_body(body) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let username_raw = body.get("username").and_then(|v| v.as_str()).unwrap_or("");
    let password = body.get("password").and_then(|v| v.as_str()).unwrap_or("");
    let found = auth::normalize_username(username_raw)
        .and_then(|u| st.store.get_user_credentials(&u));
    let invalid = || err_response(ErrorCode::AuthFailed, "invalid username or password");
    let Some((user, hash, disabled)) = found else {
        st.audit(
            "login_fail",
            "anonymous",
            None,
            None,
            Some(&ip),
            json!({"reason": "unknown_user"}),
        );
        return invalid();
    };
    if disabled {
        return err_response(ErrorCode::Forbidden, "account is disabled");
    }
    if !auth::verify_password(password, &hash) {
        st.audit(
            "login_fail",
            "user",
            Some(&user.user_id),
            None,
            Some(&ip),
            json!({"reason": "bad_password"}),
        );
        return invalid();
    }
    match issue_user_session(&st, &user) {
        Ok((token, expires_at)) => {
            st.audit(
                "login",
                "user",
                Some(&user.user_id),
                None,
                Some(&ip),
                json!({"username": user.username}),
            );
            session_response(200, &user, &token, expires_at)
        }
        Err(r) => r,
    }
}

/// `GET /api/v1/auth/me` — who is this account session?
async fn auth_me(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    match user_authed(&st, &headers) {
        Ok(u) => json_resp(
            200,
            json!({
                "user_id": u.user_id,
                "username": u.username,
                "role": u.role,
                "created_at": u.created_at,
                "proto": PROTO_VERSION,
            }),
        ),
        Err(r) => r,
    }
}

/// `POST /api/v1/auth/logout` — revoke the presented account session.
async fn auth_logout(
    State(st): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> Response {
    if let Some(r) = origin_guard(&st, &headers, &ip, "auth/logout") {
        return r;
    }
    let user = match user_authed(&st, &headers) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Some(token) = bearer(&headers) {
        st.store.delete_user_session(&token);
    }
    st.audit(
        "logout",
        "user",
        Some(&user.user_id),
        None,
        Some(&ip),
        json!({}),
    );
    json_resp(200, json!({"ok": true}))
}

// ---------------------------------------------------------------------------
// Controller sessions bound to an account + account device management
// ---------------------------------------------------------------------------

const CONTROLLER_PLATFORMS: [&str; 5] = ["web", "ios", "windows", "android", "android_tv"];

/// `POST /api/v1/controller/session` — create a controller credential bound to
/// the calling account, or rotate the token of the caller's existing controller
/// when `controller_id` (the server-generated `ctl_…` id) is presented.
async fn controller_session(
    State(st): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Some(r) = origin_guard(&st, &headers, &ip, "controller/session") {
        return r;
    }
    if let Some(r) = auth_rate_limit(&st, &ip, "controller_session") {
        return r;
    }
    let user = match user_authed(&st, &headers) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let body = match parse_body(body) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let name = match body.get("name") {
        None | Some(Value::Null) => "Controller".to_string(),
        Some(Value::String(s)) => match valid_display_name(s) {
            Some(n) => n,
            None => {
                return err_response(
                    ErrorCode::InvalidRequest,
                    "name must be a 1..64 character string without control characters",
                )
            }
        },
        Some(_) => return err_response(ErrorCode::InvalidRequest, "name must be a string"),
    };
    let platform = match body.get("platform").and_then(|v| v.as_str()) {
        Some(p) if CONTROLLER_PLATFORMS.contains(&p) => p.to_string(),
        _ => {
            return err_response(
                ErrorCode::InvalidRequest,
                "platform must be web|ios|windows|android|android_tv",
            )
        }
    };
    // Optional client-held identity: present the id returned by a previous
    // call to rotate *that* controller's token. Identity is the generated id,
    // never the display name (two devices may share a name).
    let requested_id: Option<String> = match body.get("controller_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.starts_with("ctl_") && s.len() <= 48 => Some(s.clone()),
        Some(_) => {
            return err_response(
                ErrorCode::InvalidRequest,
                "controller_id must be a ctl_... controller id",
            )
        }
    };
    match st
        .store
        .create_or_rotate_controller_for_user(
            &user.user_id,
            requested_id.as_deref(),
            &name,
            &platform,
        )
    {
        Ok((ctrl, token)) => {
            st.audit(
                "controller_session",
                "controller",
                Some(&ctrl.controller_id),
                Some(&user.user_id),
                Some(&ip),
                json!({
                    "platform": ctrl.platform,
                    "name": ctrl.name,
                    "user_id": user.user_id,
                    "rotated": requested_id.is_some(),
                }),
            );
            json_resp(
                201,
                json!({
                    "controller_id": ctrl.controller_id,
                    "controller_token": token,
                    "proto": PROTO_VERSION,
                }),
            )
        }
        Err(e) => err_response(e, "failed to create controller session"),
    }
}

/// `GET /api/v1/account/devices` — active hosts owned by the calling account.
async fn account_devices(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let user = match user_authed(&st, &headers) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let mut rows = st.store.list_account_devices(&user.user_id);
    rows.sort_by(|a, b| {
        let ao = is_online_as(&st, &a.device_id, Role::Host);
        let bo = is_online_as(&st, &b.device_id, Role::Host);
        bo.cmp(&ao)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.device_id.cmp(&b.device_id))
    });
    let devices: Vec<Value> = rows
        .into_iter()
        .map(|d| {
            json!({
                "device_id": d.device_id,
                "name": d.name,
                "platform": d.platform,
                "client_version": d.client_version,
                "online": is_online_as(&st, &d.device_id, Role::Host),
                "last_seen_at": d.last_seen_at,
                "created_at": d.created_at,
                "paired_controllers": d.paired_controllers,
            })
        })
        .collect();
    json_resp(200, json!({ "devices": devices }))
}

/// Kick a live WS connection whose token was revoked (error AUTH_FAILED, close 4002).
fn kick_revoked_conn(st: &AppState, identity: &str, message: &str) {
    if let Some(conn) = st.hub.conn(identity) {
        hub::send_error(&conn, ErrorCode::AuthFailed, message, None);
        conn.outbox.close(close_code::AUTH_FAILED, "AUTH_FAILED: token revoked");
    }
}

/// Shared revoke side effects for account/admin device deletion.
fn finish_device_revoke(
    st: &AppState,
    device_id: &str,
    paired_controllers: &[String],
    ip: &str,
    reason: &str,
) {
    for cid in paired_controllers {
        close_session_between(st, device_id, cid, ip);
    }
    end_sessions_for(st, device_id, "host_disconnected", Some(reason), ip);
    kick_revoked_conn(st, device_id, "device revoked; reconnect is not possible");
}

/// `DELETE /api/v1/account/devices/{device_id}` — revoke one of the account's hosts.
async fn account_delete_device(
    State(st): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(device_id): Path<String>,
) -> Response {
    if let Some(r) = origin_guard(&st, &headers, &ip, "account/devices/delete") {
        return r;
    }
    let user = match user_authed(&st, &headers) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(paired) = st.store.revoke_device_for_user(&user.user_id, &device_id) else {
        return err_response(ErrorCode::NotFound, "device not found");
    };
    finish_device_revoke(&st, &device_id, &paired, &ip, "device_removed");
    st.audit(
        "account_device_delete",
        "account",
        Some(&user.user_id),
        Some(&device_id),
        Some(&ip),
        json!({}),
    );
    StatusCode::NO_CONTENT.into_response()
}

// ---------------------------------------------------------------------------
// Admin (role=admin accounts only)
// ---------------------------------------------------------------------------

/// Account auth + admin role check: missing/expired token → 401, non-admin → 403.
fn admin_authed(st: &AppState, headers: &HeaderMap) -> Result<User, Response> {
    let user = user_authed(st, headers)?;
    if !user.is_admin() {
        return Err(err_response(ErrorCode::Forbidden, "admin role required"));
    }
    Ok(user)
}

/// `GET /api/v1/admin/overview`
async fn admin_overview(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(r) = admin_authed(&st, &headers) {
        return r;
    }
    let online_devices = st
        .hub
        .conns_snapshot()
        .into_iter()
        .filter(|c| c.role == Role::Host)
        .count();
    json_resp(
        200,
        json!({
            "users": st.store.count_users(),
            "devices": st.store.count_active_devices(),
            "online_devices": online_devices,
            "controllers": st.store.count_active_controllers(),
            "active_sessions": st.hub.sessions_snapshot().len(),
        }),
    )
}

/// `GET /api/v1/admin/users`
async fn admin_users(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(r) = admin_authed(&st, &headers) {
        return r;
    }
    let users: Vec<Value> = st
        .store
        .list_admin_users()
        .into_iter()
        .map(|u| {
            json!({
                "user_id": u.user_id,
                "username": u.username,
                "role": u.role,
                "disabled": u.disabled,
                "created_at": u.created_at,
                "devices": u.devices,
                "controllers": u.controllers,
            })
        })
        .collect();
    json_resp(200, json!({ "users": users }))
}

/// `PATCH /api/v1/admin/users/{user_id}` — enable/disable an account.
async fn admin_patch_user(
    State(st): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(user_id): Path<String>,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    if let Some(r) = origin_guard(&st, &headers, &ip, "admin/users/patch") {
        return r;
    }
    let admin = match admin_authed(&st, &headers) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let body = match parse_body(body) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let disabled = match body.get("disabled").and_then(|v| v.as_bool()) {
        Some(b) => b,
        None => return err_response(ErrorCode::InvalidRequest, "disabled must be a boolean"),
    };
    if disabled && user_id == admin.user_id {
        return err_response(ErrorCode::InvalidRequest, "cannot disable your own account");
    }
    let Some(now_disabled) = st.store.set_user_disabled(&user_id, disabled) else {
        return err_response(ErrorCode::NotFound, "user not found");
    };
    let event = if disabled {
        "admin_user_disable"
    } else {
        "admin_user_enable"
    };
    st.audit(
        event,
        "account",
        Some(&admin.user_id),
        Some(&user_id),
        Some(&ip),
        json!({"disabled": now_disabled}),
    );
    json_resp(200, json!({ "user_id": user_id, "disabled": now_disabled }))
}

/// `DELETE /api/v1/admin/users/{user_id}` — delete an account and everything it owns.
async fn admin_delete_user(
    State(st): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Response {
    if let Some(r) = origin_guard(&st, &headers, &ip, "admin/users/delete") {
        return r;
    }
    let admin = match admin_authed(&st, &headers) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if user_id == admin.user_id {
        return err_response(ErrorCode::InvalidRequest, "cannot delete your own account");
    }
    let Some((devices, controllers)) = st.store.delete_user_cascade(&user_id) else {
        return err_response(ErrorCode::NotFound, "user not found");
    };
    for device_id in &devices {
        end_sessions_for(&st, device_id, "host_disconnected", Some("account_deleted"), &ip);
        kick_revoked_conn(&st, device_id, "device deleted with its account");
    }
    for controller_id in &controllers {
        end_sessions_for(
            &st,
            controller_id,
            "controller_disconnected",
            Some("account_deleted"),
            &ip,
        );
        kick_revoked_conn(&st, controller_id, "controller deleted with its account");
    }
    st.audit(
        "admin_user_delete",
        "account",
        Some(&admin.user_id),
        Some(&user_id),
        Some(&ip),
        json!({"devices": devices.len(), "controllers": controllers.len()}),
    );
    StatusCode::NO_CONTENT.into_response()
}

/// `GET /api/v1/admin/devices`
async fn admin_devices(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(r) = admin_authed(&st, &headers) {
        return r;
    }
    let devices: Vec<Value> = st
        .store
        .list_admin_devices()
        .into_iter()
        .map(|d| {
            json!({
                "device_id": d.device_id,
                "name": d.name,
                "platform": d.platform,
                "client_version": d.client_version,
                "online": is_online_as(&st, &d.device_id, Role::Host),
                "owner_user_id": d.owner_user_id,
                "owner_username": d.owner_username,
                "last_seen_at": d.last_seen_at,
                "created_at": d.created_at,
            })
        })
        .collect();
    json_resp(200, json!({ "devices": devices }))
}

/// `DELETE /api/v1/admin/devices/{device_id}` — revoke any device (no ownership check).
async fn admin_delete_device(
    State(st): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(device_id): Path<String>,
) -> Response {
    if let Some(r) = origin_guard(&st, &headers, &ip, "admin/devices/delete") {
        return r;
    }
    let admin = match admin_authed(&st, &headers) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(paired) = st.store.revoke_device(&device_id) else {
        return err_response(ErrorCode::NotFound, "device not found");
    };
    finish_device_revoke(&st, &device_id, &paired, &ip, "device_removed");
    st.audit(
        "admin_device_delete",
        "account",
        Some(&admin.user_id),
        Some(&device_id),
        Some(&ip),
        json!({}),
    );
    StatusCode::NO_CONTENT.into_response()
}
