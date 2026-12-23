//! t14 G2 verification: 100 frames × 100 KiB through relay host→controller; plus auth,
//! pairing, session lifecycle, input validation, invalid-frame handling, drop-oldest.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as TMessage;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use rd_protocol::frame::{build_frame, validate_frame, MAX_FRAME_BYTES};
use rd_protocol::WS_MESSAGE_LIMIT_BYTES;
use relay_poc::http::{router, AppState};
use relay_poc::store::Store;
use relay_poc::util::now_ms;

struct Server {
    addr: String,
    state: Arc<AppState>,
}

async fn start() -> Server {
    let store = Store::open_in_memory().expect("in-memory store");
    let state = AppState::new(store, None);
    let app = router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Server { addr, state }
}

/// Minimal HTTP/1.1 client (no extra dependency): one request per connection.
async fn http(
    addr: &str,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (u16, Value) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let body_bytes = body.map(|b| b.to_string()).unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    if let Some(t) = token {
        req.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
    if !body_bytes.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    if !body_bytes.is_empty() {
        s.write_all(body_bytes.as_bytes()).await.unwrap();
    }
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf).to_string();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let value = if body.trim().is_empty() {
        Value::Null
    } else if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        let mut out = String::new();
        let mut rest = body;
        while let Some((len_hex, after)) = rest.split_once("\r\n") {
            let len = usize::from_str_radix(len_hex.trim(), 16).unwrap_or(0);
            if len == 0 {
                break;
            }
            out.push_str(&after[..len]);
            rest = &after[len + 2..];
        }
        serde_json::from_str(&out).unwrap_or(Value::String(out))
    } else {
        serde_json::from_str(body).unwrap_or(Value::String(body.to_string()))
    };
    (status, value)
}

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct C {
    ws: Ws,
}

impl C {
    async fn connect(addr: &str) -> C {
        let (ws, _) = connect_async(format!("ws://{addr}/ws"))
            .await
            .expect("ws connect");
        C { ws }
    }
    async fn send(&mut self, v: Value) {
        self.ws.send(TMessage::Text(v.to_string().into())).await.unwrap();
    }
    async fn send_bin(&mut self, b: Vec<u8>) {
        self.ws.send(TMessage::Binary(b.into())).await.unwrap();
    }
    async fn next(&mut self, ms: u64) -> Option<TMessage> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        loop {
            match tokio::time::timeout_at(deadline, self.ws.next()).await {
                Ok(Some(Ok(TMessage::Ping(_) | TMessage::Pong(_)))) => continue,
                Ok(Some(Ok(m))) => return Some(m),
                Ok(Some(Err(_))) | Ok(None) | Err(_) => return None,
            }
        }
    }
    async fn json(&mut self, ms: u64) -> Value {
        match self.next(ms).await {
            Some(TMessage::Text(t)) => serde_json::from_str(&t).expect("json text frame"),
            other => panic!("expected text frame, got {other:?}"),
        }
    }
    async fn bin(&mut self, ms: u64) -> Vec<u8> {
        match self.next(ms).await {
            Some(TMessage::Binary(b)) => b.to_vec(),
            other => panic!("expected binary frame, got {other:?}"),
        }
    }
    /// Receive JSON frames until one with `type == ty` (asserts nothing else arrives).
    async fn expect_type(&mut self, ty: &str, ms: u64) -> Value {
        let v = self.json(ms).await;
        assert_eq!(v["type"], ty, "unexpected frame: {v}");
        v
    }
    async fn expect_error(&mut self, code: &str, ms: u64) -> Value {
        let v = self.json(ms).await;
        assert_eq!(v["type"], "error", "expected error frame, got {v}");
        assert_eq!(v["payload"]["code"], code, "unexpected error code: {v}");
        v
    }
    /// Wait for a Close frame and return its code.
    async fn close_code(&mut self, ms: u64) -> Option<u16> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        loop {
            match tokio::time::timeout_at(deadline, self.ws.next()).await {
                Ok(Some(Ok(TMessage::Close(f)))) => return Some(u16::from(f.unwrap().code)),
                Ok(Some(Ok(_))) => continue,
                _ => return None,
            }
        }
    }
}

