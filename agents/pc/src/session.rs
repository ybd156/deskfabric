//! Host session engine: WebSocket hello, invite/accept, the frame pump,
//! input dispatch, stream/mode state, and the reconnect loop.
//!
//! The engine is generic over the WebSocket stream so the exact same code path
//! is exercised by the mock-relay integration tests (fake capture / fake input)
//! and by the real relay (DXGI/GDI capture + `SendInputBackend`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use rd_protocol::{
    build_frame, validate_action_value, ErrorCode, InputAction, Preset, FRAME_HEADER_LEN,
    MAX_FRAME_BYTES,
};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::error::Error as WsError;
use tokio_tungstenite::tungstenite::Message;

use crate::backoff::Backoff;
use crate::caps;
use crate::capture::FrameSource;
use crate::config::{self, Config};
use crate::display::{self, ScreenMetrics};
use crate::encode::encode_jpeg_bgra;
use crate::input::{InputBackend, InputError, InputExecutor};
use crate::p2p::{self, HostP2p, P2pEvent};
use crate::rest::RestClient;
use crate::secrets;
use crate::stream::{judge_frame_size, BudgetVerdict, StreamController};
use crate::timeutil::{format_utc, now_ms};

/// A static screen re-sends the last encoded frame after this much silence
/// (keep-alive; excluded from the adaptive fps/cost statistics).
const KEEPALIVE_IDLE: Duration = Duration::from_secs(1);

macro_rules! error {
    ($($arg:tt)*) => { crate::logger::error(&format!($($arg)*)) };
}
macro_rules! warn {
    ($($arg:tt)*) => { crate::logger::warn(&format!($($arg)*)) };
}
macro_rules! info {
    ($($arg:tt)*) => { crate::logger::info(&format!($($arg)*)) };
}
macro_rules! debug {
    ($($arg:tt)*) => { crate::logger::debug(&format!($($arg)*)) };
}

/// Console commands coming from stdin (or tests).
#[derive(Debug, Clone, PartialEq)]
pub enum ConsoleCmd {
    /// Create a pairing code and print it.
    PairCode,
    /// List paired controllers.
    Pairings,
    /// Revoke a paired controller.
    Unpair(String),
    /// Rotate the device token and reconnect with the new one.
    TokenRotate,
    /// Exit the agent.
    Quit,
}

/// One validated input action queued for the input worker.
#[derive(Debug, Clone)]
pub struct InputJob {
    pub session_id: String,
    pub id: Option<String>,
    pub action: InputAction,
    pub epoch: u64,
}

/// Result of a failed input execution, routed back to the session loop.
#[derive(Debug)]
pub struct InputResult {
    pub session_id: String,
    pub id: Option<String>,
    pub error: InputError,
}

/// Backends injected into the host engine.
pub struct HostBackends {
    pub capture: Option<Box<dyn crate::capture::CaptureBackend>>,
    pub input: Box<dyn InputBackend>,
}

/// Per-connection mutable host state.
pub struct HostEngine {
    pub cfg: Config,
    pub token: String,
    pub token_path: Option<PathBuf>,
    pub metrics: ScreenMetrics,
    pub default_preset: Preset,
    pub capture: Option<Box<dyn crate::capture::CaptureBackend>>,
    pub input_tx: mpsc::UnboundedSender<InputJob>,
    pub active_flag: Arc<AtomicBool>,
    pub epoch: Arc<AtomicU64>,
    pub rest: RestClient,
    pub active: Option<ActiveSession>,
    pub frames_sent_total: u64,
}

/// State of an accepted session.
pub struct ActiveSession {
    pub session_id: String,
    pub controller_id: String,
    pub stream: StreamController,
    pub next_frame: tokio::time::Instant,
    pub epoch: u64,
    pub capture_failures: u32,
    /// Last encoded frame (JPEG bytes, width, height) for static-screen
    /// keep-alives.
    pub last_frame: Option<(Vec<u8>, u16, u16)>,
    /// When the last frame (or keep-alive) was put on the wire.
    pub last_sent_at: Option<Instant>,
    /// Host-side WebRTC P2P answerer for this session (created on `p2p.offer`).
    /// While its DataChannel is open, binary frames go over P2P instead of WS.
    pub p2p: Option<HostP2p>,
    /// Last `cursor.state` snapshot put on the wire (dedupe + 2s heartbeat).
    pub last_cursor: Option<display::CursorState>,
    pub cursor_sent_at: Option<Instant>,
}

/// Why a connection ended.
#[derive(Debug, Clone, PartialEq)]
pub enum ConnectionEnd {
    /// Reconnect with backoff.
    Reconnect { reason: String },
    /// Relay rejected the device token: rotate it and reconnect.
    TokenInvalid { reason: String },
    /// Another connection took over this device identity (relay close 4011
    /// DEVICE_REPLACED) — usually a second client window running the same host.
    DeviceReplaced { reason: String },
    /// User asked to rotate the token.
    RotateRequested,
    /// User asked to quit.
    Quit,
}

/// Spawn the input worker. It executes queued actions sequentially on its own
/// task so a slow drag never stalls the capture pump. Jobs from a closed or
/// superseded session are skipped via the shared `active_flag` + `epoch`.
pub fn spawn_input_worker(
    mut backend: Box<dyn InputBackend>,
    metrics: ScreenMetrics,
    mut jobs: mpsc::UnboundedReceiver<InputJob>,
    results: mpsc::UnboundedSender<InputResult>,
    active_flag: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut executor = InputExecutor::new(metrics);
        while let Some(job) = jobs.recv().await {
            if !active_flag.load(Ordering::SeqCst) || job.epoch != epoch.load(Ordering::SeqCst) {
                debug!("input skipped (session no longer active)");
                continue;
            }
            match executor.execute(backend.as_mut(), &job.action).await {
                Ok(()) => debug!("input executed: id={:?} {:?}", job.id, job.action),
                Err(error) => {
                warn!("input execution failed: {} ({})", error.message(), error.code());
                let _ = results.send(InputResult {
                    session_id: job.session_id,
                    id: job.id,
                    error,
                });
                }
            }
        }
    })
}

async fn send_env<S>(sink: &mut S, value: Value) -> Result<(), WsError>
where
    S: futures_util::Sink<Message, Error = WsError> + Unpin,
{
    sink.send(Message::Text(value.to_string().into())).await
}

/// Send one binary video frame. When this session's P2P data channel is open
/// the frame goes over the DataChannel (same bytes as the WS frame); otherwise,
/// or if the P2P send fails, it goes over the WS relay. The returned error is
/// the WS send error only (fatal for the connection); a P2P failure silently
/// degrades to the relay.
async fn send_frame_bytes<S>(active: &ActiveSession, sink: &mut S, frame: Vec<u8>) -> Result<(), WsError>
where
    S: futures_util::Sink<Message, Error = WsError> + Unpin,
{
    if let Some(p2p) = active.p2p.as_ref() {
        if p2p.dc_open() && p2p.send_frame(&frame).await {
            return Ok(());
        }
    }
    sink.send(Message::Binary(frame.into())).await
}

