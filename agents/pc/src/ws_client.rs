//! Controller-side WebSocket session for the native Windows client.
//!
//! The GUI thread never blocks: a single background thread owns a
//! current-thread Tokio runtime plus the `tokio-tungstenite` connection. The
//! UI sends [`Command`]s through an unbounded channel and drains [`WsEvent`]s
//! every frame.
//!
//! Behaviour mirrors `clients/web/app.js` (PROTOCOL.md §4.6/§5/§6/§7/§8):
//! connect → `hello` (role controller) → `hello.ok` → `session.request` →
//! `session.opened` → binary frames + `input` / `stream.configure`; on drop
//! reconnect with 0.5/1/2/4/8/10 s backoff and re-request the session.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use rd_protocol::{
    validate_action_value, validate_frame, HEARTBEAT_TIMEOUT_MS, MAX_FRAME_BYTES, PROTO_VERSION,
};

/// Backoff schedule after a dropped connection (PROTOCOL.md §8), in ms.
pub const BACKOFF_MS: [u64; 6] = [500, 1_000, 2_000, 4_000, 8_000, 10_000];
/// Application-level ping period used to measure round-trip latency.
const PING_PERIOD: Duration = Duration::from_secs(2);
/// Cap on frames buffered for the UI before dropping the oldest (the UI
/// renders at ~60 fps; decoding every frame when the host sends 15 fps is
/// fine, but a stalled UI should never accumulate unbounded memory).
const EVENT_FRAME_CAP: usize = 8;

/// Options for one controller session worker.
#[derive(Debug, Clone)]
pub struct WsOptions {
    /// Full `ws://` or `wss://` relay URL including `/ws`.
    pub ws_url: String,
    /// Controller bearer token (`rdt_...`).
    pub token: String,
    /// `ctl_...` id from pairing.
    pub controller_id: String,
    /// Display name sent in `hello.client.name`.
    pub client_name: String,
    /// Host to request a session with.
    pub host_device_id: String,
    /// Stream preset for the initial `session.request`.
    pub preset: String,
}

/// Commands accepted from the UI while the worker is running.
#[derive(Debug, Clone)]
pub enum Command {
    /// `stream.configure` with a preset (optionally explicit
    /// fps/long_edge/quality/max_bitrate_kbps). The controller always fills
    /// every field: the protocol resets omitted fields to the preset base.
    Configure {
        preset: String,
        fps: Option<u32>,
        long_edge: Option<u32>,
        quality: Option<u32>,
        max_bitrate_kbps: Option<u32>,
    },
    /// Raw validated input action object (`pointer.click`, `key`, `text`, ...).
    Action(Value),
    /// Disconnect from the session (sends `session.close`).
    Close,
}

/// Events delivered to the UI thread.
#[derive(Debug, Clone)]
pub enum WsEvent {
    Connecting { attempt: u32 },
    Connected,
    HelloOk { controller_id: String },
    SessionOpened(SessionInfo),
    StreamState(StreamSpec),
    Frame(FrameData),
    Pong { rtt_ms: u64 },
    SessionError { code: String, message: String, retryable: bool },
    SessionClosed { reason: String, detail: Option<String>, remote: bool },
    Reconnecting { attempt: u32, delay_ms: u64, reason: String },
    Fatal { message: String },
    Closed { reason: String },
    Warning(String),
}

/// Capabilities advertised by the host in `session.opened`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Capabilities {
    pub pointer: Vec<String>,
    pub keys: Vec<String>,
    pub key_injection: bool,
    pub text: bool,
    /// `capabilities.backend.active` (or the legacy string form).
    pub backend: String,
    /// `capabilities.capture.backend` — active capture backend (`dxgi` | `gdi`).
    pub capture_backend: String,
    /// `capabilities.capture.max_fps` — capture ceiling advertised by the host
    /// (DXGI 60 / GDI 30; 0 = unknown).
    pub max_fps: u32,
}

impl Capabilities {
    pub fn supports_pointer(&self, action: &str) -> bool {
        self.pointer.iter().any(|p| p == action)
    }
    pub fn supports_key(&self, code: &str) -> bool {
        self.keys.iter().any(|k| k == code)
    }
    /// Fallback when a host omits capabilities: allow the documented whitelist
    /// and let the relay/host enforce it.
    pub fn permissive_default() -> Self {
        Capabilities {
            pointer: ["move", "click", "down", "up", "scroll", "drag"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            keys: rd_protocol::KEY_CODES.iter().map(|s| s.to_string()).collect(),
            key_injection: true,
            text: true,
            backend: String::new(),
            capture_backend: String::new(),
            max_fps: 0,
        }
    }
    pub fn has_capabilities(&self) -> bool {
        !self.pointer.is_empty() || !self.keys.is_empty()
    }
}

/// Stream state from `session.opened.stream` or `stream.state`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StreamSpec {
    pub preset: String,
    pub fps: u32,
    pub long_edge: u32,
    pub quality: u32,
    /// Bitrate cap in kbps (`0` = unlimited).
    pub max_bitrate_kbps: u32,
    pub actual_fps: u32,
    /// Measured wire rate in kbps (host-side, last 2 s).
    pub actual_kbps: u32,
    /// False while the host cannot capture the screen (locked desktop /
    /// display asleep). Hosts that do not send the field are treated as true.
    pub screen_available: bool,
}