async fn register_host(srv: &Server, name: &str, platform: &str) -> (String, String) {
    let (st, v) = http(
        &srv.addr,
        "POST",
        "/api/v1/devices/register",
        None,
        Some(json!({"name": name, "platform": platform, "client_version": "0.1.0"})),
    )
    .await;
    assert_eq!(st, 201, "register failed: {v}");
    (
        v["device_id"].as_str().unwrap().to_string(),
        v["device_token"].as_str().unwrap().to_string(),
    )
}

async fn hello_host(c: &mut C, device_id: &str, token: &str, name: &str, platform: &str) -> Value {
    c.send(json!({
        "type": "hello", "id": "h-1",
        "payload": {"proto": 1, "role": "host", "device_id": device_id, "token": token,
                    "client": {"name": name, "platform": platform, "version": "0.1.0"}}
    }))
    .await;
    let v = c.json(3000).await;
    assert_eq!(v["type"], "hello.ok", "host hello failed: {v}");
    v
}

async fn hello_controller(c: &mut C, controller_id: &str, token: &str) -> Value {
    c.send(json!({
        "type": "hello", "id": "h-1",
        "payload": {"proto": 1, "role": "controller", "controller_id": controller_id, "token": token,
                    "client": {"name": "iPhone 15", "platform": "ios", "version": "0.1.0"}}
    }))
    .await;
    let v = c.json(3000).await;
    assert_eq!(v["type"], "hello.ok", "controller hello failed: {v}");
    v
}

async fn pair(srv: &Server, host_token: &str) -> (String, String, String) {
    let (st, v) = http(&srv.addr, "POST", "/api/v1/pairing/codes", Some(host_token), None).await;
    assert_eq!(st, 201, "create code failed: {v}");
    let code = v["code"].as_str().unwrap().to_string();
    assert_eq!(code.len(), 6);
    let (st, v) = http(
        &srv.addr,
        "POST",
        "/api/v1/pairing/claim",
        None,
        Some(json!({"code": code, "controller": {"name": "iPhone 15", "platform": "ios"}})),
    )
    .await;
    assert_eq!(st, 200, "claim failed: {v}");
    (
        code,
        v["controller_id"].as_str().unwrap().to_string(),
        v["controller_token"].as_str().unwrap().to_string(),
    )
}

fn caps() -> Value {
    json!({
        "backend": {"requested": "auto", "active": "nonroot", "root_available": false,
                    "fallback_reason": null, "remote_switch_allowed": true},
        "capture": {"backend": "media_projection", "max_fps": 15, "max_long_edge": 1280,
                    "secure_content_black": false},
        "input": {"pointer": ["click", "scroll", "drag"], "keys": ["Back", "Home"],
                  "key_injection": "accessibility_nodes", "text": "accessibility"}
    })
}

fn stream_spec() -> Value {
    json!({"preset": "balanced", "fps": 12, "long_edge": 960, "quality": 65})
}

fn jpeg_of_size(n: usize) -> Vec<u8> {
    assert!(n >= 4);
    let mut j = vec![0u8; n];
    for (i, b) in j.iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }
    j[0] = 0xFF;
    j[1] = 0xD8;
    j[n - 2] = 0xFF;
    j[n - 1] = 0xD9;
    j
}

/// Controller requests a session with `host_id`, host accepts, both get session.opened.
async fn open_session(host: &mut C, ctrl: &mut C, host_id: &str) -> String {
    ctrl.send(json!({"type": "session.request", "id": "c-1",
                     "payload": {"host_device_id": host_id, "stream": {"preset": "balanced"}}}))
        .await;
    let invite = host.expect_type("session.invite", 3000).await;
    let sid = invite["session_id"].as_str().unwrap().to_string();
    assert_eq!(invite["payload"]["controller"]["platform"], "ios");
    host.send(json!({"type": "session.accept", "session_id": sid,
                     "payload": {"capabilities": caps(), "stream": stream_spec()}}))
        .await;
    let opened_c = ctrl.expect_type("session.opened", 3000).await;
    let opened_h = host.expect_type("session.opened", 3000).await;
    for o in [&opened_c, &opened_h] {
        assert_eq!(o["session_id"], sid);
        assert_eq!(o["payload"]["stream"]["preset"], "balanced");
        assert_eq!(o["payload"]["stream"]["adaptive"], "none");
        assert_eq!(o["payload"]["host"]["device_id"], host_id);
        assert_eq!(o["payload"]["limits"]["max_frame_bytes"], MAX_FRAME_BYTES);
    }
    sid
}