fn error_envelope(session_id: Option<&str>, id: &str, code: ErrorCode, message: &str, ref_id: Option<&str>) -> Value {
    let mut payload = json!({
        "code": code.as_str(),
        "message": message,
        "retryable": false,
    });
    if let Some(r) = ref_id {
        payload["ref"] = Value::String(r.to_string());
    }
    let mut env = json!({"type": "error", "id": id, "payload": payload});
    if let Some(sid) = session_id {
        env["session_id"] = Value::String(sid.to_string());
    }
    env
}

fn state_envelope(kind: &str, session_id: &str, payload: Value) -> Value {
    json!({"type": kind, "session_id": session_id, "payload": payload})
}

/// Envelope for `p2p.*` signalling messages: `{type, id, session_id, payload}`.
/// The relay requires the envelope `session_id`, and `payload.session_id`
/// (when present) must equal it.
fn p2p_envelope(kind: &str, session_id: &str, payload: Value) -> Value {
    json!({
        "type": kind,
        "id": format!("p2p-{}", now_ms()),
        "session_id": session_id,
        "payload": payload,
    })
}

/// Delay before retrying a failed capture: 100 ms → 200 → 400 → 800 → 1600 → 2 s cap.
fn capture_retry_delay(failures: u32) -> Duration {
    let exp = failures.saturating_sub(1).min(5);
    let ms = 100u64.saturating_mul(1u64 << exp).min(2000);
    Duration::from_millis(ms)
}