fn str_vec(v: Option<&Value>, key: &str) -> Vec<String> {
    v.and_then(|x| x.get(key))
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default()
}

impl StreamSpec {
    pub fn from_value(v: &Value) -> Self {
        StreamSpec {
            preset: v.get("preset").and_then(|x| x.as_str()).unwrap_or("balanced").to_string(),
            fps: v.get("fps").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
            long_edge: v.get("long_edge").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
            quality: v.get("quality").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
            max_bitrate_kbps: v.get("max_bitrate_kbps").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
            actual_fps: v.get("actual_fps").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
            actual_kbps: v.get("actual_kbps").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
            screen_available: v
                .get("screen_available")
                .and_then(|x| x.as_bool())
                .unwrap_or(true),
        }
    }
}

/// Everything the UI needs from `session.opened`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionInfo {
    pub session_id: String,
    pub host_device_id: String,
    pub host_name: String,
    pub host_platform: String,
    pub proto: u64,
    pub capabilities: Capabilities,
    pub stream: StreamSpec,
    pub max_frame_bytes: u64,
    /// `limits.max_stream_fps` from the relay (0 = unknown).
    pub max_stream_fps: u32,
}

/// A decoded protocol-level frame (header validated, JPEG still compressed).
#[derive(Debug, Clone)]
pub struct FrameData {
    pub seq: u32,
    pub keyframe: bool,
    pub capture_ts_ms: u64,
    pub width: u16,
    pub height: u16,
    pub jpeg: Vec<u8>,
}

/// Monotonic counters shared with the UI (lock-free reads).
#[derive(Debug, Default)]
pub struct Shared {
    pub connected: AtomicBool,
    pub session_open: AtomicBool,
    pub frames_rx: AtomicU64,
    pub frames_invalid: AtomicU64,
    pub bytes_rx: AtomicU64,
    pub last_rtt_ms: AtomicU64,
}

/// Owned handle to the worker thread.
pub struct WsHandle {
    cmd_tx: Option<UnboundedSender<Command>>,
    evt_rx: UnboundedReceiver<WsEvent>,
    shared: Arc<Shared>,
    join: Option<JoinHandle<()>>,
    frames: VecDeque<FrameData>,
}

impl WsHandle {
    /// Start the worker. The thread connects immediately.
    pub fn start(opts: WsOptions) -> Self {
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (evt_tx, evt_rx) = unbounded_channel();
        let shared = Arc::new(Shared::default());
        let thread_shared = Arc::clone(&shared);
        let join = std::thread::Builder::new()
            .name("rd-client-ws".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = evt_tx.send(WsEvent::Fatal {
                            message: format!("无法启动网络运行时: {e}"),
                        });
                        return;
                    }
                };
                rt.block_on(run_loop(opts, cmd_rx, evt_tx, thread_shared));
            });
        if let Err(e) = join {
            let (tx, mut rx) = unbounded_channel();
            let _ = tx.send(WsEvent::Fatal {
                message: format!("无法启动网络线程: {e}"),
            });
            return WsHandle {
                cmd_tx: None,
                evt_rx: rx,
                shared,
                join: None,
                frames: VecDeque::new(),
            };
        }
        WsHandle {
            cmd_tx: Some(cmd_tx),
            evt_rx,
            shared,
            join: join.ok(),
            frames: VecDeque::new(),
        }
    }

    /// Non-blocking event pump. Frames are queued internally and returned via
    /// [`WsHandle::take_latest_frame`] so a slow UI never decodes a backlog.
    pub fn poll_events(&mut self) -> Vec<WsEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.evt_rx.try_recv() {
            match ev {
                WsEvent::Frame(frame) => {
                    if self.frames.len() >= EVENT_FRAME_CAP {
                        self.frames.pop_front();
                    }
                    self.frames.push_back(frame);
                }
                other => out.push(other),
            }
        }
        out
    }

    /// Most recent undisplayed frame, if any.
    pub fn take_latest_frame(&mut self) -> Option<FrameData> {
        let latest = self.frames.pop_back();
        self.frames.clear();
        latest
    }

    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    fn send_cmd(&self, cmd: Command) -> bool {
        match &self.cmd_tx {
            Some(tx) => tx.send(cmd).is_ok(),
            None => false,
        }
    }

    /// Send `stream.configure`.
    pub fn configure(
        &self,
        preset: &str,
        fps: Option<u32>,
        long_edge: Option<u32>,
        quality: Option<u32>,
        max_bitrate_kbps: Option<u32>,
    ) -> bool {
        self.send_cmd(Command::Configure {
            preset: preset.to_string(),
            fps,
            long_edge,
            quality,
            max_bitrate_kbps,
        })
    }

    /// Validate against the shared protocol whitelist, then queue an input action.
    pub fn send_action(&self, action: Value) -> Result<(), String> {
        validate_action_value(&action).map_err(|e| e.to_string())?;
        if self.send_cmd(Command::Action(action)) {
            Ok(())
        } else {
            Err("会话已断开".to_string())
        }
    }

    /// Queue a `pointer.*` action (client-side whitelist check first).
    pub fn pointer_action(&self, action: Value) -> Result<(), String> {
        // Validate only the `action` field so callers can build pointer
        // actions without thinking about protocol errors.
        self.send_action(action)
    }

    /// Ask the worker to end the session and stop reconnecting.
    pub fn close(&mut self, _reason: &str) {
        let _ = self.send_cmd(Command::Close);
        self.cmd_tx = None;
    }

    /// Close and detach the worker thread without blocking the UI. The thread
    /// observes the dropped command channel and exits on its own.
    pub fn shutdown(&mut self) {
        self.close("shutdown");
        self.join.take();
        self.frames.clear();
    }
}