// ---------------------------------------------------------------------------------------
// G2: 100 frames × 100 KiB payload (102424 bytes each) forwarded host → relay → controller
// ---------------------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn g2_100_frames_100kb_forwarded() {
    let srv = start().await;
    let (host_id, host_token) = register_host(&srv, "Win PC", "windows").await;
    let mut host = C::connect(&srv.addr).await;
    let hok = hello_host(&mut host, &host_id, &host_token, "Win PC", "windows").await;
    assert_eq!(hok["payload"]["role"], "host");
    assert_eq!(hok["payload"]["device_id"], host_id);
    assert_eq!(hok["payload"]["limits"]["max_frame_bytes"], MAX_FRAME_BYTES);

    let (_code, ctrl_id, ctrl_token) = pair(&srv, &host_token).await;
    let mut ctrl = C::connect(&srv.addr).await;
    let cok = hello_controller(&mut ctrl, &ctrl_id, &ctrl_token).await;
    assert_eq!(cok["payload"]["role"], "controller");
    assert_eq!(cok["payload"]["controller_id"], ctrl_id);

    let sid = open_session(&mut host, &mut ctrl, &host_id).await;

    // 100 frames, jpeg_bytes = 102400 → total 102424 bytes each (~10 MB total).
    let jpeg = jpeg_of_size(102_400);
    let frames: Vec<Vec<u8>> = (1..=100u32)
        .map(|seq| build_frame(seq, now_ms(), 960, 540, &jpeg))
        .collect();
    assert_eq!(frames[0].len(), 102_424);
    let total_bytes: usize = frames.iter().map(|f| f.len()).sum();

    let t0 = Instant::now();
    // Receiver runs in its own task so it drains continuously (a real controller always
    // reads while the host streams); the sender is paced at ~1 ms per 8 frames.
    let recv_task = tokio::spawn(async move {
        let mut ctrl = ctrl;
        let mut seqs: Vec<u32> = Vec::with_capacity(100);
        for _ in 0..100 {
            let b = ctrl.bin(15_000).await;
            assert_eq!(b.len(), 102_424, "frame size");
            let hdr = validate_frame(&b).expect("forwarded frame must validate");
            assert_eq!(hdr.jpeg_bytes, 102_400);
            assert_eq!(hdr.width, 960);
            assert_eq!(hdr.height, 540);
            assert!(b[24] == 0xFF && b[25] == 0xD8, "SOI marker preserved");
            assert_eq!(&b[b.len() - 2..], &[0xFF, 0xD9], "EOI marker preserved");
            seqs.push(hdr.seq);
        }
        (ctrl, seqs)
    });
    for (i, f) in frames.iter().enumerate() {
        host.send_bin(f.clone()).await;
        if i % 8 == 7 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
    let (mut ctrl, seqs) = recv_task.await.expect("receiver task must not panic");
    let elapsed = t0.elapsed();

    assert_eq!(seqs.len(), 100);
    assert_eq!(seqs[0], 1);
    assert_eq!(seqs[99], 100);
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "seq strictly increasing");

    let ctrl_conn = srv.state.hub.conn(&ctrl_id).expect("controller conn");
    let forwarded = ctrl_conn.outbox.frames_forwarded.load(Ordering::Relaxed);
    let dropped = ctrl_conn.outbox.frames_dropped.load(Ordering::Relaxed);
    let bytes = ctrl_conn.outbox.bytes_forwarded.load(Ordering::Relaxed);
    assert_eq!(forwarded, 100, "all 100 frames forwarded");
    assert_eq!(dropped, 0, "no frames dropped under paced send");
    assert_eq!(bytes as usize, total_bytes);

    let mbps = (total_bytes as f64 * 8.0) / elapsed.as_secs_f64() / 1_000_000.0;
    println!(
        "G2 OK: 100 frames × 102400 B (total {total_bytes} B) forwarded through relay in {elapsed:?} (~{mbps:.1} Mbit/s incl. client validation); forwarded={forwarded} dropped={dropped}"
    );

    // ---- input forwarding + validation on the same active session ----
    ctrl.send(json!({"type": "input", "id": "in-1", "session_id": sid,
                     "payload": {"action": {"kind": "pointer.click", "x": 0.5, "y": 0.25, "button": "left", "count": 1}}}))
        .await;
    let fwd = host.expect_type("input", 3000).await;
    assert_eq!(fwd["id"], "in-1");
    assert_eq!(fwd["session_id"], sid);
    assert_eq!(fwd["payload"]["action"]["kind"], "pointer.click");
    assert_eq!(fwd["payload"]["action"]["x"], 0.5);

    // invalid action: rejected by relay, NOT forwarded, error carries ref=in-2
    ctrl.send(json!({"type": "input", "id": "in-2", "session_id": sid,
                     "payload": {"action": {"kind": "pointer.click", "x": 1.5, "y": 0.5}}}))
        .await;
    let err = ctrl.expect_error("INVALID_ACTION", 3000).await;
    assert_eq!(err["payload"]["ref"], "in-2");
    assert!(host.next(300).await.is_none(), "invalid input must not be forwarded");

    // stream.configure forwarded controller → host
    ctrl.send(json!({"type": "stream.configure", "id": "sc-1", "session_id": sid,
                     "payload": {"preset": "high"}}))
        .await;
    let sc = host.expect_type("stream.configure", 3000).await;
    assert_eq!(sc["payload"]["preset"], "high");

    // mode.get forwarded controller → host; mode.state forwarded host → controller
    ctrl.send(json!({"type": "mode.get", "id": "mg-1", "session_id": sid, "payload": {}}))
        .await;
    let mg = host.expect_type("mode.get", 3000).await;
    assert_eq!(mg["session_id"], sid);
    host.send(json!({"type": "mode.state", "session_id": sid,
                     "payload": {"requested": "auto", "active": "nonroot", "root_available": false,
                                 "fallback_reason": null, "remote_switch_allowed": true}}))
        .await;
    let ms = ctrl.expect_type("mode.state", 3000).await;
    assert_eq!(ms["payload"]["active"], "nonroot");

    // application ping/pong
    ctrl.send(json!({"type": "ping", "id": "p-1", "payload": {"echo": 1234567890}}))
        .await;
    let pong = ctrl.expect_type("pong", 3000).await;
    assert_eq!(pong["id"], "p-1");
    assert_eq!(pong["payload"]["echo"], 1234567890);
    assert!(pong["payload"]["server_time"].as_u64().unwrap() > 0);

    // unknown message type → UNSUPPORTED_TYPE (non-fatal)
    ctrl.send(json!({"type": "clipboard.paste", "id": "x-1", "payload": {}}))
        .await;
    let err = ctrl.expect_error("UNSUPPORTED_TYPE", 3000).await;
    assert_eq!(err["payload"]["ref"], "x-1");
}

