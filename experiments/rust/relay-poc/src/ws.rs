//! WebSocket endpoint: hello auth, heartbeat, session lifecycle, frame routing,
//! input validation/forwarding/rate-limit.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::Response;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::time::timeout;

use rd_protocol::envelope::Envelope;
use rd_protocol::errors::{close_code, ErrorCode};
use rd_protocol::frame::{validate_frame, MAX_FRAME_BYTES};
use rd_protocol::input::validate_action_value;
use rd_protocol::*;

use crate::hub::{self, notify_session_closed, Conn, Outbox, Outbound, Role, Session, SessionState};
use crate::http::AppState;
use crate::store::Device;
use crate::util::now_ms;

pub async fn ws_handler(ws: WebSocketUpgrade, State(state): State<Arc<AppState>>) -> Response {
    ws.max_message_size(WS_MESSAGE_LIMIT_BYTES)
        .max_frame_size(WS_MESSAGE_LIMIT_BYTES)
        .on_upgrade(move |socket| async move { handle_socket(socket, state).await })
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
    fn new() -> Self {
        InvalidCounter {
            count: 0,
            window_start: now_ms(),
        }
    }
    /// Count one invalid frame/message; returns true when the connection must close
    /// (10 invalid frames within 10 s → close 4003).
    fn bump(&mut self) -> bool {
        let now = now_ms();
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
}

impl TokenBucket {
    fn new() -> Self {
        TokenBucket {
            tokens: INPUT_BURST as f64,
            last_ms: now_ms(),
        }
    }
    fn allow(&mut self, now: u64) -> bool {
        let elapsed = now.saturating_sub(self.last_ms) as f64 / 1000.0;
        self.tokens = (self.tokens + elapsed * MAX_INPUT_MSG_PER_SEC as f64).min(INPUT_BURST as f64);
        self.last_ms = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

fn forward(env: &Envelope, session: &Session) -> Envelope {
    Envelope {
        msg_type: env.msg_type.clone(),
        id: env.id.clone(),
        session_id: Some(session.id.clone()),
        ts: Some(now_ms() as i64),
        payload: env.payload.clone(),
    }
}

async fn handle_socket(socket: WebSocket, state: Arc<AppState>) {
    let (mut sink, mut stream) = socket.split();

    // ---------- Phase 1: hello within HELLO_TIMEOUT_MS ----------
    let first = match timeout(Duration::from_millis(HELLO_TIMEOUT_MS), stream.next()).await {
        Ok(Some(Ok(m))) => m,
        Ok(Some(Err(_))) | Ok(None) => return,
        Err(_) => {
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
    let text = match first {
        Message::Text(t) => t.to_string(),
        _ => {
            close_with_error(
                &mut sink,
                ErrorCode::AuthRequired,
                close_code::AUTH_REQUIRED,
                "AUTH_REQUIRED: first message must be hello",
            )
            .await;
            return;
        }
    };
    let env = match Envelope::parse(&text) {
        Ok(e) => e,
        Err(e) => {
            close_with_error(
                &mut sink,
                e.code(),
                close_code::PROTOCOL_ERROR,
                &format!("PROTOCOL_ERROR: {}", e.message()),
            )
            .await;
            return;
        }
    };
    if env.msg_type != "hello" {
        close_with_error(
            &mut sink,
            ErrorCode::AuthRequired,
            close_code::AUTH_REQUIRED,
            "AUTH_REQUIRED: first message must be hello",
        )
        .await;
        return;
    }
    let payload = &env.payload;
    let proto = payload.get("proto").and_then(|v| v.as_i64());
    if proto != Some(PROTO_VERSION as i64) {
        close_with_error(
            &mut sink,
            ErrorCode::UnsupportedVersion,
            close_code::UNSUPPORTED_VERSION,
            "UNSUPPORTED_VERSION: proto must be 1",
        )
        .await;
        return;
    }
    let role = match payload.get("role").and_then(|v| v.as_str()) {
        Some("host") => Role::Host,
        Some("controller") => Role::Controller,
        _ => {
            close_with_error(
                &mut sink,
                ErrorCode::InvalidRequest,
                close_code::AUTH_FAILED,
                "AUTH_FAILED: role must be host|controller",
            )
            .await;
            return;
        }
    };
    let client = match payload.get("client").and_then(|v| v.as_object()) {
        Some(c) => c,
        None => {
            close_with_error(
                &mut sink,
                ErrorCode::InvalidRequest,
                close_code::AUTH_FAILED,
                "AUTH_FAILED: client object required",
            )
            .await;
            return;
        }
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
    if client_name.is_empty()
        || client_name.chars().count() > 64
        || client_platform.is_empty()
        || client_name.contains('\u{0}')
    {
        close_with_error(
            &mut sink,
            ErrorCode::InvalidRequest,
            close_code::AUTH_FAILED,
            "AUTH_FAILED: client.name/platform invalid",
        )
        .await;
        return;
    }
    let token = payload.get("token").and_then(|v| v.as_str()).unwrap_or("");
    let device: Device = match role {
        Role::Host => {
            let id = payload
                .get("device_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !id.starts_with("dev_") {
                close_with_error(
                    &mut sink,
                    ErrorCode::InvalidRequest,
                    close_code::AUTH_FAILED,
                    "AUTH_FAILED: device_id required for host",
                )
                .await;
                return;
            }
            match state.store.verify_token(id, token) {
                Some(d) if d.role == "host" && d.platform == client_platform => d,
                _ => {
                    close_with_error(
                        &mut sink,
                        ErrorCode::AuthFailed,
                        close_code::AUTH_FAILED,
                        "AUTH_FAILED: invalid token, identity or platform",
                    )
                    .await;
                    return;
                }
            }
        }
        Role::Controller => {
            let id = payload
                .get("controller_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !id.starts_with("ctl_") {
                close_with_error(
                    &mut sink,
                    ErrorCode::InvalidRequest,
                    close_code::AUTH_FAILED,
                    "AUTH_FAILED: controller_id required for controller",
                )
                .await;
                return;
            }
            if !matches!(client_platform.as_str(), "web" | "ios" | "windows" | "android") {
                close_with_error(
                    &mut sink,
                    ErrorCode::AuthFailed,
                    close_code::AUTH_FAILED,
                    "AUTH_FAILED: unsupported controller platform",
                )
                .await;
                return;
            }
            match state.store.verify_token(id, token) {
                Some(d) if d.role == "controller" => d,
                _ => {
                    close_with_error(
                        &mut sink,
                        ErrorCode::AuthFailed,
                        close_code::AUTH_FAILED,
                        "AUTH_FAILED: invalid token or identity",
                    )
                    .await;
                    return;
                }
            }
        }
    };

    // ---------- Phase 2: install connection, kick duplicate, send hello.ok ----------
    let outbox = Outbox::new();
    let conn = Arc::new(Conn {
        identity: device.id.clone(),
        role,
        name: client_name,
        platform: client_platform,
        outbox: outbox.clone(),
    });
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
        }
        old.outbox
            .close(close_code::DEVICE_REPLACED, "DEVICE_REPLACED");
    }

    let id_key = match role {
        Role::Host => "device_id",
        Role::Controller => "controller_id",
    };
    let mut hello_ok = Envelope::new(
        "hello.ok",
        json!({
            "proto": PROTO_VERSION,
            "role": role.as_str(),
            id_key: device.id,
            "server_time": now_ms(),
            "limits": {
                "hello_timeout_ms": HELLO_TIMEOUT_MS,
                "heartbeat_interval_ms": HEARTBEAT_INTERVAL_MS,
                "heartbeat_timeout_ms": HEARTBEAT_TIMEOUT_MS,
                "invite_timeout_ms": INVITE_TIMEOUT_MS,
                "max_control_bytes": MAX_CONTROL_BYTES,
                "max_frame_bytes": MAX_FRAME_BYTES,
                "max_input_msg_per_sec": MAX_INPUT_MSG_PER_SEC,
            }
        }),
    );
    if let Some(id) = &env.id {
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
    let heartbeat = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(HEARTBEAT_INTERVAL_MS));
        tick.tick().await; // first tick is immediate
        loop {
            tick.tick().await;
            hb_outbox.push_ping();
        }
    });

    // ---------- Phase 4: reader loop ----------
    let mut last_inbound = now_ms();
    let mut invalid = InvalidCounter::new();
    let mut large_count: u32 = 0;
    let mut last_frame_err_ms: u64 = 0;
    let mut input_bucket = TokenBucket::new();
    let mut input_over_since: Option<u64> = None;
    let mut close_queued = false;

    loop {
        let now = now_ms();
        let deadline = last_inbound + HEARTBEAT_TIMEOUT_MS;
        let wait_ms = deadline.saturating_sub(now).max(1);
        let next = match timeout(Duration::from_millis(wait_ms), stream.next()).await {
            Ok(Some(Ok(m))) => m,
            Ok(Some(Err(e))) => {
                // tungstenite returns `Capacity(MessageTooLong)` for a message above
                // `max_message_size` and does NOT queue a close frame itself; the protocol
                // requires the transport layer to reject with 1009 (docs/PROTOCOL.md §3.2).
                if e.to_string().contains("Message too long") {
                    outbox.close(close_code::MESSAGE_TOO_BIG, "MESSAGE_TOO_BIG");
                    close_queued = true;
                }
                break;
            }
            Ok(None) => break,
            Err(_) => {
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
        last_inbound = now_ms();

        match next {
            Message::Text(t) => {
                let text = t.to_string();
                if text.len() > MAX_CONTROL_BYTES {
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
                        if invalid.bump() {
                            outbox.close(close_code::PROTOCOL_ERROR, "PROTOCOL_ERROR");
                            close_queued = true;
                            break;
                        }
                        continue;
                    }
                };
                if let Some((code, reason)) = handle_text(
                    &state,
                    &conn,
                    &env,
                    &mut input_bucket,
                    &mut input_over_since,
                ) {
                    outbox.close(code, reason);
                    close_queued = true;
                    break;
                }
            }
            Message::Binary(b) => {
                let bytes = b.to_vec();
                if conn.role == Role::Controller {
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
                        let session = state.hub.session_by_identity(&conn.identity);
                        let active = session
                            .as_ref()
                            .filter(|s| s.host_id == conn.identity && s.state() == SessionState::Active);
                        match active.and_then(|s| state.hub.conn(&s.controller_id)) {
                            Some(ctrl) => {
                                let len = bytes.len() as u64;
                                ctrl.outbox.push_binary(bytes);
                                let _ = len;
                            }
                            None => {
                                let now = now_ms();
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
                        let now = now_ms();
                        if now.saturating_sub(last_frame_err_ms) >= INVALID_FRAME_ERROR_INTERVAL_MS {
                            last_frame_err_ms = now;
                            hub::send_error(
                                &conn,
                                ErrorCode::InvalidFrame,
                                &format!("invalid frame: {e}"),
                                None,
                            );
                        }
                        if invalid.bump() {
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
        }
    }
    heartbeat.abort();
    if !close_queued {
        outbox.close(close_code::NORMAL, "");
    }
    if timeout(Duration::from_secs(2), &mut writer).await.is_err() {
        writer.abort();
    }
}

/// Handle one post-hello text envelope. Returns `Some((close_code, reason))` when the
/// connection must be closed (the error frame, if any, has already been queued).
fn handle_text(
    state: &Arc<AppState>,
    conn: &Arc<Conn>,
    env: &Envelope,
    input_bucket: &mut TokenBucket,
    input_over_since: &mut Option<u64>,
) -> Option<(u16, &'static str)> {
    let hub = &state.hub;
    let store = &state.store;
    let ref_id = env.id.as_deref();

    match env.msg_type.as_str() {
        "ping" => {
            let echo = env.payload.get("echo").cloned().unwrap_or(Value::Null);
            let mut pong = Envelope::new("pong", json!({"echo": echo, "server_time": now_ms()}));
            if let Some(id) = ref_id {
                pong = pong.with_id(id);
            }
            hub::send_env(conn, &pong);
        }
        "pong" => {}

        "session.request" => {
            if conn.role != Role::Controller {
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
            if !store.is_paired(&host_id, &conn.identity) {
                hub::send_error(conn, ErrorCode::Forbidden, "controller is not paired with host", ref_id);
                return None;
            }
            match hub.create_session(&host_id, conn, &conn.name, &conn.platform) {
                Ok(session) => {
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
                    // invite timeout: 30 s → session.closed{reason:"timeout"}
                    let hub2 = hub.clone();
                    let sid = session.id.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(INVITE_TIMEOUT_MS)).await;
                        if let Some(s) = hub2.session(&sid) {
                            if s.state() == SessionState::Pending && hub2.remove_session(&sid).is_some()
                            {
                                notify_session_closed(&hub2, &s, "timeout", None);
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
            if conn.role != Role::Host {
                hub::send_error(
                    conn,
                    ErrorCode::Forbidden,
                    "only hosts may send session.accept",
                    ref_id,
                );
                return None;
            }
            let sid = match env.session_id.as_deref() {
                Some(s) => s,
                None => {
                    hub::send_error(conn, ErrorCode::InvalidRequest, "session_id required", ref_id);
                    return None;
                }
            };
            let session = match hub.session(sid) {
                Some(s) if s.host_id == conn.identity => s,
                _ => {
                    hub::send_error(conn, ErrorCode::SessionNotFound, "session not found", ref_id);
                    return None;
                }
            };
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
            session.set_active();
            let host_conn = hub.conn(&session.host_id);
            let ctrl_conn = hub.conn(&session.controller_id);
            let host_meta = json!({
                "device_id": session.host_id,
                "name": host_conn.as_ref().map(|c| c.name.clone()).unwrap_or_default(),
                "platform": host_conn.as_ref().map(|c| c.platform.clone()).unwrap_or_default(),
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
                        "max_stream_fps": 20,
                        "max_input_msg_per_sec": MAX_INPUT_MSG_PER_SEC,
                    },
                }),
            )
            .with_session(&session.id);
            if let Some(c) = ctrl_conn {
                hub::send_env(&c, &opened);
            }
            if let Some(h) = host_conn {
                hub::send_env(&h, &opened);
            }
        }

        "session.reject" => {
            if conn.role != Role::Host {
                hub::send_error(conn, ErrorCode::Forbidden, "only hosts may send session.reject", ref_id);
                return None;
            }
            let sid = match env.session_id.as_deref() {
                Some(s) => s,
                None => {
                    hub::send_error(conn, ErrorCode::InvalidRequest, "session_id required", ref_id);
                    return None;
                }
            };
            let session = match hub.session(sid) {
                Some(s) if s.host_id == conn.identity => s,
                _ => {
                    hub::send_error(conn, ErrorCode::SessionNotFound, "session not found", ref_id);
                    return None;
                }
            };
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
            let session = match hub.session(sid) {
                Some(s) => s,
                None => {
                    hub::send_error(conn, ErrorCode::SessionNotFound, "session not found", ref_id);
                    return None;
                }
            };
            let member = session.host_id == conn.identity || session.controller_id == conn.identity;
            if !member {
                hub::send_error(conn, ErrorCode::Forbidden, "not a member of this session", ref_id);
                return Some((close_code::FORBIDDEN, "FORBIDDEN"));
            }
            if hub.remove_session(&session.id).is_some() {
                notify_session_closed(hub, &session, "user_closed", None);
            }
        }

        "input" => {
            if conn.role != Role::Controller {
                hub::send_error(conn, ErrorCode::Forbidden, "only controllers may send input", ref_id);
                return None;
            }
            let sid = match env.session_id.as_deref() {
                Some(s) => s,
                None => {
                    hub::send_error(conn, ErrorCode::InvalidRequest, "session_id required", ref_id);
                    return None;
                }
            };
            let session = match hub.session(sid) {
                Some(s) if s.controller_id == conn.identity && s.state() == SessionState::Active => s,
                Some(s) if s.controller_id == conn.identity => {
                    hub::send_error(conn, ErrorCode::SessionNotFound, "session is not active", ref_id);
                    return None;
                }
                _ => {
                    hub::send_error(conn, ErrorCode::SessionNotFound, "session not found", ref_id);
                    return None;
                }
            };
            let action = match env.payload.get("action") {
                Some(v) => match validate_action_value(v) {
                    Ok(a) => a,
                    Err(e) => {
                        hub::send_error(conn, e.code, &e.message, ref_id);
                        return None;
                    }
                },
                None => {
                    hub::send_error(conn, ErrorCode::InvalidAction, "payload.action required", ref_id);
                    return None;
                }
            };
            let _ = action;
            let now = now_ms();
            if !input_bucket.allow(now) {
                let since = *input_over_since.get_or_insert(now);
                hub::send_error(conn, ErrorCode::RateLimited, "input rate exceeded", ref_id);
                if now.saturating_sub(since) >= 5_000 {
                    return Some((close_code::RATE_LIMITED, "RATE_LIMITED"));
                }
                return None;
            }
            *input_over_since = None;
            if let Some(host) = hub.conn(&session.host_id) {
                hub::send_env(&host, &forward(env, &session));
            }
        }

        "mode.get" | "mode.set" | "stream.configure" => {
            if conn.role != Role::Controller {
                hub::send_error(conn, ErrorCode::Forbidden, "controller-only message", ref_id);
                return None;
            }
            if env.msg_type == "stream.configure" {
                if let Some(p) = env.payload.get("preset") {
                    if !matches!(p.as_str(), Some("low" | "balanced" | "high")) {
                        hub::send_error(
                            conn,
                            ErrorCode::InvalidRequest,
                            "preset must be low|balanced|high",
                            ref_id,
                        );
                        return None;
                    }
                }
            }
            let sid = match env.session_id.as_deref() {
                Some(s) => s,
                None => {
                    hub::send_error(conn, ErrorCode::InvalidRequest, "session_id required", ref_id);
                    return None;
                }
            };
            let session = match hub.session(sid) {
                Some(s) if s.controller_id == conn.identity && s.state() == SessionState::Active => s,
                _ => {
                    hub::send_error(conn, ErrorCode::SessionNotFound, "session not found", ref_id);
                    return None;
                }
            };
            if let Some(host) = hub.conn(&session.host_id) {
                hub::send_env(&host, &forward(env, &session));
            }
        }

        "mode.state" | "stream.state" => {
            if conn.role != Role::Host {
                hub::send_error(conn, ErrorCode::Forbidden, "host-only message", ref_id);
                return None;
            }
            let sid = match env.session_id.as_deref() {
                Some(s) => s,
                None => {
                    hub::send_error(conn, ErrorCode::InvalidRequest, "session_id required", ref_id);
                    return None;
                }
            };
            let session = match hub.session(sid) {
                Some(s) if s.host_id == conn.identity && s.state() == SessionState::Active => s,
                _ => {
                    hub::send_error(conn, ErrorCode::SessionNotFound, "session not found", ref_id);
                    return None;
                }
            };
            if let Some(ctrl) = hub.conn(&session.controller_id) {
                hub::send_env(&ctrl, &forward(env, &session));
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