impl Drop for WsHandle {
    fn drop(&mut self) {
        if self.cmd_tx.is_some() {
            let _ = self.send_cmd(Command::Close);
            self.cmd_tx = None;
        }
    }
}

// ---------------------------------------------------------------------------
// Pure parsing helpers (unit-tested)
// ---------------------------------------------------------------------------

/// Parse a `session.opened` envelope.
pub fn parse_session_opened(envelope: &Value) -> Result<SessionInfo, String> {
    let payload = envelope
        .get("payload")
        .ok_or_else(|| "session.opened missing payload".to_string())?;
    let session_id = envelope
        .get("session_id")
        .and_then(|x| x.as_str())
        .or_else(|| payload.get("session_id").and_then(|x| x.as_str()))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "session.opened missing session_id".to_string())?
        .to_string();
    let host = payload.get("host");
    let host_device_id = host
        .and_then(|h| h.get("device_id"))
        .and_then(|x| x.as_str())
        .or_else(|| payload.get("host_device_id").and_then(|x| x.as_str()))
        .unwrap_or("")
        .to_string();
    let host_name = host
        .and_then(|h| h.get("name"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let host_platform = host
        .and_then(|h| h.get("platform"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let caps_val = payload.get("capabilities");
    let mut capabilities = Capabilities::default();
    if let Some(c) = caps_val {
        // `backend` is an object {requested, active, ...} on current hosts; the
        // legacy shape was a plain string.
        capabilities.backend = match c.get("backend") {
            Some(Value::String(s)) => s.clone(),
            Some(obj) => obj
                .get("active")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            None => String::new(),
        };
        if let Some(capture) = c.get("capture") {
            capabilities.capture_backend = capture
                .get("backend")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            capabilities.max_fps = capture
                .get("max_fps")
                .and_then(|x| x.as_u64())
                .unwrap_or(0) as u32;
        }
        if let Some(input) = c.get("input") {
            capabilities.pointer = str_vec(Some(input), "pointer");
            capabilities.keys = str_vec(Some(input), "keys");
            capabilities.key_injection = input
                .get("key_injection")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            capabilities.text = input.get("text").and_then(|x| x.as_bool()).unwrap_or(false);
        }
    }
    if !capabilities.has_capabilities() {
        capabilities = Capabilities::permissive_default();
    }
    // Missing `stream` must still yield a usable, protocol-default spec
    // (`preset: "balanced"`), not an empty struct with preset "".
    let stream = match payload.get("stream") {
        Some(v) => StreamSpec::from_value(v),
        None => StreamSpec::from_value(&Value::Null),
    };
    let max_frame_bytes = payload
        .get("limits")
        .and_then(|l| l.get("max_frame_bytes"))
        .and_then(|x| x.as_u64())
        .unwrap_or(MAX_FRAME_BYTES as u64);
    let max_stream_fps = payload
        .get("limits")
        .and_then(|l| l.get("max_stream_fps"))
        .and_then(|x| x.as_u64())
        .unwrap_or(0) as u32;
    let proto = payload
        .get("proto")
        .and_then(|x| x.as_u64())
        .unwrap_or(PROTO_VERSION as u64);
    Ok(SessionInfo {
        session_id,
        host_device_id,
        host_name,
        host_platform,
        proto,
        capabilities,
        stream,
        max_frame_bytes,
        max_stream_fps,
    })
}

/// Build the `stream.configure` payload. The controller always sends the
/// complete spec (`preset` + `fps` + `long_edge` + `quality` +
/// `max_bitrate_kbps`): the protocol treats the payload's `preset` as the
/// base and resets every omitted field, so a partial payload would silently
/// discard the user's fps/quality/bitrate choices.
pub fn configure_payload(
    preset: &str,
    fps: Option<u32>,
    long_edge: Option<u32>,
    quality: Option<u32>,
    max_bitrate_kbps: Option<u32>,
) -> Value {
    let mut payload = json!({ "preset": preset });
    if let Some(v) = fps {
        payload["fps"] = json!(v);
    }
    if let Some(v) = long_edge {
        payload["long_edge"] = json!(v);
    }
    if let Some(v) = quality {
        payload["quality"] = json!(v);
    }
    if let Some(v) = max_bitrate_kbps {
        payload["max_bitrate_kbps"] = json!(v);
    }
    payload
}

/// Parse an `error` envelope into `(code, message, retryable)`.
pub fn parse_error_envelope(v: &Value) -> (String, String, bool) {
    let payload = v.get("payload").unwrap_or(v);
    let code = payload
        .get("code")
        .and_then(|x| x.as_str())
        .unwrap_or("UNKNOWN")
        .to_string();
    let message = payload
        .get("message")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let retryable = payload
        .get("retryable")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    (code, message, retryable)
}

/// Parse a `session.closed` envelope into `(reason, detail, closed_by)`.
pub fn parse_session_closed(v: &Value) -> (String, Option<String>, String) {
    let payload = v.get("payload").unwrap_or(v);
    let reason = payload
        .get("reason")
        .and_then(|x| x.as_str())
        .unwrap_or("unknown")
        .to_string();
    let detail = payload
        .get("detail")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    let closed_by = payload
        .get("closed_by")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    (reason, detail, closed_by)
}

/// Backoff delay for reconnect attempt `attempt` (0-based).
pub fn backoff_delay_ms(attempt: u32) -> u64 {
    BACKOFF_MS[(attempt as usize).min(BACKOFF_MS.len() - 1)]
}

/// Parse binary message into a frame, returning `None` when invalid.
pub fn decode_binary_frame(data: &[u8]) -> Result<FrameData, String> {
    if data.len() > MAX_FRAME_BYTES {
        return Err(format!("frame too large: {} bytes", data.len()));
    }
    let header = validate_frame(data).map_err(|e| e.to_string())?;
    Ok(FrameData {
        seq: header.seq,
        keyframe: header.is_keyframe(),
        capture_ts_ms: header.capture_ts_ms,
        width: header.width,
        height: header.height,
        jpeg: data[rd_protocol::FRAME_HEADER_LEN..].to_vec(),
    })
}

// ---------------------------------------------------------------------------
// Worker implementation
// ---------------------------------------------------------------------------

type WsSink = futures_util::stream::SplitSink<WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>, Message>;

enum Outcome {
    /// Local close or relay closed the socket; do not reconnect.
    Closed { reason: String },
    /// Transport failure / retryable server error; reconnect with backoff.
    Retry { reason: String },
    /// Non-retryable (bad token, forbidden); surface and stop.
    Fatal { message: String },
}

async fn run_loop(
    opts: WsOptions,
    mut cmd_rx: UnboundedReceiver<Command>,
    evt_tx: UnboundedSender<WsEvent>,
    shared: Arc<Shared>,
) {
    let mut attempt: u32 = 0;
    loop {
        let _ = evt_tx.send(WsEvent::Connecting { attempt });
        let outcome = connect_once(&opts, &mut cmd_rx, &evt_tx, &shared, &mut attempt).await;
        shared.connected.store(false, Ordering::Relaxed);
        shared.session_open.store(false, Ordering::Relaxed);
        match outcome {
            Outcome::Fatal { message } => {
                let _ = evt_tx.send(WsEvent::Fatal { message });
                break;
            }
            Outcome::Closed { reason } => {
                let _ = evt_tx.send(WsEvent::Closed { reason });
                break;
            }
            Outcome::Retry { reason } => {
                let delay = backoff_delay_ms(attempt);
                attempt = attempt.saturating_add(1);
                let _ = evt_tx.send(WsEvent::Reconnecting {
                    attempt,
                    delay_ms: delay,
                    reason,
                });
                let sleep = tokio::time::sleep(Duration::from_millis(delay));
                tokio::pin!(sleep);
                let mut stop = false;
                loop {
                    tokio::select! {
                        _ = &mut sleep => break,
                        cmd = cmd_rx.recv() => match cmd {
                            Some(Command::Close) | None => { stop = true; break; }
                            _ => {}
                        }
                    }
                }
                if stop {
                    let _ = evt_tx.send(WsEvent::Closed { reason: "已断开".to_string() });
                    break;
                }
            }
        }
    }
}

async fn connect_once(
    opts: &WsOptions,
    cmd_rx: &mut UnboundedReceiver<Command>,
    evt_tx: &UnboundedSender<WsEvent>,
    shared: &Arc<Shared>,
    attempt: &mut u32,
) -> Outcome {
    let mut request = match opts.ws_url.as_str().into_client_request() {
        Ok(r) => r,
        Err(e) => return Outcome::Fatal { message: format!("中继地址无效: {e}") },
    };
    match HeaderValue::from_str(&format!("Bearer {}", opts.token)) {
        Ok(v) => {
            request.headers_mut().insert("Authorization", v);
        }
        Err(e) => return Outcome::Fatal { message: format!("令牌格式无效: {e}") },
    }
    if let Ok(v) = HeaderValue::from_str(&format!("rd-pc-client/{}", env!("CARGO_PKG_VERSION"))) {
        request.headers_mut().insert("User-Agent", v);
    }

    let connect = tokio::time::timeout(Duration::from_secs(10), connect_async(request)).await;
    let (ws, _resp) = match connect {
        Err(_) => return Outcome::Retry { reason: "连接中继超时".to_string() },
        Ok(Err(e)) => return Outcome::Retry { reason: format!("连接中继失败: {e}") },
        Ok(Ok(pair)) => pair,
    };
    if evt_tx.send(WsEvent::Connected).is_err() {
        return Outcome::Closed { reason: "窗口已关闭".to_string() };
    }
    let (mut sink, mut source) = ws.split();

    // hello — always the first message (§4.6).
    let hello = json!({
        "type": "hello",
        "id": "h-1",
        "payload": {
            "proto": PROTO_VERSION,
            "role": "controller",
            "controller_id": opts.controller_id,
            "token": opts.token,
            "client": {
                "name": opts.client_name,
                "platform": "windows",
                "version": env!("CARGO_PKG_VERSION"),
            },
        },
    });
    if let Err(e) = send_json(&mut sink, &hello).await {
        return Outcome::Retry { reason: format!("发送 hello 失败: {e}") };
    }

    let mut session_id: Option<String> = None;
    let mut session_open = false;
    let mut hello_ok = false;
    let mut last_inbound = Instant::now();
    let mut ping_seq: u64 = 0;
    let mut ticker = tokio::time::interval(PING_PERIOD);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await; // consume immediate first tick

    loop {
        tokio::select! {
            inbound = source.next() => {
                let msg = match inbound {
                    Some(Ok(m)) => m,
                    Some(Err(e)) => return Outcome::Retry { reason: format!("连接中断: {e}") },
                    None => return Outcome::Retry { reason: "中继关闭了连接".to_string() },
                };
                last_inbound = Instant::now();
                match msg {
                    Message::Text(text) => {
                        let v: Value = match serde_json::from_str(text.as_str()) {
                            Ok(v) => v,
                            Err(_) => {
                                let _ = evt_tx.send(WsEvent::Warning("收到无法解析的控制消息".to_string()));
                                continue;
                            }
                        };
                        let mtype = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
                        match mtype {
                            "hello.ok" => {
                                hello_ok = true;
                                let cid = v.pointer("/payload/controller_id").and_then(|x| x.as_str()).unwrap_or(&opts.controller_id).to_string();
                                let _ = evt_tx.send(WsEvent::HelloOk { controller_id: cid });
                                if let Err(e) = send_session_request(&mut sink, &opts.host_device_id, &opts.preset).await {
                                    return Outcome::Retry { reason: format!("发送 session.request 失败: {e}") };
                                }
                                // Reset backoff once the handshake has succeeded.
                                *attempt = 0;
                            }
                            "session.opened" => {
                                match parse_session_opened(&v) {
                                    Ok(info) => {
                                        session_id = Some(info.session_id.clone());
                                        session_open = true;
                                        shared.session_open.store(true, Ordering::Relaxed);
                                        *attempt = 0;
                                        let _ = evt_tx.send(WsEvent::SessionOpened(info));
                                    }
                                    Err(e) => {
                                        let _ = evt_tx.send(WsEvent::Warning(format!("session.opened 解析失败: {e}")));
                                    }
                                }
                            }
                            "session.closed" => {
                                let (reason, detail, closed_by) = parse_session_closed(&v);
                                session_open = false;
                                shared.session_open.store(false, Ordering::Relaxed);
                                let remote = closed_by != "controller";
                                let _ = evt_tx.send(WsEvent::SessionClosed { reason: reason.clone(), detail, remote });
                                let _ = sink.send(Message::Close(None)).await;
                                return Outcome::Closed { reason: format!("会话已结束: {reason}") };
                            }
                            "stream.state" => {
                                if let Some(payload) = v.get("payload") {
                                    // stream.state payload may wrap the spec under `stream`.
                                    let spec_v = payload.get("stream").unwrap_or(payload);
                                    let spec = StreamSpec::from_value(spec_v);
                                    let _ = evt_tx.send(WsEvent::StreamState(spec));
                                }
                            }
                            "pong" => {
                                let echo = v.pointer("/payload/echo").and_then(|x| x.as_u64());
                                if let Some(echo) = echo {
                                    let rtt = crate::timeutil::now_ms().saturating_sub(echo);
                                    shared.last_rtt_ms.store(rtt, Ordering::Relaxed);
                                    let _ = evt_tx.send(WsEvent::Pong { rtt_ms: rtt });
                                }
                            }
                            "error" => {
                                let (code, message, retryable) = parse_error_envelope(&v);
                                let _ = evt_tx.send(WsEvent::SessionError { code: code.clone(), message: message.clone(), retryable });
                                if !hello_ok {
                                    // hello rejected: token revoked / controller forbidden → stop.
                                    return Outcome::Fatal { message: format!("{code}: {message}") };
                                }
                                if session_open {
                                    session_open = false;
                                    shared.session_open.store(false, Ordering::Relaxed);
                                }
                                if retryable {
                                    return Outcome::Retry { reason: format!("{code}: {message}") };
                                }
                                return Outcome::Fatal { message: format!("{code}: {message}") };
                            }
                            _ => {}
                        }
                    }
                    Message::Binary(data) => {
                        shared.bytes_rx.fetch_add(data.len() as u64, Ordering::Relaxed);
                        match decode_binary_frame(&data) {
                            Ok(frame) => {
                                // The UI only keeps the latest frame, but the
                                // worker must not queue frames ahead of control
                                // events; forwarding each frame lets the UI
                                // coalesce by replacing its texture.
                                shared.frames_rx.fetch_add(1, Ordering::Relaxed);
                                let _ = evt_tx.send(WsEvent::Frame(frame));
                            }
                            Err(e) => {
                                shared.frames_invalid.fetch_add(1, Ordering::Relaxed);
                                let _ = evt_tx.send(WsEvent::Warning(format!("丢弃无效画面帧: {e}")));
                            }
                        }
                    }
                    Message::Ping(payload) => {
                        if let Err(e) = sink.send(Message::Pong(payload)).await {
                            return Outcome::Retry { reason: format!("发送 pong 失败: {e}") };
                        }
                    }
                    Message::Pong(_) | Message::Frame(_) => {}
                    Message::Close(_) => {
                        return Outcome::Retry { reason: "中继关闭了连接".to_string() };
                    }
                }
            }
            cmd = cmd_rx.recv() => match cmd {
                None => {
                    // UI dropped the handle.
                    if session_open {
                        let _ = send_session_close(&mut sink, session_id.as_deref()).await;
                    }
                    let _ = sink.send(Message::Close(None)).await;
                    let _ = sink.flush().await;
                    return Outcome::Closed { reason: "已断开".to_string() };
                }
                Some(Command::Close) => {
                    if session_open {
                        let _ = send_session_close(&mut sink, session_id.as_deref()).await;
                            session_open = false;
                        shared.session_open.store(false, Ordering::Relaxed);
                    }
                    let _ = sink.send(Message::Close(None)).await;
                    let _ = sink.flush().await;
                    return Outcome::Closed { reason: "已断开".to_string() };
                }
                Some(Command::Configure { preset, fps, long_edge, quality, max_bitrate_kbps }) => {
                    if !session_open {
                        continue;
                    }
                    let payload = configure_payload(
                        &preset,
                        fps,
                        long_edge,
                        quality,
                        max_bitrate_kbps,
                    );
                    let mut env = json!({
                        "type": "stream.configure",
                        "id": format!("cfg-{}", next_id()),
                        "payload": payload,
                    });
                    if let Some(sid) = &session_id { env["session_id"] = json!(sid); }
                    if let Err(e) = send_json(&mut sink, &env).await {
                        return Outcome::Retry { reason: format!("发送 stream.configure 失败: {e}") };
                    }
                }
                Some(Command::Action(action)) => {
                    if !session_open {
                        continue;
                    }
                    let mut env = json!({
                        "type": "input",
                        "id": format!("in-{}", next_id()),
                        "payload": { "action": action },
                    });
                    if let Some(sid) = &session_id { env["session_id"] = json!(sid); }
                    if let Err(e) = send_json(&mut sink, &env).await {
                        return Outcome::Retry { reason: format!("发送输入失败: {e}") };
                    }
                }
            },
            _ = ticker.tick() => {
                if session_open && last_inbound.elapsed() > Duration::from_millis(HEARTBEAT_TIMEOUT_MS) {
                    return Outcome::Retry { reason: "心跳超时".to_string() };
                }
                if hello_ok {
                    ping_seq += 1;
                    let ping = json!({
                        "type": "ping",
                        "id": format!("p-{ping_seq}"),
                        "payload": { "echo": crate::timeutil::now_ms() },
                    });
                    if let Err(e) = send_json(&mut sink, &ping).await {
                        return Outcome::Retry { reason: format!("发送心跳失败: {e}") };
                    }
                }
            }
        }
    }
}

async fn send_session_request(sink: &mut WsSink, host_device_id: &str, preset: &str) -> Result<(), String> {
    let req = json!({
        "type": "session.request",
        "id": "c-1",
        "payload": {
            "host_device_id": host_device_id,
            "stream": { "preset": preset },
        },
    });
    send_json(sink, &req).await
}

async fn send_session_close(sink: &mut WsSink, session_id: Option<&str>) -> Result<(), String> {
    let mut env = json!({
        "type": "session.close",
        "id": format!("close-{}", next_id()),
        "payload": { "reason": "controller_closed" },
    });
    if let Some(sid) = session_id {
        env["session_id"] = json!(sid);
    }
    send_json(sink, &env).await
}

async fn send_json(sink: &mut WsSink, v: &Value) -> Result<(), String> {
    let text = serde_json::to_string(v).map_err(|e| e.to_string())?;
    sink.send(Message::Text(text.into()))
        .await
        .map_err(|e| e.to_string())
}

fn next_id() -> u64 {
    use std::sync::atomic::AtomicU64;
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_session_opened_with_capabilities_and_limits() {
        let env: Value = serde_json::from_str(r#"{
            "type":"session.opened","id":"req-1","session_id":"ses_abc",
            "payload":{
                "proto":1,
                "host":{"device_id":"dev_1","name":"客厅电视","platform":"android_tv"},
                "capabilities":{"backend":{"requested":"auto","active":"win"},
                    "capture":{"backend":"dxgi","max_fps":60},
                    "input":{"pointer":["move","click","scroll"],"keys":["Enter","Escape"],"key_injection":true,"text":true}},
                "stream":{"preset":"balanced","fps":60,"long_edge":960,"quality":60,"max_bitrate_kbps":12000,"actual_fps":58,"actual_kbps":9000,"frame_seq":3,"dropped":0,"adaptive":false},
                "limits":{"max_frame_bytes":524288,"max_stream_fps":240,"max_input_msg_per_sec":60}
            }
        }"#).unwrap();
        let info = parse_session_opened(&env).unwrap();
        assert_eq!(info.session_id, "ses_abc");
        assert_eq!(info.host_device_id, "dev_1");
        assert_eq!(info.host_name, "客厅电视");
        assert_eq!(info.host_platform, "android_tv");
        assert_eq!(info.stream.preset, "balanced");
        assert_eq!(info.stream.fps, 60);
        assert_eq!(info.stream.long_edge, 960);
        assert_eq!(info.stream.actual_fps, 58);
        assert_eq!(info.stream.max_bitrate_kbps, 12000);
        assert_eq!(info.stream.actual_kbps, 9000);
        assert_eq!(info.max_frame_bytes, 524288);
        assert_eq!(info.max_stream_fps, 240);
        assert_eq!(info.capabilities.backend, "win");
        assert_eq!(info.capabilities.capture_backend, "dxgi");
        assert_eq!(info.capabilities.max_fps, 60);
        assert!(info.capabilities.pointer.contains(&"scroll".to_string()));
        assert!(info.capabilities.supports_pointer("click"));
        assert!(!info.capabilities.supports_pointer("drag"));
        assert!(info.capabilities.supports_key("Enter"));
        assert!(!info.capabilities.supports_key("KeyA"));
        assert!(info.capabilities.key_injection);
        assert!(info.capabilities.text);
    }

    #[test]
    fn session_opened_defaults_are_permissive_when_caps_missing() {
        let env = json!({"type":"session.opened","session_id":"ses_1","payload":{}});
        let info = parse_session_opened(&env).unwrap();
        assert!(info.capabilities.supports_pointer("drag"));
        assert_eq!(info.capabilities.keys.len(), rd_protocol::KEY_CODES.len());
        assert_eq!(info.max_frame_bytes, MAX_FRAME_BYTES as u64);
        assert_eq!(info.stream.preset, "balanced");
        assert_eq!(info.stream.max_bitrate_kbps, 0);
        assert_eq!(info.stream.actual_kbps, 0);
        assert_eq!(info.max_stream_fps, 0);
        assert_eq!(info.capabilities.max_fps, 0);
        // session_id may also live in the payload
        let env = json!({"type":"session.opened","payload":{"session_id":"ses_2"}});
        assert_eq!(parse_session_opened(&env).unwrap().session_id, "ses_2");
        // missing both is an error
        assert!(parse_session_opened(&json!({"type":"session.opened","payload":{}})).is_err());
    }

    #[test]
    fn legacy_string_backend_and_capture_shape_still_parse() {
        let env = json!({"type":"session.opened","session_id":"ses_1","payload":{
            "capabilities":{"capture":"gdi","backend":"win",
                "input":{"pointer":["move"],"keys":["Enter"],"key_injection":true,"text":true}},
            "stream":{"preset":"low","fps":30,"long_edge":640,"quality":50}
        }});
        let info = parse_session_opened(&env).unwrap();
        assert_eq!(info.capabilities.backend, "win");
        assert_eq!(info.capabilities.capture_backend, "");
        assert_eq!(info.capabilities.max_fps, 0);
        assert_eq!(info.stream.max_bitrate_kbps, 0);
    }

    #[test]
    fn stream_state_parses_bitrate_fields() {
        let spec = StreamSpec::from_value(&json!({
            "preset":"custom","fps":144,"long_edge":1280,"quality":75,
            "max_bitrate_kbps":20000,"actual_fps":120,"actual_kbps":15000
        }));
        assert_eq!(spec.preset, "custom");
        assert_eq!(spec.fps, 144);
        assert_eq!(spec.long_edge, 1280);
        assert_eq!(spec.quality, 75);
        assert_eq!(spec.max_bitrate_kbps, 20000);
        assert_eq!(spec.actual_fps, 120);
        assert_eq!(spec.actual_kbps, 15000);
        // Hosts that do not send the field are assumed to be capturing.
        assert!(spec.screen_available);
        let offline = StreamSpec::from_value(&json!({"fps":60,"screen_available":false}));
        assert!(!offline.screen_available);
    }

    #[test]
    fn configure_payload_carries_full_spec_and_omits_unset_fields() {
        let full = configure_payload("high", Some(144), Some(1280), Some(75), Some(20000));
        assert_eq!(full["preset"], "high");
        assert_eq!(full["fps"], 144);
        assert_eq!(full["long_edge"], 1280);
        assert_eq!(full["quality"], 75);
        assert_eq!(full["max_bitrate_kbps"], 20000);

        // 0 kbps = "follow preset" is sent explicitly, not omitted.
        let zero = configure_payload("low", Some(30), Some(640), Some(50), Some(0));
        assert_eq!(zero["max_bitrate_kbps"], 0);

        let bare = configure_payload("balanced", None, None, None, None);
        assert_eq!(bare, json!({"preset":"balanced"}));
    }

    #[test]
    fn parses_error_and_closed_envelopes() {
        let (code, msg, retry) = parse_error_envelope(&json!({
            "type":"error","payload":{"code":"HOST_OFFLINE","message":"host is offline","retryable":true}
        }));
        assert_eq!((code.as_str(), msg.as_str(), retry), ("HOST_OFFLINE", "host is offline", true));
        let (code, _, retry) = parse_error_envelope(&json!({"type":"error","payload":{"code":"FORBIDDEN"}}));
        assert_eq!((code.as_str(), retry), ("FORBIDDEN", false));

        let (reason, detail, by) = parse_session_closed(&json!({
            "type":"session.closed","session_id":"ses_1",
            "payload":{"reason":"host_offline","detail":"host disconnected","closed_by":"relay"}
        }));
        assert_eq!(reason, "host_offline");
        assert_eq!(detail.as_deref(), Some("host disconnected"));
        assert_eq!(by, "relay");
    }

    #[test]
    fn backoff_schedule_is_monotonic_and_capped() {
        let d: Vec<u64> = (0..9).map(backoff_delay_ms).collect();
        assert_eq!(d, vec![500, 1000, 2000, 4000, 8000, 10000, 10000, 10000, 10000]);
    }

    #[test]
    fn binary_frame_decode_matches_protocol_header() {
        let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9];
        let header = rd_protocol::FrameHeader {
            version: rd_protocol::FRAME_VERSION,
            flags: rd_protocol::FRAME_FLAG_KEYFRAME,
            seq: 42,
            capture_ts_ms: 1_700_000_000_123,
            width: 1280,
            height: 720,
            jpeg_bytes: jpeg.len() as u32,
        };
        let mut bytes = header.encode().to_vec();
        bytes.extend_from_slice(&jpeg);
        let frame = decode_binary_frame(&bytes).unwrap();
        assert_eq!(frame.seq, 42);
        assert!(frame.keyframe);
        assert_eq!(frame.capture_ts_ms, 1_700_000_000_123);
        assert_eq!((frame.width, frame.height), (1280, 720));
        assert_eq!(frame.jpeg, jpeg);
        // Bad magic is rejected.
        let mut bad = bytes.clone();
        bad[0] = 0x00;
        assert!(decode_binary_frame(&bad).is_err());
        // Truncated is rejected.
        assert!(decode_binary_frame(&bytes[..20]).is_err());
    }
}