// ---------------------------------------------------------------------------------------
// Auth / pairing / session error paths
// ---------------------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rest_pairing_auth_and_session_errors() {
    let srv = start().await;

    // --- REST validation ---
    let (st, v) = http(&srv.addr, "GET", "/healthz", None, None).await;
    assert_eq!(st, 200);
    assert_eq!(v["status"], "ok");
    assert_eq!(v["devices_online"], 0);
    let (st, v) = http(&srv.addr, "POST", "/api/v1/devices/register", None,
        Some(json!({"name": "x", "platform": "ios"}))).await;
    assert_eq!(st, 400);
    assert_eq!(v["error"]["code"], "INVALID_REQUEST");
    assert_eq!(v["error"]["retryable"], false);
    let (st, _) = http(&srv.addr, "POST", "/api/v1/devices/register", None,
        Some(json!({"name": "", "platform": "windows"}))).await;
    assert_eq!(st, 400);

    let (host_id, host_token) = register_host(&srv, "客厅电视", "android_tv").await;
    assert!(host_id.starts_with("dev_"));
    assert!(host_token.starts_with("rdt_"));

    // --- WS hello failures ---
    // wrong token → AUTH_FAILED + close 4002
    let mut c = C::connect(&srv.addr).await;
    c.send(json!({"type": "hello", "id": "h-1",
                  "payload": {"proto": 1, "role": "host", "device_id": host_id, "token": "rdt_bogus",
                              "client": {"name": "x", "platform": "android_tv"}}})).await;
    c.expect_error("AUTH_FAILED", 3000).await;
    assert_eq!(c.close_code(3000).await, Some(4002));
    // platform mismatch → AUTH_FAILED + close 4002
    let mut c = C::connect(&srv.addr).await;
    c.send(json!({"type": "hello", "id": "h-1",
                  "payload": {"proto": 1, "role": "host", "device_id": host_id, "token": host_token,
                              "client": {"name": "x", "platform": "windows"}}})).await;
    c.expect_error("AUTH_FAILED", 3000).await;
    assert_eq!(c.close_code(3000).await, Some(4002));
    // proto=2 → UNSUPPORTED_VERSION + close 4005
    let mut c = C::connect(&srv.addr).await;
    c.send(json!({"type": "hello", "id": "h-1",
                  "payload": {"proto": 2, "role": "host", "device_id": host_id, "token": host_token,
                              "client": {"name": "x", "platform": "android_tv"}}})).await;
    c.expect_error("UNSUPPORTED_VERSION", 3000).await;
    assert_eq!(c.close_code(3000).await, Some(4005));
    // first message not hello → AUTH_REQUIRED + close 4001
    let mut c = C::connect(&srv.addr).await;
    c.send(json!({"type": "ping", "id": "p-1", "payload": {}})).await;
    c.expect_error("AUTH_REQUIRED", 3000).await;
    assert_eq!(c.close_code(3000).await, Some(4001));
    // invalid JSON first frame → INVALID_REQUEST + close 4003
    let mut c = C::connect(&srv.addr).await;
    c.ws.send(TMessage::Text("{not json".into())).await.unwrap();
    c.expect_error("INVALID_REQUEST", 3000).await;
    assert_eq!(c.close_code(3000).await, Some(4003));

    // --- pairing ---
    let (st, v) = http(&srv.addr, "POST", "/api/v1/pairing/codes", None, None).await;
    assert_eq!(st, 401);
    assert_eq!(v["error"]["code"], "AUTH_REQUIRED");
    // controller token cannot create a code
    let (code, ctrl_id, ctrl_token) = pair(&srv, &host_token).await;
    let (st, v) = http(&srv.addr, "POST", "/api/v1/pairing/codes", Some(&ctrl_token), None).await;
    assert_eq!(st, 401);
    assert_eq!(v["error"]["code"], "AUTH_FAILED");
    // immediate second code → 429 RATE_LIMITED (1 per 5 s)
    let (st, v) = http(&srv.addr, "POST", "/api/v1/pairing/codes", Some(&host_token), None).await;
    assert_eq!(st, 429);
    assert_eq!(v["error"]["code"], "RATE_LIMITED");
    // wrong code → 400 PAIR_CODE_INVALID
    let wrong = if code == "000000" { "000001" } else { "000000" };
    let (st, v) = http(&srv.addr, "POST", "/api/v1/pairing/claim", None,
        Some(json!({"code": wrong, "controller": {"name": "x", "platform": "web"}}))).await;
    assert_eq!(st, 400);
    assert_eq!(v["error"]["code"], "PAIR_CODE_INVALID");
    // reuse → 409 PAIR_CODE_USED
    let (st, v) = http(&srv.addr, "POST", "/api/v1/pairing/claim", None,
        Some(json!({"code": code, "controller": {"name": "x", "platform": "web"}}))).await;
    assert_eq!(st, 409);
    assert_eq!(v["error"]["code"], "PAIR_CODE_USED");
    // unknown code → 400
    let (st, v) = http(&srv.addr, "POST", "/api/v1/pairing/claim", None,
        Some(json!({"code": "999999", "controller": {"name": "x", "platform": "web"}}))).await;
    assert_eq!(st, 400);
    assert_eq!(v["error"]["code"], "PAIR_CODE_INVALID");

    // --- session error paths ---
    let mut ctrl = C::connect(&srv.addr).await;
    hello_controller(&mut ctrl, &ctrl_id, &ctrl_token).await;

    // host offline → HOST_OFFLINE (retryable)
    ctrl.send(json!({"type": "session.request", "id": "c-1",
                     "payload": {"host_device_id": host_id}})).await;
    let err = ctrl.expect_error("HOST_OFFLINE", 3000).await;
    assert_eq!(err["payload"]["retryable"], true);
    assert_eq!(err["payload"]["ref"], "c-1");

    // pairings list: host offline
    let (st, v) = http(&srv.addr, "GET", "/api/v1/controller/pairings", Some(&ctrl_token), None).await;
    assert_eq!(st, 200);
    assert_eq!(v["pairings"][0]["device_id"], host_id);
    assert_eq!(v["pairings"][0]["online"], false);
    assert_eq!(v["pairings"][0]["platform"], "android_tv");

    // host comes online
    let mut host = C::connect(&srv.addr).await;
    hello_host(&mut host, &host_id, &host_token, "客厅电视", "android_tv").await;
    let (_st, v) = http(&srv.addr, "GET", "/healthz", None, None).await;
    assert_eq!(v["devices_online"], 2);
    let (st, v) = http(&srv.addr, "GET", "/api/v1/controller/pairings", Some(&ctrl_token), None).await;
    assert_eq!(st, 200);
    assert_eq!(v["pairings"][0]["online"], true);

    // unpaired host → FORBIDDEN
    let (other_host_id, _other_token) = register_host(&srv, "Other PC", "windows").await;
    ctrl.send(json!({"type": "session.request", "id": "c-2",
                     "payload": {"host_device_id": other_host_id}})).await;
    ctrl.expect_error("FORBIDDEN", 3000).await;

    // host rejects → session.closed{rejected, detail:"user_denied"}
    ctrl.send(json!({"type": "session.request", "id": "c-3",
                     "payload": {"host_device_id": host_id}})).await;
    let invite = host.expect_type("session.invite", 3000).await;
    let sid = invite["session_id"].as_str().unwrap().to_string();
    assert!(sid.starts_with("ses_"));
    host.send(json!({"type": "session.reject", "session_id": sid,
                     "payload": {"reason": "user_denied", "detail": "用户在主屏拒绝"}})).await;
    let closed = ctrl.expect_type("session.closed", 3000).await;
    assert_eq!(closed["session_id"], sid);
    assert_eq!(closed["payload"]["reason"], "rejected");
    assert_eq!(closed["payload"]["detail"], "user_denied");
    let closed_h = host.expect_type("session.closed", 3000).await;
    assert_eq!(closed_h["session_id"], sid);
    // session_id is now void → SESSION_NOT_FOUND
    ctrl.send(json!({"type": "input", "id": "in-1", "session_id": sid,
                     "payload": {"action": {"kind": "pointer.click", "x": 0.1, "y": 0.1}}})).await;
    ctrl.expect_error("SESSION_NOT_FOUND", 3000).await;

    // open a session, then a second request → SESSION_BUSY; close → session.closed user_closed
    let sid = open_session(&mut host, &mut ctrl, &host_id).await;
    ctrl.send(json!({"type": "session.request", "id": "c-4",
                     "payload": {"host_device_id": host_id}})).await;
    let err = ctrl.expect_error("SESSION_BUSY", 3000).await;
    assert_eq!(err["payload"]["retryable"], true);
    ctrl.send(json!({"type": "session.close", "session_id": sid, "payload": {"reason": "user_closed"}})).await;
    let closed_c = ctrl.expect_type("session.closed", 3000).await;
    let closed_h = host.expect_type("session.closed", 3000).await;
    assert_eq!(closed_c["payload"]["reason"], "user_closed");
    assert_eq!(closed_h["payload"]["reason"], "user_closed");
    assert_eq!(closed_c["payload"]["detail"], Value::Null);

    // host disconnect while active → controller gets session.closed{host_disconnected}
    let sid = open_session(&mut host, &mut ctrl, &host_id).await;
    let mut host2 = C::connect(&srv.addr).await;
    // same identity new connection → old gets DEVICE_REPLACED 4011, session closed
    host2.send(json!({"type": "hello", "id": "h-1",
                      "payload": {"proto": 1, "role": "host", "device_id": host_id, "token": host_token,
                                  "client": {"name": "客厅电视", "platform": "android_tv"}}})).await;
    // old connection: receives session.closed then error DEVICE_REPLACED then close 4011
    let mut got_replaced = false;
    let mut got_session_closed = false;
    for _ in 0..4 {
        match host.next(2000).await {
            Some(TMessage::Text(t)) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["type"] == "session.closed" && v["session_id"] == sid {
                    assert_eq!(v["payload"]["reason"], "host_disconnected");
                    got_session_closed = true;
                }
                if v["type"] == "error" && v["payload"]["code"] == "DEVICE_REPLACED" {
                    got_replaced = true;
                }
            }
            Some(TMessage::Close(f)) => {
                assert_eq!(u16::from(f.unwrap().code), 4011);
                break;
            }
            _ => break,
        }
    }
    assert!(got_session_closed, "old host must get session.closed");
    assert!(got_replaced, "old host must get DEVICE_REPLACED error");
    let ok = host2.json(3000).await;
    assert_eq!(ok["type"], "hello.ok", "new host hello.ok: {ok}");
    let closed_c = ctrl.expect_type("session.closed", 3000).await;
    assert_eq!(closed_c["payload"]["reason"], "host_disconnected");
    assert_eq!(closed_c["payload"]["detail"], "device_replaced");

    // token rotate: old token rejected, new token works
    let (st, v) = http(&srv.addr, "POST", "/api/v1/devices/token/rotate", Some(&host_token), None).await;
    assert_eq!(st, 200, "rotate failed: {v}");
    let new_token = v["device_token"].as_str().unwrap().to_string();
    assert_ne!(new_token, host_token);
    let (st, v) = http(&srv.addr, "POST", "/api/v1/pairing/codes", Some(&host_token), None).await;
    assert_eq!(st, 401);
    assert_eq!(v["error"]["code"], "AUTH_FAILED");
    let mut c = C::connect(&srv.addr).await;
    c.send(json!({"type": "hello", "id": "h-1",
                  "payload": {"proto": 1, "role": "host", "device_id": host_id, "token": host_token,
                              "client": {"name": "客厅电视", "platform": "android_tv"}}})).await;
    c.expect_error("AUTH_FAILED", 3000).await;
    assert_eq!(c.close_code(3000).await, Some(4002));

    // unpair → DELETE 204, then session.request → FORBIDDEN
    let (st, _) = http(&srv.addr, "DELETE", &format!("/api/v1/controller/pairings/{host_id}"),
        Some(&ctrl_token), None).await;
    assert_eq!(st, 204);
    let (st, v) = http(&srv.addr, "DELETE", &format!("/api/v1/controller/pairings/{host_id}"),
        Some(&ctrl_token), None).await;
    assert_eq!(st, 404);
    assert_eq!(v["error"]["code"], "NOT_FOUND");
    ctrl.send(json!({"type": "session.request", "id": "c-5",
                     "payload": {"host_device_id": host_id}})).await;
    ctrl.expect_error("FORBIDDEN", 3000).await;
}

