//! WebSocket endpoint: hello auth, heartbeat, session lifecycle, frame routing,
//! input validation/forwarding/rate-limit, mode/stream control and audit logging.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::header::ORIGIN;
use axum::http::HeaderMap;
use axum::response::Response;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Map, Value};
use tokio::time::timeout;

use rd_protocol::envelope::Envelope;
use rd_protocol::errors::{close_code, ErrorCode};
use rd_protocol::frame::{validate_frame, MAX_FRAME_BYTES};
use rd_protocol::input::validate_action_value;
use rd_protocol::*;

use crate::hub::{self, notify_session_closed, Conn, Hub, Outbox, Outbound, Role, Session, SessionState};
use crate::http::{err_response, origin_allowed, AppState, ClientIp};
use crate::store::Principal;

const INPUT_OVER_LIMIT_CLOSE_MS: u64 = 5_000;
const STREAM_CONFIGURE_PER_SEC: u32 = 5;
const MODE_SET_MIN_INTERVAL_MS: u64 = 2_000;

/// tungstenite-level read ceiling. Deliberately ABOVE the protocol's 1 MiB
/// transport hard limit (`WS_MESSAGE_LIMIT_BYTES`): when tungstenite aborts a read
/// with `MessageTooLong` the stream is left in a failed state and the close frame
/// can no longer be written (the peer observes a TCP reset instead of 1009).
/// Oversized messages are therefore received intact and closed gracefully in the
/// reader loop with close `1009 MESSAGE_TOO_BIG` (docs/PROTOCOL.md §2/§7.6).
const WS_READ_HARD_LIMIT_BYTES: usize = 4 * 1024 * 1024;

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> Response {
    if !origin_allowed(&state.config, &headers) {
        let origin = headers
            .get(ORIGIN)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_string();
        state.audit(
            "forbidden_route",
            "anonymous",
            None,
            None,
            Some(&ip),
            json!({"scope": "ws", "origin": origin}),
        );
        return err_response(ErrorCode::Forbidden, "origin not allowed");
    }
    ws.max_message_size(WS_READ_HARD_LIMIT_BYTES)
        .max_frame_size(WS_READ_HARD_LIMIT_BYTES)
        .on_upgrade(move |socket| async move { handle_socket(socket, state, ip).await })
}

async fn close_with_error(
    sink: &mut SplitSink<WebSocket, Message>,
    code: ErrorCode,
    close: u16,
    reason: &str,
) {
    let env = Envelope::error(code, reason, None);
    let _ = sink.send(Message::Text(env.to_json().into())).await;
    let _ = sink
        .send(Message::Close(Some(CloseFrame {
            code: close,
            reason: reason.into(),
        })))
        .await;
}

struct InvalidCounter {
    count: u32,
    window_start: u64,
}

impl InvalidCounter {
    fn new(now: u64) -> Self {
        InvalidCounter {
            count: 0,
            window_start: now,
        }
    }
    /// Count one invalid frame/message; returns true when the connection must close
    /// (10 invalid frames within 10 s → close 4003).
    fn bump(&mut self, now: u64) -> bool {
        if now.saturating_sub(self.window_start) > INVALID_FRAME_WINDOW_MS {
            self.count = 0;
            self.window_start = now;
        }
        self.count += 1;
        self.count >= INVALID_FRAME_BURST
    }
}

struct TokenBucket {
    tokens: f64,
    last_ms: u64,
    rate: f64,
    burst: f64,
}

impl TokenBucket {
    fn new(rate: u32, burst: u32, now: u64) -> Self {
        TokenBucket {
            tokens: burst as f64,
            last_ms: now,
            rate: rate as f64,
            burst: burst as f64,
        }
    }
    /// Refill for `now` and try to consume one token. Returns
    /// `(allowed, fully_refilled)`: `fully_refilled` is true when the bucket had
    /// already refilled to its burst capacity before this message — i.e. the
    /// sender was within the sustained rate. A sustained over-limit period only
    /// ends once the bucket has fully refilled (PROTOCOL.md §5.6 "持续超限 5 s").
    fn allow(&mut self, now: u64) -> (bool, bool) {
        let elapsed = now.saturating_sub(self.last_ms) as f64 / 1000.0;
        self.tokens = (self.tokens + elapsed * self.rate).min(self.burst);
        self.last_ms = now;
        let full = self.tokens >= self.burst - 1e-9;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            (true, full)
        } else {
            (false, full)
        }
    }

    /// Whether the bucket has refilled to its full burst capacity at `now`
    /// (without consuming a token). Used to detect that a sustained over-limit
    /// period has ended because the client stopped sending.
    fn is_full(&self, now: u64) -> bool {
        let elapsed = now.saturating_sub(self.last_ms) as f64 / 1000.0;
        (self.tokens + elapsed * self.rate) >= self.burst - 1e-9
    }
}

/// Per-connection rate-limit state for session-scoped controller actions
/// (PROTOCOL.md §12: input 60/s burst 120, stream.configure 5/s, mode.set 1/2 s).
struct SessionRate {
    input: TokenBucket,
    input_over_since: Option<u64>,
    stream_configure: TokenBucket,
    mode_set_last_ms: Option<u64>,
}

impl SessionRate {
    fn new(now: u64, input_per_sec: u32) -> Self {
        SessionRate {
            input: TokenBucket::new(input_per_sec.max(1), INPUT_BURST, now),
            input_over_since: None,
            stream_configure: TokenBucket::new(STREAM_CONFIGURE_PER_SEC, STREAM_CONFIGURE_PER_SEC, now),
            mode_set_last_ms: None,
        }
    }
    fn reset(&mut self, now: u64, input_per_sec: u32) {
        self.input = TokenBucket::new(input_per_sec.max(1), INPUT_BURST, now);
        self.input_over_since = None;
        self.stream_configure = TokenBucket::new(
            STREAM_CONFIGURE_PER_SEC,
            STREAM_CONFIGURE_PER_SEC,
            now,
        );
        self.mode_set_last_ms = None;
    }
}

struct AuthedHello {
    id: Option<String>,
    identity: String,
    role: Role,
    name: String,
    platform: String,
    user_id: Option<String>,
}

async fn hello_fail(
    sink: &mut SplitSink<WebSocket, Message>,
    state: &AppState,
    ip: &str,
    code: ErrorCode,
    close: u16,
    reason: &str,
    audit_reason: &str,
) -> Option<AuthedHello> {
    state.audit(
        "ws_auth_fail",
        "anonymous",
        None,
        None,
        Some(ip),
        json!({"reason": audit_reason}),
    );
    close_with_error(sink, code, close, reason).await;
    None
}