/// Run one connection over `ws` until it closes or the user quits.
pub async fn run_connection<WS>(
    ws: WS,
    engine: &mut HostEngine,
    console_rx: &mut Option<mpsc::UnboundedReceiver<ConsoleCmd>>,
    input_rx: &mut mpsc::UnboundedReceiver<InputResult>,
    connected: &mut bool,
) -> ConnectionEnd
where
    WS: futures_util::Stream<Item = Result<Message, WsError>>
        + futures_util::Sink<Message, Error = WsError>
        + Unpin,
{
    let (mut sink, mut stream) = ws.split();
    let hello = json!({
        "type": "hello",
        "id": "h-1",
        "payload": {
            "proto": 1,
            "role": "host",
            "device_id": engine.cfg.device_id,
            "token": engine.token,
            "client": {
                "name": engine.cfg.name,
                "platform": "windows",
                "version": engine.cfg.client_version,
            }
        }
    });
    if let Err(e) = send_env(&mut sink, hello).await {
        return ConnectionEnd::Reconnect {
            reason: format!("sending hello: {e}"),
        };
    }

    // ---- wait for hello.ok (relay gives us 5 s; allow 10 s for slow links) ----
    let hello_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        match tokio::time::timeout_at(hello_deadline, stream.next()).await {
            Err(_) => {
                return ConnectionEnd::Reconnect {
                    reason: "hello.ok timeout".into(),
                }
            }
            Ok(None) => {
                return ConnectionEnd::Reconnect {
                    reason: "connection closed during hello".into(),
                }
            }
            Ok(Some(Err(e))) => {
                return ConnectionEnd::Reconnect {
                    reason: format!("ws error during hello: {e}"),
                }
            }
            Ok(Some(Ok(Message::Text(t)))) => {
                let v: Value = match serde_json::from_str(&t) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                match v.get("type").and_then(|x| x.as_str()) {
                    Some("hello.ok") => {
                        let limits = &v["payload"]["limits"];
                        *connected = true;
                        info!(
                            "connected to relay: hello.ok (device_id={}, hello_timeout_ms={})",
                            engine.cfg.device_id, limits["hello_timeout_ms"]
                        );
                        break;
                    }
                    Some("error") => {
                        let code = v["payload"]["code"].as_str().unwrap_or("").to_string();
                        let message = v["payload"]["message"].as_str().unwrap_or("").to_string();
                        if code.starts_with("AUTH") {
                            return ConnectionEnd::TokenInvalid {
                                reason: format!("hello rejected: {code} {message}"),
                            };
                        }
                        return ConnectionEnd::Reconnect {
                            reason: format!("hello rejected: {code} {message}"),
                        };
                    }
                    _ => continue,
                }
            }
            Ok(Some(Ok(Message::Ping(p)))) => {
                let _ = sink.send(Message::Pong(p)).await;
            }
            Ok(Some(Ok(_))) => {}
        }
    }

    // ---- main loop ----
    let mut next_frame: Option<tokio::time::Instant> = None;
    let mut err_seq: u32 = 0;
    let mut next_err_id = || {
        err_seq = err_seq.wrapping_add(1);
        format!("e-{err_seq}")
    };

    // Events from the WebRTC callbacks of this connection's PeerConnection(s):
    // local ICE candidates, data-channel open/close, peer-connection failure.
    let (p2p_tx, mut p2p_rx) = mpsc::unbounded_channel::<P2pEvent>();

    loop {
        let frame_sleep = async {
            match next_frame {
                Some(t) => tokio::time::sleep_until(t).await,
                None => std::future::pending::<()>().await,
            }
        };
        let cmd_fut = async {
            match console_rx.as_mut() {
                Some(rx) => rx.recv().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            msg = stream.next() => {
                let Some(msg) = msg else {
                    return ConnectionEnd::Reconnect { reason: "relay closed the connection".into() };
                };
                let msg = match msg {
                    Ok(m) => m,
                    Err(e) => return ConnectionEnd::Reconnect { reason: format!("ws error: {e}") },
                };
                match msg {
                    Message::Text(t) => {
                        let v: Value = match serde_json::from_str(&t) {
                            Ok(v) => v,
                            Err(e) => { warn!("ignoring non-JSON control message: {e}"); continue; }
                        };
                        let mtype = v.get("type").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        match mtype.as_str() {
                            "session.invite" => {
                                let sid = v.get("session_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                                let controller = &v["payload"]["controller"];
                                let controller_id = controller["controller_id"].as_str().unwrap_or("").to_string();
                                let controller_name = controller["name"].as_str().unwrap_or("controller").to_string();
                                let controller_platform = controller["platform"].as_str().unwrap_or("").to_string();
                                let requested = v["payload"]["requested"]["preset"]
                                    .as_str()
                                    .and_then(Preset::parse)
                                    .unwrap_or(engine.default_preset);

                                if engine.active.is_some() {
                                    info!("session.invite from {controller_name}: rejecting (busy)");
                                    let reject = json!({
                                        "type": "session.reject", "session_id": sid,
                                        "payload": {"reason": "busy", "detail": "host is already in a session"}
                                    });
                                    if send_env(&mut sink, reject).await.is_err() {
                                        return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                                    }
                                    continue;
                                }
                                let Some(cap) = engine.capture.as_mut() else {
                                    info!("session.invite from {controller_name}: rejecting (unsupported: no capture backend)");
                                    let reject = json!({
                                        "type": "session.reject", "session_id": sid,
                                        "payload": {"reason": "unsupported", "detail": "capture unavailable"}
                                    });
                                    if send_env(&mut sink, reject).await.is_err() {
                                        return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                                    }
                                    continue;
                                };
                                let spec = requested.spec();
                                if let Err(e) = cap.set_target(spec.long_edge) {
                                    warn!("capture set_target failed: {e}");
                                    let reject = json!({
                                        "type": "session.reject", "session_id": sid,
                                        "payload": {"reason": "unsupported", "detail": "capture backend failed"}
                                    });
                                    if send_env(&mut sink, reject).await.is_err() {
                                        return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                                    }
                                    continue;
                                }
                                let caps_payload = caps::capabilities_for(cap.name());
                                let accept = json!({
                                    "type": "session.accept",
                                    "session_id": sid,
                                    "payload": {
                                        "capabilities": caps_payload,
                                        "stream": {
                                            "preset": spec.preset,
                                            "fps": spec.fps,
                                            "long_edge": spec.long_edge,
                                            "quality": spec.quality,
                                            "max_bitrate_kbps": spec.max_bitrate_kbps,
                                        }
                                    }
                                });
                                info!(
                                    "session.invite from {controller_name} ({controller_id}/{controller_platform}): accepting (preset={} fps={} long_edge={} q={} max_bitrate_kbps={})",
                                    spec.preset, spec.fps, spec.long_edge, spec.quality, spec.max_bitrate_kbps
                                );
                                if send_env(&mut sink, accept).await.is_err() {
                                    return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                                }
                                let now = tokio::time::Instant::now();
                                let epoch = engine.epoch.fetch_add(1, Ordering::SeqCst) + 1;
                                engine.active_flag.store(true, Ordering::SeqCst);
                                engine.active = Some(ActiveSession {
                                    session_id: sid,
                                    controller_id,
                                    stream: StreamController::new(spec),
                                    next_frame: now,
                                    epoch,
                                    capture_failures: 0,
                                    last_frame: None,
                                    last_sent_at: None,
                                    p2p: None,
                                    last_cursor: None,
                                    cursor_sent_at: None,
                                });
                                next_frame = Some(now);
                            }
                            "session.opened" => {
                                if let Some(active) = engine.active.as_mut() {
                                    debug!("session.opened echoed by relay for {}", active.session_id);
                                }
                            }
                            "session.closed" => {
                                let sid = v.get("session_id").and_then(|x| x.as_str()).unwrap_or("");
                                let reason = v["payload"]["reason"].as_str().unwrap_or("");
                                let matches = match engine.active.as_ref() {
                                    Some(a) => sid.is_empty() || a.session_id == sid,
                                    None => false,
                                };
                                if matches {
                                    let mut active = engine.active.take().unwrap();
                                    let seq = active.stream.frame_seq();
                                    // Tear down the P2P leg of this session (if any)
                                    // and drop its queued events.
                                    if let Some(mut host) = active.p2p.take() {
                                        host.close().await;
                                    }
                                    while p2p_rx.try_recv().is_ok() {}
                                    engine.active_flag.store(false, Ordering::SeqCst);
                                    // invalidate queued input for the old session
                                    engine.epoch.fetch_add(1, Ordering::SeqCst);
                                    next_frame = None;
                                    info!("session {} closed by relay (reason={reason}); streaming stopped after {seq} frames", active.session_id);
                                } else {
                                    debug!("ignoring session.closed for {} (reason={reason})", sid);
                                }
                            }
                            "input" => {
                                let sid = v.get("session_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                                let id = v.get("id").and_then(|x| x.as_str()).map(|s| s.to_string());
                                let ref_id = id.as_deref();
                                let Some(active) = engine.active.as_ref() else {
                                    debug!("input received with no active session; ignored");
                                    continue;
                                };
                                if active.session_id != sid {
                                    debug!("input for non-active session {sid}; ignored");
                                    continue;
                                }
                                let epoch = active.epoch;
                                let action_val = v.get("payload").and_then(|p| p.get("action"));
                                match action_val.map(validate_action_value) {
                                    Some(Ok(action)) => {
                                        let job = InputJob { session_id: sid.clone(), id, action, epoch };
                                        if engine.input_tx.send(job).is_err() {
                                            error!("input worker is gone");
                                        }
                                    }
                                    Some(Err(e)) => {
                                        let eid = next_err_id();
                                        let env = error_envelope(Some(&sid), &eid, ErrorCode::InvalidAction, &e.message, ref_id);
                                        let _ = send_env(&mut sink, env).await;
                                    }
                                    None => {
                                        let eid = next_err_id();
                                        let env = error_envelope(Some(&sid), &eid, ErrorCode::InvalidAction, "payload.action required", ref_id);
                                        let _ = send_env(&mut sink, env).await;
                                    }
                                }
                            }
                            "stream.configure" => {
                                let sid = v.get("session_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                                let id = v.get("id").and_then(|x| x.as_str()).map(|s| s.to_string());
                                let Some(active) = engine.active.as_mut() else {
                                    debug!("stream.configure with no active session; ignored");
                                    continue;
                                };
                                if active.session_id != sid {
                                    debug!("stream.configure for non-active session; ignored");
                                    continue;
                                }
                                let payload = &v["payload"];
                                let preset = payload.get("preset").and_then(|x| x.as_str());
                                let fps = payload.get("fps").and_then(|x| x.as_i64());
                                let long_edge = payload.get("long_edge").and_then(|x| x.as_i64());
                                let quality = payload.get("quality").and_then(|x| x.as_i64());
                                let max_bitrate_kbps =
                                    payload.get("max_bitrate_kbps").and_then(|x| x.as_i64());
                                let now_std = Instant::now();
                                match active.stream.apply_configure(
                                    preset,
                                    fps,
                                    long_edge,
                                    quality,
                                    max_bitrate_kbps,
                                    now_std,
                                ) {
                                    Ok(changed) => {
                                        let spec = active.stream.spec();
                                        if let Some(cap) = engine.capture.as_mut() {
                                            if let Err(e) = cap.set_target(spec.long_edge) {
                                                warn!("capture set_target failed: {e}");
                                            }
                                        }
                                        let period = active.stream.period();
                                        let next = tokio::time::Instant::now() + period;
                                        active.next_frame = next;
                                        next_frame = Some(next);
                                        info!(
                                            "stream.configure: preset={} fps={} long_edge={} quality={} max_bitrate_kbps={} (changed={changed})",
                                            spec.preset, spec.fps, spec.long_edge, spec.quality, spec.max_bitrate_kbps
                                        );
                                        if let Some(state) = active.stream.state_due(now_std, true) {
                                            let env = state_envelope("stream.state", &active.session_id, state);
                                            if send_env(&mut sink, env).await.is_err() {
                                                return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                                            }
                                        }
                                        let _ = id;
                                    }
                                    Err(msg) => {
                                        let eid = next_err_id();
                                        let env = error_envelope(Some(&sid), &eid, ErrorCode::InvalidRequest, &msg, id.as_deref());
                                        let _ = send_env(&mut sink, env).await;
                                    }
                                }
                            }
                            "mode.get" => {
                                let sid = v.get("session_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                                let env = state_envelope("mode.state", &sid, caps::mode_state_payload());
                                if send_env(&mut sink, env).await.is_err() {
                                    return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                                }
                            }
                            "mode.set" => {
                                let sid = v.get("session_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                                let id = v.get("id").and_then(|x| x.as_str()).map(|s| s.to_string());
                                let mode = v["payload"]["mode"].as_str().unwrap_or("");
                                match mode {
                                    "nonroot" | "auto" => {}
                                    "root" => {
                                        let eid = next_err_id();
                                        let env = error_envelope(
                                            Some(&sid), &eid, ErrorCode::UnsupportedAction,
                                            "root mode is not available on Windows", id.as_deref(),
                                        );
                                        let _ = send_env(&mut sink, env).await;
                                    }
                                    other => {
                                        let eid = next_err_id();
                                        let env = error_envelope(
                                            Some(&sid), &eid, ErrorCode::InvalidAction,
                                            &format!("mode must be auto|root|nonroot (got {other:?})"), id.as_deref(),
                                        );
                                        let _ = send_env(&mut sink, env).await;
                                    }
                                }
                                // `mode.state` is the only confirmation of `mode.set`.
                                let env = state_envelope("mode.state", &sid, caps::mode_state_payload());
                                if send_env(&mut sink, env).await.is_err() {
                                    return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                                }
                            }
                            "error" => {
                                let code = v["payload"]["code"].as_str().unwrap_or("");
                                let msg = v["payload"]["message"].as_str().unwrap_or("");
                                let rf = v["payload"]["ref"].as_str().unwrap_or("");
                                warn!("relay error {code}: {msg} (ref={rf})");
                            }
                            "ping" => { /* relay answers pings itself; ignore */ }
                            "pong" => {}
                            // ---- P2P signalling (docs/PROTOCOL.md §10) ----
                            "p2p.offer" => {
                                let sid = v.get("session_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                                let payload = v.get("payload").cloned().unwrap_or(Value::Null);
                                let Some(active) = engine.active.as_mut() else {
                                    debug!("p2p.offer with no active session; ignored");
                                    continue;
                                };
                                if active.session_id != sid {
                                    debug!("p2p.offer for non-active session {sid}; ignored");
                                    continue;
                                }
                                let offer_sdp = match p2p::parse_offer_sdp(&payload) {
                                    Ok(s) => s,
                                    Err(reason) => {
                                        warn!("p2p.offer invalid ({reason})");
                                        let env = p2p_envelope("p2p.failed", &sid, p2p::failed_payload(&sid, reason));
                                        let _ = send_env(&mut sink, env).await;
                                        continue;
                                    }
                                };
                                // Drop any events left over from an older PeerConnection.
                                while p2p_rx.try_recv().is_ok() {}
                                let mut host = HostP2p::new(p2p_tx.clone());
                                match host.handle_offer(&offer_sdp).await {
                                    Ok(answer_sdp) => {
                                        let env = p2p_envelope("p2p.answer", &sid, p2p::answer_payload(&sid, &answer_sdp));
                                        if send_env(&mut sink, env).await.is_err() {
                                            return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                                        }
                                        info!(
                                            "p2p: answer sent for session {sid} ({} SDP bytes); frames stay on WS until the data channel opens",
                                            answer_sdp.len()
                                        );
                                        active.p2p = Some(host);
                                    }
                                    Err(reason) => {
                                        warn!("p2p: offer handling failed ({reason}); staying on WS relay");
                                        let env = p2p_envelope("p2p.failed", &sid, p2p::failed_payload(&sid, reason));
                                        let _ = send_env(&mut sink, env).await;
                                    }
                                }
                            }
                            "p2p.ice" => {
                                let sid = v.get("session_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                                let payload = v.get("payload").cloned().unwrap_or(Value::Null);
                                let Some(active) = engine.active.as_mut() else {
                                    debug!("p2p.ice with no active session; ignored");
                                    continue;
                                };
                                if active.session_id != sid {
                                    debug!("p2p.ice for non-active session {sid}; ignored");
                                    continue;
                                }
                                let Some(host) = active.p2p.as_ref() else {
                                    debug!("p2p.ice with no PeerConnection; ignored");
                                    continue;
                                };
                                match p2p::parse_ice_candidate(&payload) {
                                    Ok(Some(cand)) => {
                                        if let Err(e) = host.add_ice_candidate(cand).await {
                                            debug!("p2p: add_ice_candidate failed ({e}); ignored");
                                        }
                                    }
                                    Ok(None) => { /* end-of-candidates */ }
                                    Err(e) => debug!("p2p.ice malformed ({e}); ignored"),
                                }
                            }
                            "p2p.failed" => {
                                let sid = v.get("session_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                                let reason = v["payload"]["reason"].as_str().unwrap_or("remote_failed").to_string();
                                if let Some(active) = engine.active.as_mut() {
                                    if active.session_id == sid {
                                        if let Some(mut host) = active.p2p.take() {
                                            host.close().await;
                                        }
                                        info!("p2p: controller reported failure ({reason}); PeerConnection closed, staying on WS relay");
                                    }
                                }
                            }
                            "p2p.answer" => {
                                // Host is always the answerer; it never sends offers.
                                debug!("ignoring p2p.answer (host does not send offers)");
                            }
                            other => {
                                debug!("ignoring unsupported message type from relay: {other}");
                            }
                        }
                    }
                    Message::Binary(b) => {
                        warn!("unexpected binary message from relay ({} bytes); ignored", b.len());
                    }
                    Message::Ping(p) => {
                        if sink.send(Message::Pong(p)).await.is_err() {
                            return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                        }
                    }
                    Message::Pong(_) | Message::Frame(_) => {}
                    Message::Close(frame) => {
                        let (code, reason) = match frame {
                            Some(f) => (u16::from(f.code), f.reason.to_string()),
                            None => (0, String::new()),
                        };
                        if code == 4002 {
                            return ConnectionEnd::TokenInvalid {
                                reason: format!("relay closed with 4002 AUTH_FAILED ({reason})"),
                            };
                        }
                        if code == 4011 {
                            return ConnectionEnd::DeviceReplaced {
                                reason: format!("relay closed with 4011 DEVICE_REPLACED ({reason})"),
                            };
                        }
                        return ConnectionEnd::Reconnect {
                            reason: format!("relay closed connection: code={code} reason={reason}"),
                        };
                    }
                }
            }
            // ---- P2P events from the webrtc callbacks ----
            ev = p2p_rx.recv() => {
                if let Some(ev) = ev {
                match ev {
                    P2pEvent::LocalCandidate(cand) => {
                        if let Some(active) = engine.active.as_ref() {
                            if active.p2p.is_some() {
                                let sid = active.session_id.clone();
                                let env = p2p_envelope("p2p.ice", &sid, p2p::ice_payload(&sid, &cand));
                                if send_env(&mut sink, env).await.is_err() {
                                    return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                                }
                            }
                        }
                    }
                    P2pEvent::DcOpen => {
                        info!("p2p: data channel open — frames now go over P2P");
                    }
                    P2pEvent::DcClosed => {
                        info!("p2p: data channel closed — frames fall back to the WS relay");
                    }
                    P2pEvent::Failed(reason) => {
                        warn!("p2p: peer connection failed ({reason}) — frames stay on the WS relay");
                        if let Some(active) = engine.active.as_mut() {
                            if let Some(mut host) = active.p2p.take() {
                                host.close().await;
                            }
                            let sid = active.session_id.clone();
                            let env = p2p_envelope("p2p.failed", &sid, p2p::failed_payload(&sid, &reason));
                            let _ = send_env(&mut sink, env).await;
                        }
                    }
                }
                } else {
                    // `p2p_tx` lives as long as this connection, so the channel
                    // only closes at teardown; yield instead of spinning hot.
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
            res = input_rx.recv() => {
                if let Some(res) = res {
                    if let Some(active) = engine.active.as_ref() {
                        if active.session_id == res.session_id {
                            let eid = next_err_id();
                            let code = if res.error.code() == "UNSUPPORTED_ACTION" {
                                ErrorCode::UnsupportedAction
                            } else {
                                ErrorCode::ActionFailed
                            };
                            let env = error_envelope(Some(&active.session_id), &eid, code, res.error.message(), res.id.as_deref());
                            if send_env(&mut sink, env).await.is_err() {
                                return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                            }
                        }
                    }
                }
            }
            _ = frame_sleep => {
                let Some(active) = engine.active.as_mut() else {
                    next_frame = None;
                    continue;
                };
                let period = active.stream.period();
                let due = active.next_frame;
                let started = Instant::now();

                // ---- live cursor overlay (cursor.state, ≤25 Hz + 2 s heartbeat) ----
                {
                    let cur = display::cursor_state(&engine.metrics);
                    let changed = active.last_cursor.as_ref() != Some(&cur);
                    let since = active
                        .cursor_sent_at
                        .map(|t| started.saturating_duration_since(t));
                    let throttle_ok = since.map(|d| d >= Duration::from_millis(40)).unwrap_or(true);
                    let heartbeat = since.map(|d| d >= Duration::from_secs(2)).unwrap_or(true);
                    if (changed && throttle_ok) || heartbeat {
                        let env = state_envelope(
                            "cursor.state",
                            &active.session_id,
                            json!({
                                "x": (cur.x * 10000.0).round() / 10000.0,
                                "y": (cur.y * 10000.0).round() / 10000.0,
                                "visible": cur.visible,
                                "shape": cur.shape,
                            }),
                        );
                        if send_env(&mut sink, env).await.is_err() {
                            return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                        }
                        active.last_cursor = Some(cur);
                        active.cursor_sent_at = Some(started);
                    }
                }

                // ---- capture ----
                let captured = match engine.capture.as_mut() {
                    Some(c) => c.capture(),
                    None => Err("capture backend unavailable".to_string()),
                };
                let mut stepped = false;
                let mut idle_tick = false;
                // Non-zero when this tick captured nothing because the screen
                // is unavailable (locked desktop / display asleep): retry on a
                // backoff instead of closing the session.
                let mut capture_retry: Option<Duration> = None;
                // Set when `stream.screen_available` flipped this tick so the
                // controller is told right away.
                let mut screen_changed = false;
                // Extra spacing needed after this tick's frame so the average
                // bitrate stays within `max_bitrate_kbps` (None = not paced).
                let mut budget_next: Option<std::time::Duration> = None;
                match captured {
                    Ok(FrameSource::Fresh { width, height, bgra }) => {
                        active.capture_failures = 0;
                        if active.stream.set_screen_available(true) {
                            screen_changed = true;
                        }
                        let spec = active.stream.spec();
                        let quality = spec.quality;
                        let max_jpeg = MAX_FRAME_BYTES.saturating_sub(FRAME_HEADER_LEN);
                        // ---- H.264 over the P2P video track ----
                        // When the browser negotiated `m=video`, the screen is
                        // sent as an H.264 media track and the JPEG/DataChannel
                        // path is skipped entirely (it remains the fallback if
                        // WebRTC video is unavailable or fails mid-session).
                        let mut video_done = false;
                        if active
                            .p2p
                            .as_ref()
                            .map(|p| p.video_ready())
                            .unwrap_or(false)
                        {
                            let video_len = match active.p2p.as_ref() {
                                Some(host) => {
                                    host.send_video(
                                        &bgra,
                                        width as usize,
                                        height as usize,
                                        spec.fps as u32,
                                        spec.max_bitrate_kbps,
                                    )
                                    .await
                                }
                                None => None,
                            };
                            if let Some(len) = video_len {
                                let seq = active.stream.frame_seq().wrapping_add(1);
                                let cost = started.elapsed();
                                let now_std = Instant::now();
                                active.stream.on_frame_sent(seq, cost, len, now_std);
                                // The media track holds the last frame; no JPEG
                                // keep-alive is needed while video is active.
                                active.last_frame = None;
                                active.last_sent_at = Some(now_std);
                                engine.frames_sent_total += 1;
                                if seq == 1 || seq % 60 == 0 {
                                    debug!(
                                        "video frame seq={seq} {width}x{height} {len} bytes cost={}ms",
                                        cost.as_millis()
                                    );
                                }
                                if let Some(new_spec) = active.stream.maybe_step_down(now_std) {
                                    info!(
                                        "adaptive stepdown → preset={} fps={} long_edge={} quality={}",
                                        new_spec.preset,
                                        new_spec.fps,
                                        new_spec.long_edge,
                                        new_spec.quality
                                    );
                                    if let Some(cap) = engine.capture.as_mut() {
                                        if let Err(e) = cap.set_target(new_spec.long_edge) {
                                            warn!("capture set_target failed: {e}");
                                        }
                                    }
                                    stepped = true;
                                }
                                if let Some(state) = active.stream.state_due(now_std, stepped) {
                                    let env = state_envelope(
                                        "stream.state",
                                        &active.session_id,
                                        state,
                                    );
                                    if send_env(&mut sink, env).await.is_err() {
                                        return ConnectionEnd::Reconnect {
                                            reason: "ws send failed".into(),
                                        };
                                    }
                                }
                                video_done = true;
                            }
                        }
                        if !video_done {
                        // ---- encode, then respect the bitrate budget ----
                        // Up to 2× the soft limit: send as-is and stretch the
                        // next capture (pacing). Above that: one re-encode at
                        // a lower quality (≥ 40), then send + pace even if it
                        // is still over. Never drop for budget; only
                        // MAX_FRAME_BYTES / encode failures drop a frame.
                        let mut jpeg_out: Option<Vec<u8>> = None;
                        let mut drop_reason: Option<String> = None;
                        match encode_jpeg_bgra(&bgra, width, height, quality) {
                            Ok(first) => {
                                let (candidate, why) = match judge_frame_size(
                                    spec.max_bitrate_kbps,
                                    spec.fps,
                                    quality,
                                    first.len(),
                                ) {
                                    BudgetVerdict::Accept => (Some(first), None),
                                    BudgetVerdict::AcceptPaced => (Some(first), None),
                                    BudgetVerdict::Reencode { quality: q2 } => {
                                        match encode_jpeg_bgra(&bgra, width, height, q2) {
                                            Ok(second) => {
                                                debug!(
                                                    "bitrate budget: {} → {} bytes at q{q2} (cap {} kbps @ {} fps)",
                                                    first.len(),
                                                    second.len(),
                                                    spec.max_bitrate_kbps,
                                                    spec.fps
                                                );
                                                (Some(second), None)
                                            }
                                            Err(e) => (None, Some(format!("re-encode failed: {e}"))),
                                        }
                                    }
                                };
                                match candidate {
                                    Some(j) if j.len() <= max_jpeg => jpeg_out = Some(j),
                                    Some(j) => {
                                        drop_reason = Some(format!(
                                            "frame exceeds MAX_FRAME_BYTES: {} jpeg bytes > {max_jpeg}",
                                            j.len()
                                        ))
                                    }
                                    None => drop_reason = why,
                                }
                            }
                            Err(e) => {
                                warn!("JPEG encode failed: {e}");
                            }
                        }
                        if let Some(jpeg) = jpeg_out {
                                let seq = active.stream.frame_seq().wrapping_add(1);
                                let frame = build_frame(seq, now_ms(), width as u16, height as u16, &jpeg);
                                let frame_len = frame.len();
                                if let Err(e) = send_frame_bytes(active, &mut sink, frame).await {
                                    return ConnectionEnd::Reconnect { reason: format!("ws send failed: {e}") };
                                }
                                let cost = started.elapsed();
                                let now_std = Instant::now();
                                active.stream.on_frame_sent(seq, cost, frame_len, now_std);
                                // Pace the next frame so the average bitrate stays
                                // within the cap (0 = unlimited / no pacing).
                                budget_next = active.stream.pace_interval(frame_len);
                                active.last_frame = Some((jpeg, width as u16, height as u16));
                                active.last_sent_at = Some(now_std);
                                engine.frames_sent_total += 1;
                                if seq == 1 || seq % 60 == 0 {
                                    debug!(
                                        "frame seq={seq} {width}x{height} {} bytes cost={}ms",
                                        frame_len,
                                        cost.as_millis()
                                    );
                                }
                                // ---- adaptive step-down ----
                                if let Some(spec) = active.stream.maybe_step_down(now_std) {
                                    info!(
                                        "adaptive stepdown → preset={} fps={} long_edge={} quality={}",
                                        spec.preset, spec.fps, spec.long_edge, spec.quality
                                    );
                                    if let Some(cap) = engine.capture.as_mut() {
                                        if let Err(e) = cap.set_target(spec.long_edge) {
                                            warn!("capture set_target failed: {e}");
                                        }
                                    }
                                    stepped = true;
                                }
                                // ---- stream.state (≤1/s unless forced) ----
                                if let Some(state) = active.stream.state_due(now_std, stepped) {
                                    let env = state_envelope("stream.state", &active.session_id, state);
                                    if send_env(&mut sink, env).await.is_err() {
                                        return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                                    }
                                }
                        } else if let Some(why) = drop_reason {
                            // Deliberate host-side drop (bitrate cap / frame limit):
                            // counted as dropped, but not fed into the adaptive
                            // fps/cost statistics (the user's cap must not trigger a
                            // step-down).
                            let now_std = Instant::now();
                            active.stream.note_budget_drop(now_std);
                            idle_tick = true;
                            debug!("frame dropped: {why}");
                            if let Some(state) = active.stream.state_due(now_std, false) {
                                let env = state_envelope("stream.state", &active.session_id, state);
                                if send_env(&mut sink, env).await.is_err() {
                                    return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                                }
                            }
                        }
                        }
                    }
                    Ok(FrameSource::Unchanged) => {
                        // Static screen (DXGI Desktop Duplication has no new frame):
                        // an idle tick — not a drop, and not evidence for the
                        // adaptive step-down. Keep polling at the frame period.
                        idle_tick = true;
                        let now_std = Instant::now();
                        active.stream.note_idle(now_std);
                        // Keep-alive: after ~1 s of silence re-send the last encoded
                        // frame so a controller can tell "static screen" from
                        // "host stalled". Excluded from the fps/cost statistics.
                        let keepalive_due = active
                            .last_sent_at
                            .map(|t| now_std.saturating_duration_since(t) >= KEEPALIVE_IDLE)
                            .unwrap_or(false);
                        if keepalive_due {
                            if let Some((jpeg, w, h)) = active.last_frame.as_ref() {
                                let seq = active.stream.frame_seq().wrapping_add(1);
                                let frame = build_frame(seq, now_ms(), *w, *h, jpeg);
                                let frame_len = frame.len();
                                if let Err(e) = send_frame_bytes(active, &mut sink, frame).await {
                                    return ConnectionEnd::Reconnect { reason: format!("ws send failed: {e}") };
                                }
                                let now2 = Instant::now();
                                active.stream.on_keepalive_sent(seq, frame_len, now2);
                                active.last_sent_at = Some(now2);
                                engine.frames_sent_total += 1;
                                debug!("static screen: keep-alive seq={seq} {frame_len} bytes");
                            }
                        }
                        // Report the idle state (actual_fps 0, actual_kbps decaying)
                        // at most once per second.
                        if let Some(state) = active.stream.state_due(now_std, false) {
                            let env = state_envelope("stream.state", &active.session_id, state);
                            if send_env(&mut sink, env).await.is_err() {
                                return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                            }
                        }
                    }
                    Err(e) => {
                        active.capture_failures += 1;
                        let n = active.capture_failures;
                        if n == 1 || n % 60 == 0 {
                            warn!("capture failed ({n} consecutive), retrying with backoff: {e}");
                        }
                        if active.stream.set_screen_available(false) {
                            screen_changed = true;
                        }
                        // Screen capture dies when the desktop locks or the
                        // display sleeps (DXGI loses the output). Keep the
                        // session alive, let the controller show "screen
                        // unavailable", and resume when capture recovers.
                        let now_std = Instant::now();
                        active.stream.note_idle(now_std);
                        capture_retry = Some(capture_retry_delay(n));
                    }
                }
                if screen_changed {
                    let now_std = Instant::now();
                    if let Some(state) = active.stream.state_due(now_std, true) {
                        let env = state_envelope("stream.state", &active.session_id, state);
                        if send_env(&mut sink, env).await.is_err() {
                            return ConnectionEnd::Reconnect { reason: "ws send failed".into() };
                        }
                    }
                }

                // ---- pacing: schedule next frame, count skipped ticks as dropped ----
                let active = match engine.active.as_mut() {
                    Some(a) => a,
                    None => {
                        next_frame = None;
                        continue;
                    }
                };
                let now_tok = tokio::time::Instant::now();
                let period_tok = tokio::time::Duration::from_micros(period.as_micros() as u64);
                let mut next = due + period_tok;
                if let Some(delay) = capture_retry {
                    // Screen unavailable: poll again after the backoff delay.
                    next = now_tok + delay;
                } else if stepped {
                    next = now_tok + period_tok;
                } else if idle_tick {
                    // Static screen / budget drop: nothing was due, so a late
                    // wake-up is not a dropped frame. Just poll on the next period.
                    if next < now_tok {
                        next = now_tok + period_tok;
                    }
                } else if let Some(pace) = budget_next {
                    // Bitrate pacing: stretch the capture-start cadence to the
                    // evidence needed for this frame's size. `due` is when the
                    // frame's capture STARTED, so scheduling from `due` keeps
                    // the send interval at max(period, pace); scheduling from
                    // `now` (after capture+encode) added the whole encode time
                    // on top, turning a 60 fps target into ~12 fps and making
                    // the adaptive logic cascade down to 4–8 fps.
                    let pace_tok = tokio::time::Duration::from_nanos(pace.as_nanos() as u64);
                    next = due + period_tok.max(pace_tok);
                    if next < now_tok {
                        // Capture/encode overran even the stretched interval:
                        // start the next frame right away (never accumulate
                        // credit, which would burst past the bitrate cap).
                        next = now_tok;
                    }
                } else if now_tok > next + period_tok {
                    let missed = ((now_tok - next).as_micros() / period.as_micros().max(1)) as u64 + 1;
                    active.stream.note_dropped(missed);
                    debug!("stream behind schedule; dropped {missed} tick(s)");
                    next = now_tok + period_tok;
                }
                active.next_frame = next;
                next_frame = Some(next);
            }
            cmd = cmd_fut => {
                match cmd {
                    Some(ConsoleCmd::Quit) => return ConnectionEnd::Quit,
                    Some(ConsoleCmd::TokenRotate) => return ConnectionEnd::RotateRequested,
                    Some(ConsoleCmd::PairCode) => {
                        let rest = engine.rest.clone();
                        let token = engine.token.clone();
                        match tokio::task::spawn_blocking(move || rest.create_pairing_code(&token)).await {
                            Ok(Ok(pc)) => print_pair_code(&pc.code, pc.ttl_s, pc.expires_at),
                            Ok(Err(e)) => println!("创建配对码失败: {e}"),
                            Err(e) => println!("创建配对码任务失败: {e}"),
                        }
                    }
                    Some(ConsoleCmd::Pairings) => {
                        let rest = engine.rest.clone();
                        let token = engine.token.clone();
                        match tokio::task::spawn_blocking(move || rest.list_pairings(&token)).await {
                            Ok(Ok(v)) => print_pairings(&v),
                            Ok(Err(e)) => println!("获取配对列表失败: {e}"),
                            Err(e) => println!("获取配对列表任务失败: {e}"),
                        }
                    }
                    Some(ConsoleCmd::Unpair(cid)) => {
                        let rest = engine.rest.clone();
                        let token = engine.token.clone();
                        let cid2 = cid.clone();
                        match tokio::task::spawn_blocking(move || rest.delete_pairing(&token, &cid2)).await {
                            Ok(Ok(())) => println!("已解除配对: {cid}"),
                            Ok(Err(e)) => println!("解除配对失败: {e}"),
                            Err(e) => println!("解除配对任务失败: {e}"),
                        }
                    }
                    None => {
                        // console closed; disable the branch instead of spinning
                        *console_rx = None;
                    }
                }
            }
        }
    }
}

pub fn print_pair_code(code: &str, ttl_s: u64, expires_at: u64) {
    let exp = if expires_at > 0 {
        format!("{} ({} ms)", format_utc(expires_at), expires_at)
    } else {
        "?".to_string()
    };
    println!();
    println!("  ┌──────────────────────────────────────────┐");
    println!("  │  配对码: {code}                             │");
    println!("  │  有效期: {ttl_s} 秒，过期时间 {exp} │");
    println!("  │  在控制端输入该配对码完成配对             │");
    println!("  └──────────────────────────────────────────┘");
    println!();
}

pub fn print_pairings(v: &Value) {
    let list = v["controllers"].as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        println!("尚未有任何已配对的控制端。输入 code 创建配对码。");
        return;
    }
    println!("已配对控制端 ({}):", list.len());
    for c in list {
        println!(
            "  - {}  name={}  platform={}  online={}  paired_at={}",
            c["controller_id"].as_str().unwrap_or("?"),
            c["name"].as_str().unwrap_or("?"),
            c["platform"].as_str().unwrap_or("?"),
            c["online"].as_bool().unwrap_or(false),
            c["paired_at"].as_u64().unwrap_or(0),
        );
    }
    println!("使用 `unpair <controller_id>` 解除某个配对。");
}

/// Connection + backoff loop. Returns when the user quits, `max_seconds`
/// elapses (tests/CI), or a fatal local error occurs.
pub struct HostOptions {
    pub console_rx: Option<mpsc::UnboundedReceiver<ConsoleCmd>>,
    pub max_seconds: Option<u64>,
    pub max_frames: Option<u64>,
    /// Optional cooperative stop signal. When set to `true`, `run_host` tears
    /// down the current WebSocket/P2P connection and returns cleanly. Used by
    /// the GUI's in-process host (`rd-pc-client`) to stop/restart without
    /// spawning a child process.
    pub stop: Option<Arc<AtomicBool>>,
    /// Logged-in relay account token (`rdu_...`). When present, a revoked or
    /// unknown device token is healed automatically by re-registering this host
    /// device under the account (e.g. after the device was deleted in the
    /// admin console).
    pub account_token: Option<String>,
}

/// True when an optional stop flag has been raised.
pub fn stop_requested(stop: &Option<Arc<AtomicBool>>) -> bool {
    stop.as_ref()
        .map(|f| f.load(Ordering::SeqCst))
        .unwrap_or(false)
}

/// Resolve when `stop` is raised (or never, when no flag is configured).
async fn wait_for_stop(stop: Option<Arc<AtomicBool>>) {
    match stop {
        Some(flag) => {
            while !flag.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        }
        None => std::future::pending::<()>().await,
    }
}

/// Sleep for `delay`, returning `true` if a stop was requested first.
async fn sleep_or_stop(delay: Duration, stop: &Option<Arc<AtomicBool>>) -> bool {
    if stop_requested(stop) {
        return true;
    }
    tokio::select! {
        _ = tokio::time::sleep(delay) => stop_requested(stop),
        _ = wait_for_stop(stop.clone()) => true,
    }
}

pub async fn run_host(
    cfg: Config,
    token: String,
    token_path: Option<PathBuf>,
    backends: HostBackends,
    opts: HostOptions,
) -> Result<u64, String> {
    // Keep the machine and display awake while hosting so capture does not
    // stop when Windows would otherwise sleep or blank the screen.
    let _awake = display::AwakeGuard::new();
    let metrics = display::ScreenMetrics::current();
    let rest = RestClient::new(cfg.http_base());
    let default_preset = Preset::parse(&cfg.preset).unwrap_or(Preset::Balanced);

    let (input_tx, input_rx) = mpsc::unbounded_channel::<InputJob>();
    let (res_tx, mut res_rx) = mpsc::unbounded_channel::<InputResult>();
    let active_flag = Arc::new(AtomicBool::new(false));
    let epoch = Arc::new(AtomicU64::new(0));
    let worker = spawn_input_worker(
        backends.input,
        metrics,
        input_rx,
        res_tx,
        active_flag.clone(),
        epoch.clone(),
    );

    let mut engine = HostEngine {
        cfg,
        token,
        token_path,
        metrics,
        default_preset,
        capture: backends.capture,
        input_tx,
        active_flag,
        epoch,
        rest,
        active: None,
        frames_sent_total: 0,
    };

    let mut console_rx = opts.console_rx;
    let stop = opts.stop;
    let account_token = opts.account_token;
    let mut backoff = Backoff::new();
    let started = tokio::time::Instant::now();
    let deadline = opts.max_seconds.map(|s| started + Duration::from_secs(s));
    let mut replaced_error: Option<String> = None;

    let end_reason: ConnectionEnd = loop {
        if stop_requested(&stop) {
            info!("stop requested; shutting down host");
            break ConnectionEnd::Quit;
        }
        if let Some(max) = opts.max_frames {
            if engine.frames_sent_total >= max {
                info!("max_frames={max} reached (test mode); stopping");
                break ConnectionEnd::Quit;
            }
        }
        if let Some(d) = deadline {
            if tokio::time::Instant::now() >= d {
                break ConnectionEnd::Quit;
            }
        }
        let url = engine.cfg.ws_url();
        info!("connecting to relay {url}");
        let connect_result = tokio::select! {
            r = tokio_tungstenite::connect_async(&url) => Some(r),
            _ = wait_for_stop(stop.clone()) => None,
        };
        let Some(connect_result) = connect_result else {
            info!("stop requested while connecting; shutting down host");
            break ConnectionEnd::Quit;
        };
        match connect_result {
            Err(e) => {
                let delay = backoff.next_delay();
                warn!(
                    "connect to {url} failed: {e}; retrying in {} ms",
                    delay.as_millis()
                );
                if let Some(rest_secs) = remaining(deadline) {
                    if rest_secs <= delay {
                        let _ = sleep_or_stop(rest_secs, &stop).await;
                        break ConnectionEnd::Quit;
                    }
                }
                if sleep_or_stop(delay, &stop).await {
                    info!("stop requested during reconnect backoff; shutting down host");
                    break ConnectionEnd::Quit;
                }
            }
            Ok((ws, _resp)) => {
                let mut connected = false;
                let end = tokio::select! {
                    e = run_connection(ws, &mut engine, &mut console_rx, &mut res_rx, &mut connected) => e,
                    _ = wait_for_stop(stop.clone()) => ConnectionEnd::Quit,
                };
                // The WS connection ended: tear down any P2P leg it carried.
                // (A reconnect starts clean; the controller re-offers if needed.)
                if let Some(active) = engine.active.as_mut() {
                    if let Some(mut host) = active.p2p.take() {
                        host.close().await;
                    }
                }
                if connected {
                    // a healthy connection resets the reconnect backoff
                    backoff.reset();
                }
                match end {
                    ConnectionEnd::Quit => break ConnectionEnd::Quit,
                    ConnectionEnd::TokenInvalid { reason } => {
                        warn!("device token rejected ({reason}); rotating token");
                        let healed = match rotate_and_save(&engine).await {
                            Ok(new_token) => Ok(new_token),
                            Err(rotate_err) => {
                                error!("token rotation failed: {rotate_err}");
                                match account_token.as_deref() {
                                    Some(account) => {
                                        warn!("re-registering this host with the logged-in account");
                                        match re_register_and_save(&engine, account).await {
                                            Ok((device_id, new_token)) => {
                                                engine.cfg.device_id = device_id;
                                                info!("host re-registered with a fresh device identity");
                                                Ok(new_token)
                                            }
                                            Err(reg_err) => {
                                                error!("host re-registration failed: {reg_err}");
                                                Err(())
                                            }
                                        }
                                    }
                                    None => Err(()),
                                }
                            }
                        };
                        match healed {
                            Ok(new_token) => {
                                engine.token = new_token;
                                backoff.reset();
                            }
                            Err(()) => {
                                let delay = backoff.next_delay();
                                if let Some(rest_secs) = remaining(deadline) {
                                    if rest_secs <= delay {
                                        let _ = sleep_or_stop(rest_secs, &stop).await;
                                        break ConnectionEnd::Quit;
                                    }
                                }
                                if sleep_or_stop(delay, &stop).await {
                                    break ConnectionEnd::Quit;
                                }
                            }
                        }
                    }
                    ConnectionEnd::DeviceReplaced { reason } => {
                        error!("{reason}; another client instance is using this device identity");
                        replaced_error = Some(
                            "同一设备在另一处连接（可能打开了两个客户端窗口，或旧版本客户端仍在后台运行）。本机被控已停止，请关闭多余的窗口后重新启动本机被控。".to_string(),
                        );
                        break ConnectionEnd::Quit;
                    }
                    ConnectionEnd::RotateRequested => {
                        info!("token rotation requested from console");
                        match rotate_and_save(&engine).await {
                            Ok(new_token) => {
                                engine.token = new_token;
                                backoff.reset();
                            }
                            Err(e) => error!("token rotation failed: {e}"),
                        }
                    }
                    ConnectionEnd::Reconnect { reason } => {
                        let delay = backoff.next_delay();
                        info!("connection ended ({reason}); reconnecting in {} ms", delay.as_millis());
                        if let Some(rest_secs) = remaining(deadline) {
                            if rest_secs <= delay {
                                let _ = sleep_or_stop(rest_secs, &stop).await;
                                break ConnectionEnd::Quit;
                            }
                        }
                        if sleep_or_stop(delay, &stop).await {
                            info!("stop requested during reconnect backoff; shutting down host");
                            break ConnectionEnd::Quit;
                        }
                    }
                }
            }
        }
    };

    if let Some(message) = replaced_error {
        worker.abort();
        return Err(message);
    }
    worker.abort();
    info!(
        "agent stopped ({:?}); frames sent this process: {}",
        end_reason, engine.frames_sent_total
    );
    Ok(engine.frames_sent_total)
}

fn remaining(deadline: Option<tokio::time::Instant>) -> Option<Duration> {
    deadline.map(|d| d.saturating_duration_since(tokio::time::Instant::now()))
}

async fn rotate_and_save(engine: &HostEngine) -> Result<String, String> {
    let rest = engine.rest.clone();
    let old = engine.token.clone();
    let reg = tokio::task::spawn_blocking(move || rest.rotate_token(&old))
        .await
        .map_err(|e| format!("rotate task failed: {e}"))?
        .map_err(|e| e.to_string())?;
    if reg.device_id != engine.cfg.device_id {
        warn!(
            "token rotation returned device_id {} (expected {})",
            reg.device_id, engine.cfg.device_id
        );
    }
    if let Some(path) = &engine.token_path {
        secrets::save_token(path, &reg.device_token)?;
        info!("new device token saved to {}", path.display());
    } else {
        warn!("no token path configured; rotated token is kept in memory only");
    }
    Ok(reg.device_token)
}

/// Re-register this host device under the logged-in account, replacing a
/// revoked or unknown device token (for example after the admin console
/// deleted the device). Persists the new config + token and returns
/// `(device_id, device_token)`.
async fn re_register_and_save(
    engine: &HostEngine,
    account_token: &str,
) -> Result<(String, String), String> {
    let rest = engine.rest.clone();
    let account = account_token.to_string();
    let mut cfg = engine.cfg.clone();
    let name = cfg.name.clone();
    let platform = cfg.platform.clone();
    let version = cfg.client_version.clone();
    let reg = tokio::task::spawn_blocking(move || {
        rest.register(None, Some(&account), &name, &platform, &version)
    })
    .await
    .map_err(|e| format!("register task failed: {e}"))?
    .map_err(|e| e.to_string())?;
    cfg.device_id = reg.device_id.clone();
    if let Some(path) = &engine.token_path {
        secrets::save_token(path, &reg.device_token)?;
        if let Some(dir) = path.parent() {
            config::save(&dir.join("config.json"), &cfg)?;
        }
        info!(
            "new device registration saved (device_id={})",
            reg.device_id
        );
    } else {
        warn!("no token path configured; re-registered device is kept in memory only");
    }
    Ok((reg.device_id.clone(), reg.device_token.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_retry_delay_backs_off_and_caps() {
        assert_eq!(capture_retry_delay(1), Duration::from_millis(100));
        assert_eq!(capture_retry_delay(2), Duration::from_millis(200));
        assert_eq!(capture_retry_delay(3), Duration::from_millis(400));
        assert_eq!(capture_retry_delay(4), Duration::from_millis(800));
        assert_eq!(capture_retry_delay(5), Duration::from_millis(1600));
        assert_eq!(capture_retry_delay(6), Duration::from_millis(2000));
        assert_eq!(capture_retry_delay(60), Duration::from_millis(2000));
    }
}