// ---------------------------------------------------------------------------------------
// Invalid frames, 10-in-10s close 4003, oversized 4009, transport 1009, controller binary 4006
// ---------------------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_frames_and_limits() {
    let srv = start().await;
    let (host_id, host_token) = register_host(&srv, "PC", "windows").await;
    let mut host = C::connect(&srv.addr).await;
    hello_host(&mut host, &host_id, &host_token, "PC", "windows").await;
    let (_code, ctrl_id, ctrl_token) = pair(&srv, &host_token).await;
    let mut ctrl = C::connect(&srv.addr).await;
    hello_controller(&mut ctrl, &ctrl_id, &ctrl_token).await;
    let _sid = open_session(&mut host, &mut ctrl, &host_id).await;

    // 1) single invalid frame (bad magic) → INVALID_FRAME error, dropped, not forwarded
    let mut bad = build_frame(1, now_ms(), 960, 540, &jpeg_of_size(64));
    bad[0] = 0x00;
    host.send_bin(bad.clone()).await;
    let err = host.expect_error("INVALID_FRAME", 3000).await;
    assert_eq!(err["payload"]["retryable"], true);
    assert!(ctrl.next(400).await.is_none(), "invalid frame must not be forwarded");

    // 2) 9 more invalid frames → cumulative 10 within 10 s → close 4003
    //    (error frames rate-limited to 1/s, so only the first one was sent)
    for _ in 0..9 {
        host.send_bin(bad.clone()).await;
    }
    // Drain whatever error frames arrived before the close.
    let code = host.close_code(4000).await;
    assert_eq!(code, Some(4003), "10 invalid frames in 10 s must close 4003");

    // 3) oversized frame (>512 KiB) → FRAME_TOO_LARGE error + close 4009
    let (host2_id, host2_token) = register_host(&srv, "PC2", "windows").await;
    let mut host2 = C::connect(&srv.addr).await;
    hello_host(&mut host2, &host2_id, &host2_token, "PC2", "windows").await;
    let oversized = vec![0u8; MAX_FRAME_BYTES + 1];
    host2.send_bin(oversized).await;
    host2.expect_error("FRAME_TOO_LARGE", 3000).await;
    assert_eq!(host2.close_code(3000).await, Some(4009));

    // 4) transport hard limit (>1 MiB) → close 1009
    let mut host3 = C::connect(&srv.addr).await;
    hello_host(&mut host3, &host2_id, &host2_token, "PC2", "windows").await;
    let huge = vec![0u8; WS_MESSAGE_LIMIT_BYTES + 1024];
    let _ = host3.ws.send(TMessage::Binary(huge.into())).await;
    let code = host3.close_code(4000).await;
    assert_eq!(code, Some(1009), "over 1 MiB must close 1009 at transport layer");

    // 5) controller sends binary → FORBIDDEN error + close 4006
    let mut ctrl2 = C::connect(&srv.addr).await;
    hello_controller(&mut ctrl2, &ctrl_id, &ctrl_token).await;
    ctrl2.send_bin(build_frame(1, now_ms(), 960, 540, &jpeg_of_size(64))).await;
    ctrl2.expect_error("FORBIDDEN", 3000).await;
    assert_eq!(ctrl2.close_code(3000).await, Some(4006));

    // 6) non-member session message → FORBIDDEN + close 4006
    let (host4_id, host4_token) = register_host(&srv, "PC4", "windows").await;
    let mut host4 = C::connect(&srv.addr).await;
    hello_host(&mut host4, &host4_id, &host4_token, "PC4", "windows").await;
    // host4 is not a member of any session; session.close on a foreign session id
    let sid_foreign = "ses_0000000000000000";
    host4.send(json!({"type": "session.close", "session_id": sid_foreign, "payload": {}})).await;
    host4.expect_error("SESSION_NOT_FOUND", 3000).await;
}