/// Validate the first text frame (`hello`, PROTOCOL.md §5.1). On failure the error
/// frame + close frame are sent, `ws_auth_fail` is audited, and `None` is returned.
async fn authenticate_hello(
    state: &AppState,
    sink: &mut SplitSink<WebSocket, Message>,
    ip: &str,
    first: Message,
    hello_timeout_ms: u64,
) -> Option<AuthedHello> {
    let text = match first {
        Message::Text(t) => t.to_string(),
        Message::Close(_) => return None,
        _ => {
            return hello_fail(
                sink,
                state,
                ip,
                ErrorCode::AuthRequired,
                close_code::AUTH_REQUIRED,
                "AUTH_REQUIRED: first message must be hello",
                "first_not_text",
            )
            .await
        }
    };
    if text.len() > state.config.max_control_bytes {
        return hello_fail(
            sink,
            state,
            ip,
            ErrorCode::AuthRequired,
            close_code::AUTH_REQUIRED,
            "AUTH_REQUIRED: hello message too large",
            "hello_too_large",
        )
        .await;
    }
    let env = match Envelope::parse(&text) {
        Ok(e) => e,
        Err(e) => {
            return hello_fail(
                sink,
                state,
                ip,
                e.code(),
                close_code::PROTOCOL_ERROR,
                &format!("PROTOCOL_ERROR: {}", e.message()),
                "envelope_invalid",
            )
            .await
        }
    };
    if env.msg_type != "hello" {
        return hello_fail(
            sink,
            state,
            ip,
            ErrorCode::AuthRequired,
            close_code::AUTH_REQUIRED,
            "AUTH_REQUIRED: first message must be hello",
            "first_not_hello",
        )
        .await;
    }
    let payload = &env.payload;
    if payload.get("proto").and_then(|v| v.as_i64()) != Some(PROTO_VERSION as i64) {
        return hello_fail(
            sink,
            state,
            ip,
            ErrorCode::UnsupportedVersion,
            close_code::UNSUPPORTED_VERSION,
            "UNSUPPORTED_VERSION: proto must be 1",
            "unsupported_version",
        )
        .await;
    }
    let role = match payload.get("role").and_then(|v| v.as_str()) {
        Some("host") => Role::Host,
        Some("controller") => Role::Controller,
        _ => {
            return hello_fail(
                sink,
                state,
                ip,
                ErrorCode::InvalidRequest,
                close_code::AUTH_FAILED,
                "AUTH_FAILED: role must be host|controller",
                "invalid_role",
            )
            .await
        }
    };
    let Some(client) = payload.get("client").and_then(|v| v.as_object()) else {
        return hello_fail(
            sink,
            state,
            ip,
            ErrorCode::InvalidRequest,
            close_code::AUTH_FAILED,
            "AUTH_FAILED: client object required",
            "invalid_client",
        )
        .await;
    };
    let client_name = client
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let client_platform = client
        .get("platform")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let name_ok = !client_name.is_empty()
        && client_name.chars().count() <= 64
        && !client_name.chars().any(|c| c.is_control());
    let platform_enum_ok = match role {
        Role::Host => matches!(
            client_platform.as_str(),
            "windows" | "android_phone" | "android_tv"
        ),
        Role::Controller => matches!(
            client_platform.as_str(),
            "web" | "ios" | "windows" | "android" | "android_tv"
        ),
    };
    if !name_ok || !platform_enum_ok {
        return hello_fail(
            sink,
            state,
            ip,
            ErrorCode::InvalidRequest,
            close_code::AUTH_FAILED,
            "AUTH_FAILED: client.name/platform invalid",
            "invalid_client",
        )
        .await;
    }
    let token = payload.get("token").and_then(|v| v.as_str()).unwrap_or("");
    let (id_key, id_value) = match role {
        Role::Host => ("device_id", payload.get("device_id").and_then(|v| v.as_str()).unwrap_or("")),
        Role::Controller => (
            "controller_id",
            payload.get("controller_id").and_then(|v| v.as_str()).unwrap_or(""),
        ),
    };
    if !(role == Role::Host && id_value.starts_with("dev_")
        || role == Role::Controller && id_value.starts_with("ctl_"))
    {
        return hello_fail(
            sink,
            state,
            ip,
            ErrorCode::InvalidRequest,
            close_code::AUTH_FAILED,
            &format!("AUTH_FAILED: {id_key} required"),
            "missing_identity",
        )
        .await;
    }
    let (stored_platform, controller_user_id) = match state.store.verify_identity(role.as_str(), id_value, token) {
        Some(Principal::Host(h)) if role == Role::Host => (h.platform, None),
        Some(Principal::Controller(c)) if role == Role::Controller => (c.platform, c.user_id),
        _ => {
            return hello_fail(
                sink,
                state,
                ip,
                ErrorCode::AuthFailed,
                close_code::AUTH_FAILED,
                "AUTH_FAILED: invalid token or identity",
                "invalid_token",
            )
            .await
        }
    };
    if stored_platform != client_platform {
        return hello_fail(
            sink,
            state,
            ip,
            ErrorCode::AuthFailed,
            close_code::AUTH_FAILED,
            "AUTH_FAILED: client.platform does not match the registered platform",
            "platform_mismatch",
        )
        .await;
    }
    let _ = hello_timeout_ms;
    Some(AuthedHello {
        id: env.id.clone(),
        identity: id_value.to_string(),
        role,
        name: client_name,
        platform: client_platform,
        user_id: controller_user_id,
    })
}

fn forward(env: &Envelope, session: &Session, now: u64) -> Envelope {
    Envelope {
        msg_type: env.msg_type.clone(),
        id: env.id.clone(),
        session_id: Some(session.id.clone()),
        ts: Some(now as i64),
        payload: env.payload.clone(),
    }
}

fn audit_session_close(state: &AppState, ip: &str, session_id: &str, reason: &str, detail: Option<&str>) {
    state.audit(
        "session_close",
        "system",
        None,
        None,
        Some(ip),
        json!({"session_id": session_id, "reason": reason, "detail": detail}),
    );
}