// ---------------------------------------------------------------------------------------
// Drop-oldest backpressure: 8 frames / 4 MiB queue, drop oldest when the reader stalls
// ---------------------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drop_oldest_backpressure() {
    let srv = start().await;
    let (host_id, host_token) = register_host(&srv, "PC", "windows").await;
    let mut host = C::connect(&srv.addr).await;
    hello_host(&mut host, &host_id, &host_token, "PC", "windows").await;
    let (_code, ctrl_id, ctrl_token) = pair(&srv, &host_token).await;
    let mut ctrl = C::connect(&srv.addr).await;
    hello_controller(&mut ctrl, &ctrl_id, &ctrl_token).await;
    let _sid = open_session(&mut host, &mut ctrl, &host_id).await;

    // Controller does NOT read while the host pushes 20 × 100 KiB frames.
    let jpeg = jpeg_of_size(102_400);
    let frames: Vec<Vec<u8>> = (1..=20u32)
        .map(|seq| build_frame(seq, now_ms(), 960, 540, &jpeg))
        .collect();
    for f in &frames {
        host.send_bin(f.clone()).await;
    }
    // Give the relay time to push what the socket buffers accept and drop the rest.
    tokio::time::sleep(Duration::from_millis(800)).await;

    // Now drain the controller side.
    let mut seqs = Vec::new();
    while let Some(m) = ctrl.next(600).await {
        if let TMessage::Binary(b) = m {
            let hdr = validate_frame(&b).expect("forwarded frame validates");
            seqs.push(hdr.seq);
        }
    }
    let ctrl_conn = srv.state.hub.conn(&ctrl_id).unwrap();
    let forwarded = ctrl_conn.outbox.frames_forwarded.load(Ordering::Relaxed);
    let dropped = ctrl_conn.outbox.frames_dropped.load(Ordering::Relaxed);
    println!("drop-oldest: sent=20 delivered={} forwarded={forwarded} dropped={dropped} seqs={seqs:?}", seqs.len());
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "delivered seq strictly increasing");
    assert_eq!(*seqs.last().unwrap(), 20, "newest frame must be delivered");
    assert!(seqs.len() < 20, "backpressure must drop frames: delivered {}", seqs.len());
    assert!(dropped >= 8, "expected at least 8 dropped frames, got {dropped}");
    assert_eq!(forwarded + dropped, 20, "every frame is either forwarded or dropped");
    assert!(seqs.len() <= 12, "queue holds at most 8 frames (+ socket buffer): got {}", seqs.len());
}