fn audit_forbidden(state: &AppState, conn: &Conn, scope: &str, extra: Value) {
    let mut detail = match extra {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    detail.insert("scope".into(), json!(scope));
    state.audit(
        "forbidden_route",
        conn.role.as_str(),
        Some(&conn.identity),
        None,
        Some(&conn.ip),
        Value::Object(detail),
    );
}

fn audit_rate_limit(state: &AppState, conn: &Conn, scope: &str, extra: Value) {
    let mut detail = match extra {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    detail.insert("scope".into(), json!(scope));
    state.audit(
        "rate_limit",
        conn.role.as_str(),
        Some(&conn.identity),
        None,
        Some(&conn.ip),
        Value::Object(detail),
    );
}

enum SessionRef {
    Session(Arc<Session>),
    NotMember,
    NotFound,
}

fn session_ref(hub: &Hub, sid: &str, conn: &Conn) -> SessionRef {
    match hub.session(sid) {
        None => SessionRef::NotFound,
        Some(s) => {
            if s.host_id == conn.identity || s.controller_id == conn.identity {
                SessionRef::Session(s)
            } else {
                SessionRef::NotMember
            }
        }
    }
}

async fn handle_socket(socket: WebSocket, state: Arc<AppState>, ip: String) {
    let (mut sink, mut stream) = socket.split();

    // ---------- Phase 1: hello within hello_timeout_ms ----------
    let hello_timeout = state.config.hello_timeout_ms;
    let first = match timeout(Duration::from_millis(hello_timeout), stream.next()).await {
        Ok(Some(Ok(m))) => m,
        Ok(Some(Err(_))) | Ok(None) => return,
        Err(_) => {
            state.audit(
                "ws_auth_fail",
                "anonymous",
                None,
                None,
                Some(&ip),
                json!({"reason": "hello_timeout"}),
            );
            close_with_error(
                &mut sink,
                ErrorCode::AuthRequired,
                close_code::AUTH_REQUIRED,
                "AUTH_REQUIRED: hello timeout",
            )
            .await;
            return;
        }
    };
    let Some(hello) = authenticate_hello(&state, &mut sink, &ip, first, hello_timeout).await else {
        return;
    };

    // ---------- Phase 2: install connection, kick duplicate, send hello.ok ----------
    let outbox = Outbox::with_frame_limit(state.config.session_queue_frames);
    let conn = Arc::new(Conn {
        identity: hello.identity.clone(),
        role: hello.role,
        name: hello.name.clone(),
        platform: hello.platform.clone(),
        user_id: hello.user_id.clone(),
        ip: ip.clone(),
        outbox: outbox.clone(),
    });
    state.audit(
        "ws_auth_ok",
        hello.role.as_str(),
        Some(&hello.identity),
        None,
        Some(&ip),
        json!({"role": hello.role.as_str(), "platform": hello.platform, "name": hello.name}),
    );

    if let Some(old) = state.hub.install_conn(conn.clone()) {
        // Old connection: error DEVICE_REPLACED, session.closed for its sessions, close 4011.
        hub::send_error(
            &old,
            ErrorCode::DeviceReplaced,
            "replaced by a newer connection with the same identity",
            None,
        );
        let reason = match old.role {
            Role::Host => "host_disconnected",
            Role::Controller => "controller_disconnected",
        };
        for s in state.hub.take_sessions_for(&conn.identity) {
            let env = Envelope::new(
                "session.closed",
                json!({"reason": reason, "detail": "device_replaced"}),
            )
            .with_session(&s.id);
            let peer_id = if s.host_id == conn.identity {
                &s.controller_id
            } else {
                &s.host_id
            };
            if let Some(peer) = state.hub.conn(peer_id) {
                hub::send_env(&peer, &env);
            }
            hub::send_env(&old, &env);
            audit_session_close(&state, &old.ip, &s.id, reason, Some("device_replaced"));
        }
        old.outbox
            .close(close_code::DEVICE_REPLACED, "DEVICE_REPLACED");
    }

    let id_key = match hello.role {
        Role::Host => "device_id",
        Role::Controller => "controller_id",
    };
    let mut hello_ok = Envelope::new(
        "hello.ok",
        json!({
            "proto": PROTO_VERSION,
            "role": hello.role.as_str(),
            id_key: hello.identity,
            "server_time": state.now_ms(),
            "limits": {
                "hello_timeout_ms": state.config.hello_timeout_ms,
                "heartbeat_interval_ms": state.config.heartbeat_interval_ms,
                "heartbeat_timeout_ms": state.config.heartbeat_timeout_ms,
                "invite_timeout_ms": state.config.invite_timeout_ms,
                "max_control_bytes": state.config.max_control_bytes,
                "max_frame_bytes": MAX_FRAME_BYTES,
                "max_input_msg_per_sec": state.config.input_max_per_sec,
            }
        }),
    );
    if let Some(id) = &hello.id {
        hello_ok = hello_ok.with_id(id.clone());
    }
    hub::send_env(&conn, &hello_ok);

    // ---------- Phase 3: writer + heartbeat tasks ----------
    let w_outbox = outbox.clone();
    let mut writer = tokio::spawn(async move {
        loop {
            match w_outbox.recv().await {
                None => break,
                Some(Outbound::Text(s)) => {
                    if sink.send(Message::Text(s.into())).await.is_err() {
                        break;
                    }
                }
                Some(Outbound::Binary(b)) => {
                    let len = b.len() as u64;
                    if sink.send(Message::Binary(b.into())).await.is_err() {
                        break;
                    }
                    w_outbox.frames_forwarded.fetch_add(1, Ordering::Relaxed);
                    w_outbox.bytes_forwarded.fetch_add(len, Ordering::Relaxed);
                }
                Some(Outbound::Ping) => {
                    if sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
                Some(Outbound::Close { code, reason }) => {
                    let _ = sink
                        .send(Message::Close(Some(CloseFrame {
                            code,
                            reason: reason.into(),
                        })))
                        .await;
                    break;
                }
            }
        }
        let _ = sink.close().await;
    });

    let hb_outbox = outbox.clone();
    let ping_interval = Duration::from_millis(state.config.heartbeat_interval_ms.max(10));
    let heartbeat = tokio::spawn(async move {
        let mut tick = tokio::time::interval(ping_interval);
        tick.tick().await; // first tick is immediate
        loop {
            tick.tick().await;
            hb_outbox.push_ping();
        }
    });

    // ---------- Phase 4: reader loop ----------
    let hb_timeout = state.config.heartbeat_timeout_ms;
    let mut last_inbound = state.now_ms();
    let mut invalid = InvalidCounter::new(last_inbound);
    let mut large_count: u32 = 0;
    let mut last_frame_err_ms: u64 = 0;
    let mut rate = SessionRate::new(last_inbound, state.config.input_max_per_sec);
    let mut close_queued = false;

    loop {
        let now = state.now_ms();
        let deadline = last_inbound + hb_timeout;
        // Wake also at the sustained-input-overflow deadline so a client that
        // floods past 5 s is closed with 4004 even if it then falls silent
        // (docs/PROTOCOL.md §5.6). `rate_due` records which deadline fired.
        let rate_deadline = rate.input_over_since.map(|s| s + INPUT_OVER_LIMIT_CLOSE_MS);
        let rate_due = matches!(rate_deadline, Some(r) if r < deadline);
        let wait_until = match rate_deadline {
            Some(r) if r < deadline => r,
            _ => deadline,
        };
        let wait_ms = wait_until.saturating_sub(now).max(1);
        let next = match timeout(Duration::from_millis(wait_ms), stream.next()).await {
            Ok(Some(Ok(m))) => m,
            Ok(Some(Err(e))) => {
                // Fallback for messages above `WS_READ_HARD_LIMIT_BYTES`: tungstenite
                // returns `Capacity(MessageTooLong)` and does NOT queue a close frame
                // itself; the protocol requires close 1009 (docs/PROTOCOL.md §2/§7.6).
                if e.to_string().contains("Message too long") {
                    outbox.close(close_code::MESSAGE_TOO_BIG, "MESSAGE_TOO_BIG");
                    close_queued = true;
                }
                break;
            }
            Ok(None) => break,
            Err(_) => {
                if rate_due {
                    let now = state.now_ms();
                    if let Some(since) = rate.input_over_since {
                        if rate.input.is_full(now) {
                            // The bucket refilled: the client stopped exceeding the
                            // rate, so the sustained over-limit period has ended.
                            rate.input_over_since = None;
                        } else if now.saturating_sub(since) >= INPUT_OVER_LIMIT_CLOSE_MS {
                            let sid = state
                                .hub
                                .session_by_identity(&conn.identity)
                                .map(|s| s.id.clone());
                            let mut detail = json!({"sustained": true});
                            if let Some(sid) = &sid {
                                detail["session_id"] = json!(sid);
                            }
                            audit_rate_limit(&state, &conn, "input", detail);
                            outbox.close(close_code::RATE_LIMITED, "RATE_LIMITED");
                            close_queued = true;
                            break;
                        }
                    }
                    // Either the virtual deadline has not been reached yet or the
                    // over-limit period ended: recompute deadlines and keep waiting.
                    continue;
                }
                hub::send_error(
                    &conn,
                    ErrorCode::HeartbeatTimeout,
                    "no inbound frame within heartbeat timeout",
                    None,
                );
                outbox.close(close_code::HEARTBEAT_TIMEOUT, "HEARTBEAT_TIMEOUT");
                close_queued = true;
                break;
            }
        };
        last_inbound = state.now_ms();

        match next {
            Message::Text(t) => {
                // Transport hard limit (> 1 MiB): graceful close 1009 while the socket
                // is still healthy so the close frame is actually delivered.
                if t.len() > WS_MESSAGE_LIMIT_BYTES {
                    outbox.close(close_code::MESSAGE_TOO_BIG, "MESSAGE_TOO_BIG");
                    close_queued = true;
                    break;
                }
                let text = t.to_string();
                if text.len() > state.config.max_control_bytes {
                    large_count += 1;
                    hub::send_error(
                        &conn,
                        ErrorCode::PayloadTooLarge,
                        "control message exceeds 64 KiB",
                        None,
                    );
                    if large_count > 10 {
                        outbox.close(close_code::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE");
                        close_queued = true;
                        break;
                    }
                    continue;
                }
                large_count = 0;
                let env = match Envelope::parse(&text) {
                    Ok(e) => e,
                    Err(e) => {
                        hub::send_error(&conn, e.code(), &e.message(), None);
                        if e.fatal() {
                            outbox.close(close_code::PROTOCOL_ERROR, "PROTOCOL_ERROR");
                            close_queued = true;
                            break;
                        }
                        if invalid.bump(state.now_ms()) {
                            outbox.close(close_code::PROTOCOL_ERROR, "PROTOCOL_ERROR");
                            close_queued = true;
                            break;
                        }
                        continue;
                    }
                };
                if let Some((code, reason)) = handle_text(&state, &conn, &env, &mut rate) {
                    outbox.close(code, reason);
                    close_queued = true;
                    break;
                }
            }
            Message::Binary(b) => {
                // Transport hard limit (> 1 MiB): graceful close 1009 (see above).
                if b.len() > WS_MESSAGE_LIMIT_BYTES {
                    outbox.close(close_code::MESSAGE_TOO_BIG, "MESSAGE_TOO_BIG");
                    close_queued = true;
                    break;
                }
                let bytes = b.to_vec();
                if conn.role == Role::Controller {
                    audit_forbidden(&state, &conn, "binary_frame", json!({"role": "controller"}));
                    hub::send_error(
                        &conn,
                        ErrorCode::Forbidden,
                        "controller may not send binary frames",
                        None,
                    );
                    outbox.close(close_code::FORBIDDEN, "FORBIDDEN");
                    close_queued = true;
                    break;
                }
                match validate_frame(&bytes) {
                    Ok(_hdr) => {
                        let active = state
                            .hub
                            .session_by_identity(&conn.identity)
                            .filter(|s| s.host_id == conn.identity && s.state() == SessionState::Active);
                        match active.and_then(|s| state.hub.conn(&s.controller_id)) {
                            Some(ctrl) => {
                                ctrl.outbox.push_binary(bytes);
                            }
                            None => {
                                let now = state.now_ms();
                                if now.saturating_sub(last_frame_err_ms)
                                    >= INVALID_FRAME_ERROR_INTERVAL_MS
                                {
                                    last_frame_err_ms = now;
                                    hub::send_error(
                                        &conn,
                                        ErrorCode::SessionNotFound,
                                        "no active session for frame",
                                        None,
                                    );
                                }
                            }
                        }
                    }
                    Err(e) if e.is_fatal() => {
                        hub::send_error(
                            &conn,
                            ErrorCode::FrameTooLarge,
                            "binary frame exceeds 512 KiB",
                            None,
                        );
                        outbox.close(close_code::FRAME_TOO_LARGE, "FRAME_TOO_LARGE");
                        close_queued = true;
                        break;
                    }
                    Err(e) => {
                        let now = state.now_ms();
                        if now.saturating_sub(last_frame_err_ms) >= INVALID_FRAME_ERROR_INTERVAL_MS {
                            last_frame_err_ms = now;
                            state.audit(
                                "invalid_frame",
                                "host",
                                Some(&conn.identity),
                                None,
                                Some(&conn.ip),
                                json!({"error": format!("{e}")}),
                            );
                            hub::send_error(
                                &conn,
                                ErrorCode::InvalidFrame,
                                &format!("invalid frame: {e}"),
                                None,
                            );
                        }
                        if invalid.bump(now) {
                            outbox.close(close_code::PROTOCOL_ERROR, "PROTOCOL_ERROR");
                            close_queued = true;
                            break;
                        }
                    }
                }
            }
            Message::Ping(_) | Message::Pong(_) => {}
            Message::Close(_) => break,
        }
    }

    // ---------- Phase 5: cleanup ----------
    if state.hub.remove_conn(&conn.identity, &conn) {
        let reason = match conn.role {
            Role::Host => "host_disconnected",
            Role::Controller => "controller_disconnected",
        };
        for s in state.hub.take_sessions_for(&conn.identity) {
            notify_session_closed(&state.hub, &s, reason, None);
            audit_session_close(&state, &conn.ip, &s.id, reason, None);
        }
    }
    heartbeat.abort();
    if !close_queued {
        outbox.close(close_code::NORMAL, "");
    }
    if timeout(Duration::from_secs(2), &mut writer).await.is_err() {
        writer.abort();
    }
    // Drain whatever the peer had already sent before the socket is dropped:
    // closing a TCP socket with unread data makes the kernel send RST, which can
    // hide our close frame (e.g. 4004 / 1009) and surface as 1006 on the peer.
    let _ = timeout(Duration::from_millis(500), async {
        while let Some(item) = stream.next().await {
            match item {
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => continue,
            }
        }
    })
    .await;
}

/// Handle one post-hello text envelope. Returns `Some((close_code, reason))` when the
/// connection must be closed (the error frame, if any, has already been queued).
fn handle_text(
    state: &Arc<AppState>,
    conn: &Arc<Conn>,
    env: &Envelope,
    rate: &mut SessionRate,
) -> Option<(u16, &'static str)> {
    let hub = &state.hub;
    let store = &state.store;
    let ref_id = env.id.as_deref();
    let now = state.now_ms();

    match env.msg_type.as_str() {
        "ping" => {
            let echo = env.payload.get("echo").cloned().unwrap_or(Value::Null);
            let mut pong = Envelope::new("pong", json!({"echo": echo, "server_time": now}));
            if let Some(id) = ref_id {
                pong = pong.with_id(id);
            }
            hub::send_env(conn, &pong);
        }
        "pong" => {}

        "session.request" => {
            if conn.role != Role::Controller {
                audit_forbidden(state, conn, "session.request", json!({"role": "host"}));
                hub::send_error(
                    conn,
                    ErrorCode::Forbidden,
                    "only controllers may send session.request",
                    ref_id,
                );
                return None;
            }
            let host_id = match env.payload.get("host_device_id").and_then(|v| v.as_str()) {
                Some(s) if s.starts_with("dev_") => s.to_string(),
                _ => {
                    hub::send_error(conn, ErrorCode::InvalidRequest, "host_device_id required", ref_id);
                    return None;
                }
            };
            let preset = match env
                .payload
                .get("stream")
                .and_then(|s| s.get("preset"))
                .and_then(|p| p.as_str())
            {
                None => "balanced".to_string(),
                Some(p) if matches!(p, "low" | "balanced" | "high") => p.to_string(),
                Some(_) => {
                    hub::send_error(
                        conn,
                        ErrorCode::InvalidRequest,
                        "stream.preset must be low|balanced|high",
                        ref_id,
                    );
                    return None;
                }
            };
            let same_account = conn.user_id.as_deref().is_some_and(|uid| {
                store.device_owner_user_id(&host_id).as_deref() == Some(uid)
            });
            if !store.is_paired(&host_id, &conn.identity) && !same_account {
                audit_forbidden(state, conn, "session.request", json!({"reason": "not_paired"}));
                hub::send_error(conn, ErrorCode::Forbidden, "controller is not paired with host", ref_id);
                return None;
            }
            match hub.create_session(&host_id, conn, &conn.name, &conn.platform, &preset) {
                Ok(session) => {
                    rate.reset(now, state.config.input_max_per_sec);
                    if let Some(host) = hub.conn(&host_id) {
                        let invite = Envelope::new(
                            "session.invite",
                            json!({
                                "controller": {
                                    "controller_id": conn.identity,
                                    "name": conn.name,
                                    "platform": conn.platform,
                                },
                                "requested": {"preset": preset},
                            }),
                        )
                        .with_session(&session.id);
                        hub::send_env(&host, &invite);
                    }
                    // invite timeout: 30 s (default) → session.closed{reason:"timeout"}
                    let st2 = state.clone();
                    let sid = session.id.clone();
                    let invite_timeout = state.config.invite_timeout_ms;
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(invite_timeout)).await;
                        if let Some(s) = st2.hub.session(&sid) {
                            if s.state() == SessionState::Pending && st2.hub.remove_session(&sid).is_some() {
                                notify_session_closed(&st2.hub, &s, "timeout", None);
                                audit_session_close(&st2, "", &s.id, "timeout", None);
                            }
                        }
                    });
                }
                Err(code) => {
                    let msg = match code {
                        ErrorCode::HostOffline => "host is offline",
                        ErrorCode::SessionBusy => "host or controller already has an open session",
                        _ => "session cannot be created",
                    };
                    hub::send_error(conn, code, msg, ref_id);
                }
            }
        }

        "session.accept" => {
            let sid = match env.session_id.as_deref() {
                Some(s) => s,
                None => {
                    hub::send_error(conn, ErrorCode::InvalidRequest, "session_id required", ref_id);
                    return None;
                }
            };
            let session = match session_ref(hub, sid, conn) {
                SessionRef::Session(s) => s,
                SessionRef::NotFound => {
                    hub::send_error(conn, ErrorCode::SessionNotFound, "session not found", ref_id);
                    return None;
                }
                SessionRef::NotMember => {
                    audit_forbidden(state, conn, "session.accept", json!({"session_id": sid}));
                    hub::send_error(conn, ErrorCode::Forbidden, "not a member of this session", ref_id);
                    return Some((close_code::FORBIDDEN, "FORBIDDEN"));
                }
            };
            if conn.role != Role::Host {
                audit_forbidden(state, conn, "session.accept", json!({"role": "controller"}));
                hub::send_error(conn, ErrorCode::Forbidden, "only hosts may send session.accept", ref_id);
                return None;
            }
            if session.state() != SessionState::Pending {
                hub::send_error(conn, ErrorCode::SessionBusy, "session is already active", ref_id);
                return None;
            }
            let caps = match env.payload.get("capabilities") {
                Some(v) if v.is_object() => v.clone(),
                _ => {
                    hub::send_error(
                        conn,
                        ErrorCode::InvalidRequest,
                        "capabilities object required",
                        ref_id,
                    );
                    return None;
                }
            };
            let stream_in = match env.payload.get("stream") {
                Some(v) if v.is_object() => v.clone(),
                _ => {
                    hub::send_error(conn, ErrorCode::InvalidRequest, "stream object required", ref_id);
                    return None;
                }
            };
            let preset_name = stream_in
                .get("preset")
                .and_then(|v| v.as_str())
                .unwrap_or("balanced");
            if !matches!(preset_name, "low" | "balanced" | "high" | "custom") {
                hub::send_error(
                    conn,
                    ErrorCode::InvalidRequest,
                    "stream.preset must be low|balanced|high|custom",
                    ref_id,
                );
                return None;
            }
            session.apply_capabilities(&caps);
            session.set_active();

            let host_meta = json!({
                "device_id": session.host_id,
                "name": session.host_name,
                "platform": session.host_platform,
            });
            let ctrl_meta = json!({
                "controller_id": session.controller_id,
                "name": session.controller_name,
                "platform": session.controller_platform,
            });
            let mut stream_out = stream_in.clone();
            if let Some(o) = stream_out.as_object_mut() {
                o.entry("actual_fps").or_insert(json!(0));
                o.entry("frame_seq").or_insert(json!(0));
                o.entry("dropped").or_insert(json!(0));
                o.entry("adaptive").or_insert(json!("none"));
            }
            let opened = Envelope::new(
                "session.opened",
                json!({
                    "host": host_meta,
                    "controller": ctrl_meta,
                    "capabilities": caps,
                    "stream": stream_out,
                    "limits": {
                        "max_frame_bytes": MAX_FRAME_BYTES,
                        "max_stream_fps": FPS_MAX,
                        "max_bitrate_kbps": BITRATE_KBPS_MAX,
                        "max_input_msg_per_sec": state.config.input_max_per_sec,
                    },
                }),
            )
            .with_session(&session.id);
            if let Some(c) = hub.conn(&session.controller_id) {
                hub::send_env(&c, &opened);
            }
            if let Some(h) = hub.conn(&session.host_id) {
                hub::send_env(&h, &opened);
            }
            state.audit(
                "session_open",
                "system",
                None,
                None,
                Some(&conn.ip),
                json!({
                    "session_id": session.id,
                    "host_id": session.host_id,
                    "controller_id": session.controller_id,
                    "preset": preset_name,
                    "host_platform": session.host_platform,
                    "controller_platform": session.controller_platform,
                }),
            );
        }

        "session.reject" => {
            let sid = match env.session_id.as_deref() {
                Some(s) => s,
                None => {
                    hub::send_error(conn, ErrorCode::InvalidRequest, "session_id required", ref_id);
                    return None;
                }
            };
            let session = match session_ref(hub, sid, conn) {
                SessionRef::Session(s) => s,
                SessionRef::NotFound => {
                    hub::send_error(conn, ErrorCode::SessionNotFound, "session not found", ref_id);
                    return None;
                }
                SessionRef::NotMember => {
                    audit_forbidden(state, conn, "session.reject", json!({"session_id": sid}));
                    hub::send_error(conn, ErrorCode::Forbidden, "not a member of this session", ref_id);
                    return Some((close_code::FORBIDDEN, "FORBIDDEN"));
                }
            };
            if conn.role != Role::Host {
                audit_forbidden(state, conn, "session.reject", json!({"role": "controller"}));
                hub::send_error(conn, ErrorCode::Forbidden, "only hosts may send session.reject", ref_id);
                return None;
            }
            if session.state() != SessionState::Pending {
                hub::send_error(conn, ErrorCode::SessionBusy, "session is already active", ref_id);
                return None;
            }
            let reason = match env.payload.get("reason").and_then(|v| v.as_str()) {
                Some(r) if matches!(r, "user_denied" | "busy" | "unsupported") => r,
                _ => {
                    hub::send_error(
                        conn,
                        ErrorCode::InvalidRequest,
                        "reason must be user_denied|busy|unsupported",
                        ref_id,
                    );
                    return None;
                }
            };
            if let Some(d) = env.payload.get("detail") {
                match d {
                    Value::String(s) if s.chars().count() <= 128 => {}
                    Value::Null => {}
                    _ => {
                        hub::send_error(
                            conn,
                            ErrorCode::InvalidRequest,
                            "detail must be a string of at most 128 characters",
                            ref_id,
                        );
                        return None;
                    }
                }
            }
            if hub.remove_session(&session.id).is_some() {
                notify_session_closed(hub, &session, "rejected", Some(reason));
                audit_session_close(state, &conn.ip, &session.id, "rejected", Some(reason));
            }
        }

        "session.close" => {
            let sid = match env.session_id.as_deref() {
                Some(s) => s,
                None => {
                    hub::send_error(conn, ErrorCode::InvalidRequest, "session_id required", ref_id);
                    return None;
                }
            };
            let session = match session_ref(hub, sid, conn) {
                SessionRef::Session(s) => s,
                SessionRef::NotFound => {
                    hub::send_error(conn, ErrorCode::SessionNotFound, "session not found", ref_id);
                    return None;
                }
                SessionRef::NotMember => {
                    audit_forbidden(state, conn, "session.close", json!({"session_id": sid}));
                    hub::send_error(conn, ErrorCode::Forbidden, "not a member of this session", ref_id);
                    return Some((close_code::FORBIDDEN, "FORBIDDEN"));
                }
            };
            let close_reason = match env.payload.get("reason").and_then(|v| v.as_str()) {
                None | Some("user_closed") => "user_closed",
                Some("backend_lost") if conn.role == Role::Host => "backend_lost",
                Some(_) => {
                    hub::send_error(
                        conn,
                        ErrorCode::InvalidRequest,
                        "reason must be user_closed (or backend_lost from the host)",
                        ref_id,
                    );
                    return None;
                }
            };
            if hub.remove_session(&session.id).is_some() {
                notify_session_closed(hub, &session, close_reason, None);
                audit_session_close(state, &conn.ip, &session.id, close_reason, None);
            }
        }

        "input" => {
            let sid = match env.session_id.as_deref() {
                Some(s) => s,
                None => {
                    hub::send_error(conn, ErrorCode::InvalidRequest, "session_id required", ref_id);
                    return None;
                }
            };
            let session = match session_ref(hub, sid, conn) {
                SessionRef::Session(s) => s,
                SessionRef::NotFound => {
                    hub::send_error(conn, ErrorCode::SessionNotFound, "session not found", ref_id);
                    return None;
                }
                SessionRef::NotMember => {
                    audit_forbidden(state, conn, "input", json!({"session_id": sid}));
                    hub::send_error(conn, ErrorCode::Forbidden, "not a member of this session", ref_id);
                    return Some((close_code::FORBIDDEN, "FORBIDDEN"));
                }
            };
            if conn.role != Role::Controller {
                audit_forbidden(state, conn, "input", json!({"role": "host"}));
                hub::send_error(conn, ErrorCode::Forbidden, "only controllers may send input", ref_id);
                return None;
            }
            if session.state() != SessionState::Active {
                hub::send_error(conn, ErrorCode::SessionNotFound, "session is not active", ref_id);
                return None;
            }
            match env.payload.get("action") {
                Some(v) => match validate_action_value(v) {
                    Ok(_) => {}
                    Err(e) => {
                        hub::send_error(conn, e.code, &e.message, ref_id);
                        return None;
                    }
                },
                None => {
                    hub::send_error(conn, ErrorCode::InvalidAction, "payload.action required", ref_id);
                    return None;
                }
            }
            let (allowed, full) = rate.input.allow(now);
            if !allowed {
                let since = *rate.input_over_since.get_or_insert(now);
                audit_rate_limit(state, conn, "input", json!({"session_id": session.id}));
                hub::send_error(conn, ErrorCode::RateLimited, "input rate exceeded", ref_id);
                if now.saturating_sub(since) >= INPUT_OVER_LIMIT_CLOSE_MS {
                    return Some((close_code::RATE_LIMITED, "RATE_LIMITED"));
                }
                return None;
            }
            if full {
                rate.input_over_since = None;
            }
            if let Some(host) = hub.conn(&session.host_id) {
                hub::send_env(&host, &forward(env, &session, now));
            }
        }

        "mode.get" | "mode.set" | "stream.configure" => {
            let sid = match env.session_id.as_deref() {
                Some(s) => s,
                None => {
                    hub::send_error(conn, ErrorCode::InvalidRequest, "session_id required", ref_id);
                    return None;
                }
            };
            let session = match session_ref(hub, sid, conn) {
                SessionRef::Session(s) => s,
                SessionRef::NotFound => {
                    hub::send_error(conn, ErrorCode::SessionNotFound, "session not found", ref_id);
                    return None;
                }
                SessionRef::NotMember => {
                    audit_forbidden(state, conn, env.msg_type.as_str(), json!({"session_id": sid}));
                    hub::send_error(conn, ErrorCode::Forbidden, "not a member of this session", ref_id);
                    return Some((close_code::FORBIDDEN, "FORBIDDEN"));
                }
            };
            if conn.role != Role::Controller {
                audit_forbidden(state, conn, env.msg_type.as_str(), json!({"role": "host"}));
                hub::send_error(conn, ErrorCode::Forbidden, "controller-only message", ref_id);
                return None;
            }
            if session.state() != SessionState::Active {
                hub::send_error(conn, ErrorCode::SessionNotFound, "session is not active", ref_id);
                return None;
            }
            match env.msg_type.as_str() {
                "mode.set" => {
                    match env.payload.get("mode").and_then(|v| v.as_str()) {
                        Some(m) if matches!(m, "auto" | "root" | "nonroot") => {}
                        _ => {
                            hub::send_error(
                                conn,
                                ErrorCode::InvalidRequest,
                                "payload.mode must be auto|root|nonroot",
                                ref_id,
                            );
                            return None;
                        }
                    }
                    if !session.remote_switch_allowed() {
                        audit_forbidden(
                            state,
                            conn,
                            "mode.set",
                            json!({"reason": "remote_switch_disabled", "session_id": session.id}),
                        );
                        let mut payload = Map::new();
                        payload.insert("code".into(), json!(ErrorCode::Forbidden.as_str()));
                        payload.insert(
                            "message".into(),
                            json!("remote mode switching is disabled by the host"),
                        );
                        payload.insert("retryable".into(), json!(false));
                        if let Some(r) = ref_id {
                            payload.insert("ref".into(), json!(r));
                        }
                        if let Some(ms) = session.mode_state() {
                            payload.insert("mode_state".into(), ms);
                        }
                        hub::send_env(conn, &Envelope::new("error", Value::Object(payload)));
                        return None;
                    }
                    if let Some(last) = rate.mode_set_last_ms {
                        if now.saturating_sub(last) < MODE_SET_MIN_INTERVAL_MS {
                            audit_rate_limit(
                                state,
                                conn,
                                "mode.set",
                                json!({"session_id": session.id}),
                            );
                            hub::send_error(conn, ErrorCode::RateLimited, "mode.set limited to 1 per 2 s", ref_id);
                            return None;
                        }
                    }
                    rate.mode_set_last_ms = Some(now);
                }
                "stream.configure" => {
                    if let Some(p) = env.payload.get("preset") {
                        // "custom" is accepted for parity with rd_protocol::parse_stream_configure
                        // (clients echo the computed preset name when the values match no preset).
                        if !matches!(p.as_str(), Some("low" | "balanced" | "high" | "custom")) {
                            hub::send_error(
                                conn,
                                ErrorCode::InvalidRequest,
                                "preset must be low|balanced|high|custom",
                                ref_id,
                            );
                            return None;
                        }
                    }
                    for (field, lo, hi) in [
                        ("fps", FPS_MIN as i64, FPS_MAX as i64),
                        ("long_edge", LONG_EDGE_MIN as i64, LONG_EDGE_MAX as i64),
                        ("quality", QUALITY_MIN as i64, QUALITY_MAX as i64),
                        (BITRATE_KBPS_KEY, BITRATE_KBPS_MIN as i64, BITRATE_KBPS_MAX as i64),
                    ] {
                        if let Some(v) = env.payload.get(field) {
                            match v.as_i64() {
                                Some(n) if n >= lo && n <= hi => {}
                                _ => {
                                    hub::send_error(
                                        conn,
                                        ErrorCode::InvalidRequest,
                                        &format!("{field} must be an integer in {lo}..{hi}"),
                                        ref_id,
                                    );
                                    return None;
                                }
                            }
                        }
                    }
                    if !rate.stream_configure.allow(now).0 {
                        audit_rate_limit(
                            state,
                            conn,
                            "stream.configure",
                            json!({"session_id": session.id}),
                        );
                        hub::send_error(
                            conn,
                            ErrorCode::RateLimited,
                            "stream.configure limited to 5 per second",
                            ref_id,
                        );
                        return None;
                    }
                }
                _ => {}
            }
            if let Some(host) = hub.conn(&session.host_id) {
                hub::send_env(&host, &forward(env, &session, now));
            }
        }

        // Host-pushed live cursor overlay (pointer position/shape/visibility),
        // relayed to the session controller exactly like stream.state.
        "mode.state" | "stream.state" | "cursor.state" => {
            let sid = match env.session_id.as_deref() {
                Some(s) => s,
                None => {
                    hub::send_error(conn, ErrorCode::InvalidRequest, "session_id required", ref_id);
                    return None;
                }
            };
            let session = match session_ref(hub, sid, conn) {
                SessionRef::Session(s) => s,
                SessionRef::NotFound => {
                    hub::send_error(conn, ErrorCode::SessionNotFound, "session not found", ref_id);
                    return None;
                }
                SessionRef::NotMember => {
                    audit_forbidden(state, conn, env.msg_type.as_str(), json!({"session_id": sid}));
                    hub::send_error(conn, ErrorCode::Forbidden, "not a member of this session", ref_id);
                    return Some((close_code::FORBIDDEN, "FORBIDDEN"));
                }
            };
            if conn.role != Role::Host {
                audit_forbidden(state, conn, env.msg_type.as_str(), json!({"role": "controller"}));
                hub::send_error(conn, ErrorCode::Forbidden, "host-only message", ref_id);
                return None;
            }
            if session.state() != SessionState::Active {
                hub::send_error(conn, ErrorCode::SessionNotFound, "session is not active", ref_id);
                return None;
            }
            if env.msg_type == "mode.state" {
                if let Some(b) = env
                    .payload
                    .get("remote_switch_allowed")
                    .and_then(|v| v.as_bool())
                {
                    session.set_remote_switch_allowed(b);
                }
                session.set_mode_state(env.payload.clone());
            }
            if let Some(ctrl) = hub.conn(&session.controller_id) {
                hub::send_env(&ctrl, &forward(env, &session, now));
            }
        }

        // Host-side execution errors (e.g. UNSUPPORTED_ACTION / ACTION_FAILED for an
        // input id) are forwarded to the peer of the active session unchanged.
        "error" => {
            let sid = match env.session_id.as_deref() {
                Some(s) => s,
                None => {
                    hub::send_error(conn, ErrorCode::InvalidRequest, "session_id required", ref_id);
                    return None;
                }
            };
            let session = match session_ref(hub, sid, conn) {
                SessionRef::Session(s) => s,
                SessionRef::NotFound => {
                    hub::send_error(conn, ErrorCode::SessionNotFound, "session not found", ref_id);
                    return None;
                }
                SessionRef::NotMember => {
                    audit_forbidden(state, conn, "error", json!({"session_id": sid}));
                    hub::send_error(conn, ErrorCode::Forbidden, "not a member of this session", ref_id);
                    return Some((close_code::FORBIDDEN, "FORBIDDEN"));
                }
            };
            if session.state() != SessionState::Active {
                hub::send_error(conn, ErrorCode::SessionNotFound, "session is not active", ref_id);
                return None;
            }
            let peer_id = if conn.role == Role::Host {
                &session.controller_id
            } else {
                &session.host_id
            };
            if let Some(peer) = hub.conn(peer_id) {
                hub::send_env(&peer, &forward(env, &session, now));
            }
        }

        // P2P signalling (PROTOCOL.md §10 P2P 信令): the relay is a dumb pipe.
        // It validates session membership and direction, then forwards the
        // payload (SDP / ICE / failure reason) unchanged to the other member.
        "p2p.offer" | "p2p.answer" | "p2p.ice" | "p2p.failed" => {
            if let Some(close) = relay_p2p(state, conn, env, now) {
                return Some(close);
            }
        }

        "hello" | "hello.ok" => {
            hub::send_error(conn, ErrorCode::UnsupportedType, "unexpected hello after auth", ref_id);
        }

        other => {
            hub::send_error(
                conn,
                ErrorCode::UnsupportedType,
                &format!("unsupported message type: {other}"),
                ref_id,
            );
        }
    }
    None
}

/// Forward one `p2p.*` signalling message to the other member of the session
/// (docs/PROTOCOL.md §10).
///
/// The relay never parses SDP or ICE candidates; it only checks that the
/// envelope names an existing, active session the sender belongs to and that
/// the direction matches the message type:
///
/// * `p2p.offer`   controller → host
/// * `p2p.answer`  host → controller
/// * `p2p.ice`     both directions
/// * `p2p.failed`  both directions
///
/// Errors use the same semantics as the other session messages: missing
/// `session_id` → `INVALID_REQUEST`, unknown session → `SESSION_NOT_FOUND`,
/// non-member → `FORBIDDEN` (+ close 4006), inactive session →
/// `SESSION_NOT_FOUND`. A `payload.session_id`, when present, must equal the
/// envelope `session_id`. Returns `Some((close_code, reason))` when the
/// connection must be closed.
fn relay_p2p(
    state: &Arc<AppState>,
    conn: &Arc<Conn>,
    env: &Envelope,
    now: u64,
) -> Option<(u16, &'static str)> {
    let hub = &state.hub;
    let ref_id = env.id.as_deref();
    let msg_type = env.msg_type.as_str();
    let sid = match env.session_id.as_deref() {
        Some(s) => s,
        None => {
            hub::send_error(conn, ErrorCode::InvalidRequest, "session_id required", ref_id);
            return None;
        }
    };
    if let Some(payload_sid) = env.payload.get("session_id") {
        if payload_sid.as_str() != Some(sid) {
            hub::send_error(
                conn,
                ErrorCode::InvalidRequest,
                "payload.session_id must match the envelope session_id",
                ref_id,
            );
            return None;
        }
    }
    let session = match session_ref(hub, sid, conn) {
        SessionRef::Session(s) => s,
        SessionRef::NotFound => {
            hub::send_error(conn, ErrorCode::SessionNotFound, "session not found", ref_id);
            return None;
        }
        SessionRef::NotMember => {
            audit_forbidden(state, conn, msg_type, json!({"session_id": sid}));
            hub::send_error(conn, ErrorCode::Forbidden, "not a member of this session", ref_id);
            return Some((close_code::FORBIDDEN, "FORBIDDEN"));
        }
    };
    // Direction rules (offer is controller→host, answer is host→controller).
    match (msg_type, conn.role) {
        ("p2p.offer", Role::Host) => {
            audit_forbidden(state, conn, msg_type, json!({"role": "host"}));
            hub::send_error(
                conn,
                ErrorCode::Forbidden,
                "only controllers may send p2p.offer",
                ref_id,
            );
            return None;
        }
        ("p2p.answer", Role::Controller) => {
            audit_forbidden(state, conn, msg_type, json!({"role": "controller"}));
            hub::send_error(
                conn,
                ErrorCode::Forbidden,
                "only hosts may send p2p.answer",
                ref_id,
            );
            return None;
        }
        _ => {}
    }
    if session.state() != SessionState::Active {
        hub::send_error(conn, ErrorCode::SessionNotFound, "session is not active", ref_id);
        return None;
    }
    let peer_id = if conn.role == Role::Host {
        &session.controller_id
    } else {
        &session.host_id
    };
    if let Some(peer) = hub.conn(peer_id) {
        hub::send_env(&peer, &forward(env, &session, now));
    }
    None
}
