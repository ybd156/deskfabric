//! Integration tests for the relay: REST pairing/registration, WS auth, session
//! routing, frame forwarding, rate limits, audit log, static hosting and shutdown.
//!
//! Everything runs against an in-process relay on 127.0.0.1 with an in-memory
//! SQLite store and a mock clock (no real time dependence except explicit waits).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use rd_protocol::errors::close_code;
use rd_protocol::frame::build_frame;
use relay::config::Config;
use relay::http::{router, AppState};
use relay::store::{AuditEntry, Store};
use relay::util::Clock;

const T0: u64 = 1_800_000_000_000;

// ---------------------------------------------------------------------------
// Test server
// ---------------------------------------------------------------------------

struct TestServer {
    addr: SocketAddr,
    state: Arc<AppState>,
    clock: Arc<AtomicU64>,
}

impl TestServer {
    async fn start(cfg: Config) -> TestServer {
        let clock = Arc::new(AtomicU64::new(T0));
        let clock_handle = clock.clone();
        let clock_fn: Clock = Arc::new(move || clock_handle.load(Ordering::SeqCst));
        let store = Store::open_in_memory(clock_fn.clone()).expect("in-memory store");
        let state = AppState::new_with_clock(cfg, store, clock_fn);
        let app = router(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        TestServer { addr, state, clock }
    }

    fn advance(&self, ms: u64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
    }

    fn audit(&self, event: &str) -> Vec<AuditEntry> {
        self.state
            .store
            .audit_entries(2000)
            .into_iter()
            .filter(|e| e.event == event)
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Raw HTTP/1.1 client (Connection: close)
// ---------------------------------------------------------------------------

struct HttpResp {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

impl HttpResp {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|e| panic!("non-JSON body ({e}): {:?}", self.body))
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_ascii_lowercase()).map(|s| s.as_str())
    }
}

fn decode_chunked(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = raw;
    loop {
        let Some(pos) = rest.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let line = String::from_utf8_lossy(&rest[..pos]);
        let size = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16).unwrap_or(0);
        rest = &rest[pos + 2..];
        if size == 0 || rest.len() < size {
            break;
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size..];
        if rest.starts_with(b"\r\n") {
            rest = &rest[2..];
        }
    }
    out
}

async fn http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> HttpResp {
    let body_bytes = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n"
    );
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
    }
    req.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    let mut stream = TcpStream::connect(addr).await.expect("http connect");
    stream.write_all(req.as_bytes()).await.unwrap();
    stream.write_all(&body_bytes).await.unwrap();
    let mut buf = Vec::new();
    timeout(Duration::from_secs(5), stream.read_to_end(&mut buf))
        .await
        .expect("http response timeout")
        .expect("http read");
    let split = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http header terminator");
    let head = String::from_utf8_lossy(&buf[..split]).to_string();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("bad status line: {status_line:?}"));
    let mut headers_map = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers_map.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let raw_body = &buf[split + 4..];
    let body_bytes = if headers_map
        .get("transfer-encoding")
        .map(|v| v.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false)
    {
        decode_chunked(raw_body)
    } else {
        raw_body.to_vec()
    };
    HttpResp {
        status,
        headers: headers_map,
        body: String::from_utf8_lossy(&body_bytes).to_string(),
    }
}

// ---------------------------------------------------------------------------
// WebSocket test client
// ---------------------------------------------------------------------------

enum Inbound {
    Json(Value),
    Binary(Vec<u8>),
    Closed(Option<(u16, String)>),
    Timeout,
}

struct Ws {
    stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

impl Ws {
    async fn connect(addr: SocketAddr, headers: &[(&str, &str)]) -> Result<Ws, String> {
        let mut req = format!("ws://{addr}/ws")
            .into_client_request()
            .map_err(|e| e.to_string())?;
        for (k, v) in headers {
            let name = HeaderName::from_bytes(k.as_bytes()).map_err(|e| e.to_string())?;
            let value = HeaderValue::from_str(v).map_err(|e| e.to_string())?;
            req.headers_mut().insert(name, value);
        }
        match timeout(Duration::from_secs(5), tokio_tungstenite::connect_async(req)).await {
            Err(_) => Err("connect timeout".to_string()),
            Ok(Err(e)) => Err(e.to_string()),
            Ok(Ok((stream, _resp))) => Ok(Ws { stream }),
        }
    }

    async fn send_json(&mut self, v: &Value) {
        self.stream
            .send(Message::Text(v.to_string().into()))
            .await
            .expect("ws send text");
    }

    /// Best-effort send for tests where the relay may already be closing the socket.
    async fn try_send_json(&mut self, v: &Value) -> bool {
        self.stream.send(Message::Text(v.to_string().into())).await.is_ok()
    }

    async fn send_bin(&mut self, b: &[u8]) {
        self.stream
            .send(Message::Binary(b.to_vec().into()))
            .await
            .expect("ws send binary");
    }

    async fn send_text(&mut self, t: &str) {
        self.stream
            .send(Message::Text(t.to_string().into()))
            .await
            .expect("ws send text");
    }

    async fn recv(&mut self, ms: u64) -> Inbound {
        let deadline = Duration::from_millis(ms);
        loop {
            match timeout(deadline, self.stream.next()).await {
                Err(_) => return Inbound::Timeout,
                Ok(None) => return Inbound::Closed(None),
                Ok(Some(Err(_))) => return Inbound::Closed(None),
                Ok(Some(Ok(Message::Text(t)))) => {
                    let v: Value = serde_json::from_str(t.as_str())
                        .unwrap_or_else(|e| panic!("server sent non-JSON text ({e}): {t}"));
                    return Inbound::Json(v);
                }
                Ok(Some(Ok(Message::Binary(b)))) => return Inbound::Binary(b.to_vec()),
                Ok(Some(Ok(Message::Close(frame)))) => {
                    return Inbound::Closed(frame.map(|f| (u16::from(f.code), f.reason.to_string())));
                }
                Ok(Some(Ok(Message::Ping(_)))) | Ok(Some(Ok(Message::Pong(_)))) => continue,
                Ok(Some(Ok(_))) => continue,
            }
        }
    }

    /// Wait for a JSON message of the given `type`; panic with details otherwise.
    async fn expect(&mut self, msg_type: &str) -> Value {
        loop {
            match self.recv(3000).await {
                Inbound::Json(v) => {
                    let t = v["type"].as_str().unwrap_or("");
                    if t == msg_type {
                        return v;
                    }
                    panic!("expected {msg_type}, got {v}");
                }
                Inbound::Binary(b) => panic!("expected {msg_type}, got binary {} bytes", b.len()),
                Inbound::Closed(c) => panic!("expected {msg_type}, connection closed: {c:?}"),
                Inbound::Timeout => panic!("expected {msg_type}, timed out"),
            }
        }
    }

    async fn expect_bin(&mut self) -> Vec<u8> {
        loop {
            match self.recv(3000).await {
                Inbound::Binary(b) => return b,
                Inbound::Json(v) => panic!("expected binary frame, got {v}"),
                Inbound::Closed(c) => panic!("expected binary frame, closed: {c:?}"),
                Inbound::Timeout => panic!("expected binary frame, timed out"),
            }
        }
    }

    async fn expect_error(&mut self, code: &str) -> Value {
        loop {
            match self.recv(3000).await {
                Inbound::Json(v) => {
                    if v["type"] == "error" && v["payload"]["code"] == code {
                        return v;
                    }
                    panic!("expected error {code}, got {v}");
                }
                Inbound::Binary(b) => panic!("expected error {code}, got binary {} bytes", b.len()),
                Inbound::Closed(c) => panic!("expected error {code}, closed: {c:?}"),
                Inbound::Timeout => panic!("expected error {code}, timed out"),
            }
        }
    }

    async fn expect_close(&mut self, code: u16) -> String {
        loop {
            match self.recv(3000).await {
                Inbound::Closed(Some((c, reason))) => {
                    assert_eq!(c, code, "close code mismatch (reason={reason})");
                    return reason;
                }
                Inbound::Closed(None) => panic!("expected close {code}, got close without frame"),
                Inbound::Json(v) => panic!("expected close {code}, got {v}"),
                Inbound::Binary(b) => panic!("expected close {code}, got binary {} bytes", b.len()),
                Inbound::Timeout => panic!("expected close {code}, timed out"),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Domain helpers
// ---------------------------------------------------------------------------

struct Paired {
    host_id: String,
    host_token: String,
    ctrl_id: String,
    ctrl_token: String,
}

async fn register(s: &TestServer, name: &str, platform: &str, ip: &str) -> (String, String) {
    let r = http(
        s.addr,
        "POST",
        "/api/v1/devices/register",
        &[("x-forwarded-for", ip)],
        Some(&json!({"name": name, "platform": platform, "client_version": "0.1.0"})),
    )
    .await;
    assert_eq!(r.status, 201, "register failed: {}", r.body);
    let j = r.json();
    (
        j["device_id"].as_str().unwrap().to_string(),
        j["device_token"].as_str().unwrap().to_string(),
    )
}

async fn claim(s: &TestServer, code: &str, ip: &str) -> HttpResp {
    http(
        s.addr,
        "POST",
        "/api/v1/pairing/claim",
        &[("x-forwarded-for", ip)],
        Some(&json!({"code": code, "controller": {"name": "Test Controller", "platform": "web"}})),
    )
    .await
}

async fn paired(s: &TestServer, ip: &str) -> Paired {
    let (host_id, host_token) = register(s, "Host PC", "windows", ip).await;
    let auth = format!("Bearer {host_token}");
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &auth), ("x-forwarded-for", ip)],
        None,
    )
    .await;
    assert_eq!(r.status, 201, "pairing code failed: {}", r.body);
    let code = r.json()["code"].as_str().unwrap().to_string();
    let r = claim(s, &code, ip).await;
    assert_eq!(r.status, 200, "claim failed: {}", r.body);
    let j = r.json();
    Paired {
        host_id,
        host_token,
        ctrl_id: j["controller_id"].as_str().unwrap().to_string(),
        ctrl_token: j["controller_token"].as_str().unwrap().to_string(),
    }
}

fn hello_host(device_id: &str, token: &str, platform: &str, name: &str) -> Value {
    json!({
        "type": "hello", "id": "h-1",
        "payload": {
            "proto": 1, "role": "host",
            "device_id": device_id, "token": token,
            "client": {"name": name, "platform": platform, "version": "0.1.0"}
        }
    })
}

fn hello_ctrl(controller_id: &str, token: &str, platform: &str, name: &str) -> Value {
    json!({
        "type": "hello", "id": "h-1",
        "payload": {
            "proto": 1, "role": "controller",
            "controller_id": controller_id, "token": token,
            "client": {"name": name, "platform": platform, "version": "0.1.0"}
        }
    })
}

async fn ws_host(s: &TestServer, p: &Paired) -> Ws {
    let mut ws = Ws::connect(s.addr, &[]).await.expect("ws connect");
    ws.send_json(&hello_host(&p.host_id, &p.host_token, "windows", "Host PC"))
        .await;
    let ok = ws.expect("hello.ok").await;
    assert_eq!(ok["payload"]["role"], "host");
    ws
}

async fn ws_ctrl(s: &TestServer, p: &Paired) -> Ws {
    let mut ws = Ws::connect(s.addr, &[]).await.expect("ws connect");
    ws.send_json(&hello_ctrl(&p.ctrl_id, &p.ctrl_token, "web", "Test Controller"))
        .await;
    let ok = ws.expect("hello.ok").await;
    assert_eq!(ok["payload"]["role"], "controller");
    ws
}

fn accept_msg(sid: &str, remote_switch_allowed: bool) -> Value {
    json!({
        "type": "session.accept", "id": "acc-1", "session_id": sid,
        "payload": {
            "capabilities": {
                "input": {"pointer": ["move", "click"], "keys": ["Enter"]},
                "backend": {"mode": "nonroot", "remote_switch_allowed": remote_switch_allowed}
            },
            "stream": {"preset": "balanced", "fps": 10, "long_edge": 1280, "quality": 70}
        }
    })
}

async fn open_session(_s: &TestServer, p: &Paired, host: &mut Ws, ctrl: &mut Ws) -> String {
    ctrl.send_json(&json!({
        "type": "session.request", "id": "sr-1",
        "payload": {"host_device_id": p.host_id, "stream": {"preset": "balanced"}}
    }))
    .await;
    let invite = host.expect("session.invite").await;
    let sid = invite["session_id"].as_str().unwrap().to_string();
    assert!(sid.starts_with("ses_"), "unexpected session id {sid}");
    assert_eq!(invite["payload"]["controller"]["controller_id"], p.ctrl_id);
    assert_eq!(invite["payload"]["controller"]["name"], "Test Controller");
    assert_eq!(invite["payload"]["requested"]["preset"], "balanced");
    host.send_json(&accept_msg(&sid, true)).await;
    let opened_c = ctrl.expect("session.opened").await;
    let opened_h = host.expect("session.opened").await;
    for opened in [&opened_c, &opened_h] {
        assert_eq!(opened["session_id"], sid);
        assert_eq!(opened["payload"]["host"]["device_id"], p.host_id);
        assert_eq!(opened["payload"]["host"]["name"], "Host PC");
        assert_eq!(opened["payload"]["host"]["platform"], "windows");
        assert_eq!(opened["payload"]["controller"]["controller_id"], p.ctrl_id);
        assert_eq!(opened["payload"]["limits"]["max_frame_bytes"], 524_288);
        assert_eq!(opened["payload"]["limits"]["max_stream_fps"], 240);
        assert_eq!(opened["payload"]["limits"]["max_bitrate_kbps"], 200_000);
        assert_eq!(opened["payload"]["limits"]["max_input_msg_per_sec"], 60);
        assert_eq!(opened["payload"]["stream"]["preset"], "balanced");
        assert_eq!(opened["payload"]["stream"]["fps"], 10);
        assert_eq!(opened["payload"]["stream"]["actual_fps"], 0);
        assert_eq!(opened["payload"]["stream"]["frame_seq"], 0);
        assert_eq!(opened["payload"]["stream"]["dropped"], 0);
        assert_eq!(opened["payload"]["stream"]["adaptive"], "none");
    }
    assert_eq!(opened_c["payload"]["capabilities"], opened_h["payload"]["capabilities"]);
    sid
}

// ---------------------------------------------------------------------------
// REST: health, security headers, static hosting
// ---------------------------------------------------------------------------

#[tokio::test]
async fn healthz_and_security_headers() {
    let s = TestServer::start(Config::for_tests()).await;
    let r = http(s.addr, "GET", "/healthz", &[], None).await;
    assert_eq!(r.status, 200);
    let j = r.json();
    assert_eq!(j["status"], "ok");
    assert_eq!(j["proto"], 1);
    assert_eq!(j["devices_online"], 0);
    assert!(j["time"].as_u64().unwrap() >= T0);
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(r.header("x-frame-options"), Some("DENY"));
    assert_eq!(r.header("referrer-policy"), Some("no-referrer"));
    assert!(r.header("permissions-policy").unwrap().contains("camera=()"));
    assert!(r
        .header("content-security-policy")
        .unwrap()
        .contains("default-src 'self'"));
    assert!(r.header("strict-transport-security").is_none());

    // https public_url → HSTS present
    let mut cfg = Config::for_tests();
    cfg.public_url = "https://relay.example.com".to_string();
    let s2 = TestServer::start(cfg).await;
    let r = http(s2.addr, "GET", "/healthz", &[], None).await;
    assert!(r.header("strict-transport-security").is_some());
}

#[tokio::test]
async fn static_hosting_spa_fallback_and_api_404() {
    // No static dir configured → JSON 404 for /.
    let s = TestServer::start(Config::for_tests()).await;
    let r = http(s.addr, "GET", "/", &[], None).await;
    assert_eq!(r.status, 404);
    assert_eq!(r.json()["error"]["code"], "NOT_FOUND");

    // With a static dir → files served, unknown non-API paths fall back to index.html,
    // unknown /api paths stay JSON 404.
    let dir = std::env::temp_dir().join(format!("relay-static-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("index.html"),
        "<!doctype html><title>RD</title><div id=\"app\"></div>",
    )
    .unwrap();
    std::fs::write(dir.join("app.js"), "console.log('rd')").unwrap();
    let mut cfg = Config::for_tests();
    cfg.static_dir = Some(dir.clone());
    let s = TestServer::start(cfg).await;

    let r = http(s.addr, "GET", "/", &[], None).await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("id=\"app\""), "body={}", r.body);
    assert!(r
        .header("content-security-policy")
        .unwrap()
        .contains("default-src 'self'"));
    // Static PWA responses must never be cached by the browser / Cloudflare edge.
    assert_eq!(r.header("cache-control"), Some("no-cache"));

    // SPA deep link → index.html fallback
    let r = http(s.addr, "GET", "/pair/ABC123", &[], None).await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("id=\"app\""));
    assert_eq!(r.header("cache-control"), Some("no-cache"));

    let r = http(s.addr, "GET", "/app.js", &[], None).await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("console.log"));
    assert_eq!(r.header("cache-control"), Some("no-cache"));

    // Unknown API route → JSON 404, never SPA fallback (and no no-cache override)
    let r = http(s.addr, "GET", "/api/v1/nope", &[], None).await;
    assert_eq!(r.status, 404);
    assert_eq!(r.json()["error"]["code"], "NOT_FOUND");
    assert!(r.header("content-security-policy").is_some());
    assert!(r.header("cache-control").is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// REST: registration / token rotation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn register_validation_secret_and_audit() {
    let mut cfg = Config::for_tests();
    cfg.enroll_secret = Some("s3cret".into());
    let s = TestServer::start(cfg).await;
    let ip = ("x-forwarded-for", "10.0.0.1");

    // missing secret
    let r = http(
        s.addr,
        "POST",
        "/api/v1/devices/register",
        &[ip],
        Some(&json!({"name": "PC", "platform": "windows"})),
    )
    .await;
    assert_eq!(r.status, 403);
    assert_eq!(r.json()["error"]["code"], "FORBIDDEN");

    // wrong secret
    let r = http(
        s.addr,
        "POST",
        "/api/v1/devices/register",
        &[ip, ("x-enroll-secret", "nope")],
        Some(&json!({"name": "PC", "platform": "windows"})),
    )
    .await;
    assert_eq!(r.status, 403);

    // invalid platform
    let r = http(
        s.addr,
        "POST",
        "/api/v1/devices/register",
        &[ip, ("x-enroll-secret", "s3cret")],
        Some(&json!({"name": "PC", "platform": "macos"})),
    )
    .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.json()["error"]["code"], "INVALID_REQUEST");

    // empty name
    let r = http(
        s.addr,
        "POST",
        "/api/v1/devices/register",
        &[ip, ("x-enroll-secret", "s3cret")],
        Some(&json!({"name": "   ", "platform": "windows"})),
    )
    .await;
    assert_eq!(r.status, 400);

    // ok
    let r = http(
        s.addr,
        "POST",
        "/api/v1/devices/register",
        &[ip, ("x-enroll-secret", "s3cret")],
        Some(&json!({"name": "PC", "platform": "windows", "client_version": "1.0.0"})),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let j = r.json();
    let device_id = j["device_id"].as_str().unwrap().to_string();
    let token = j["device_token"].as_str().unwrap().to_string();
    assert!(device_id.starts_with("dev_"));
    assert!(token.len() >= 32);
    assert_eq!(j["proto"], 1);
    assert!(j["server_time"].as_u64().unwrap() >= T0);

    // audit: register row with the device id / ip, never the token
    let reg = s
        .audit("register")
        .into_iter()
        .find(|e| e.actor_id.as_deref() == Some(device_id.as_str()))
        .expect("register audit row");
    assert_eq!(reg.actor_type, "host");
    assert_eq!(reg.ip.as_deref(), Some("10.0.0.1"));
    assert_eq!(reg.detail["platform"], "windows");
    let raw = format!("{:?}", s.state.store.audit_entries(200));
    assert!(!raw.contains(&token), "token leaked into audit log");
    assert!(!raw.contains("s3cret"), "enroll secret leaked into audit log");
}

#[tokio::test]
async fn register_rate_limited_per_ip() {
    let s = TestServer::start(Config::for_tests()).await;
    let ip = ("x-forwarded-for", "10.9.9.9");
    for i in 0..5 {
        let r = http(
            s.addr,
            "POST",
            "/api/v1/devices/register",
            &[ip],
            Some(&json!({"name": format!("PC{i}"), "platform": "windows"})),
        )
        .await;
        assert_eq!(r.status, 201, "attempt {i}: {}", r.body);
    }
    let r = http(
        s.addr,
        "POST",
        "/api/v1/devices/register",
        &[ip],
        Some(&json!({"name": "PC5", "platform": "windows"})),
    )
    .await;
    assert_eq!(r.status, 429);
    let j = r.json();
    assert_eq!(j["error"]["code"], "RATE_LIMITED");
    assert_eq!(j["error"]["retryable"], true);

    // another IP is unaffected
    let r = http(
        s.addr,
        "POST",
        "/api/v1/devices/register",
        &[("x-forwarded-for", "10.9.9.10")],
        Some(&json!({"name": "Other", "platform": "android_tv"})),
    )
    .await;
    assert_eq!(r.status, 201);
    assert!(s
        .audit("rate_limit")
        .iter()
        .any(|e| e.detail["scope"] == "register"));
}

#[tokio::test]
async fn token_rotate_invalidates_old_token_and_kicks_ws() {
    let s = TestServer::start(Config::for_tests()).await;
    let (dev, tok) = register(&s, "PC", "windows", "10.0.0.1").await;

    let mut ws = Ws::connect(s.addr, &[]).await.unwrap();
    ws.send_json(&hello_host(&dev, &tok, "windows", "PC")).await;
    let hok = ws.expect("hello.ok").await;
    assert_eq!(hok["payload"]["device_id"], dev);

    let auth = format!("Bearer {tok}");
    let r = http(
        s.addr,
        "POST",
        "/api/v1/devices/token/rotate",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let new_tok = r.json()["device_token"].as_str().unwrap().to_string();
    assert_ne!(new_tok, tok);

    // old WS is kicked: error AUTH_FAILED then close 4002
    ws.expect_error("AUTH_FAILED").await;
    ws.expect_close(close_code::AUTH_FAILED).await;

    // old token rejected with 401 AUTH_FAILED
    let r = http(
        s.addr,
        "GET",
        "/api/v1/host/pairings",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 401);
    assert_eq!(r.json()["error"]["code"], "AUTH_FAILED");

    // new token works
    let r = http(
        s.addr,
        "GET",
        "/api/v1/host/pairings",
        &[("authorization", &format!("Bearer {new_tok}"))],
        None,
    )
    .await;
    assert_eq!(r.status, 200);

    // missing token → 401 AUTH_REQUIRED
    let r = http(s.addr, "GET", "/api/v1/host/pairings", &[], None).await;
    assert_eq!(r.status, 401);
    assert_eq!(r.json()["error"]["code"], "AUTH_REQUIRED");

    // host token on controller endpoint → 401 AUTH_FAILED
    let r = http(
        s.addr,
        "GET",
        "/api/v1/controller/pairings",
        &[("authorization", &format!("Bearer {new_tok}"))],
        None,
    )
    .await;
    assert_eq!(r.status, 401);
    assert_eq!(r.json()["error"]["code"], "AUTH_FAILED");

    assert_eq!(s.audit("token_rotate").len(), 1);
}

// ---------------------------------------------------------------------------
// REST: pairing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pairing_code_flow_lists_unpair_and_errors() {
    let s = TestServer::start(Config::for_tests()).await;
    let (dev, tok) = register(&s, "My PC", "windows", "10.0.0.1").await;
    let auth = format!("Bearer {tok}");

    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let cj = r.json();
    let code = cj["code"].as_str().unwrap().to_string();
    assert_eq!(code.len(), 6);
    assert!(code.bytes().all(|b| b.is_ascii_digit()), "code={code}");
    assert_eq!(cj["ttl_s"], 300);
    assert_eq!(cj["expires_at"].as_u64().unwrap(), T0 + 300_000);

    // second code immediately → 429 (5 s per-host cooldown)
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 429);
    assert_eq!(r.json()["error"]["code"], "RATE_LIMITED");

    // wrong code → 400 PAIR_CODE_INVALID
    let wrong = if code == "000000" { "000001" } else { "000000" };
    let r = claim(&s, wrong, "10.0.0.2").await;
    assert_eq!(r.status, 400);
    assert_eq!(r.json()["error"]["code"], "PAIR_CODE_INVALID");

    // malformed code → 400 PAIR_CODE_INVALID
    let r = claim(&s, "12ab", "10.0.0.2").await;
    assert_eq!(r.status, 400);
    assert_eq!(r.json()["error"]["code"], "PAIR_CODE_INVALID");

    // claim ok
    let r = claim(&s, &code, "10.0.0.2").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let cl = r.json();
    let cid = cl["controller_id"].as_str().unwrap().to_string();
    let ctok = cl["controller_token"].as_str().unwrap().to_string();
    assert!(cid.starts_with("ctl_"));
    assert!(ctok.len() >= 32);
    assert_eq!(cl["proto"], 1);
    assert_eq!(cl["host"]["device_id"], dev);
    assert_eq!(cl["host"]["name"], "My PC");
    assert_eq!(cl["host"]["platform"], "windows");

    // same code again → 409 PAIR_CODE_USED
    let r = claim(&s, &code, "10.0.0.2").await;
    assert_eq!(r.status, 409);
    assert_eq!(r.json()["error"]["code"], "PAIR_CODE_USED");

    // host pairings
    let r = http(
        s.addr,
        "GET",
        "/api/v1/host/pairings",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 200);
    let j = r.json();
    let controllers = j["controllers"].as_array().unwrap();
    assert_eq!(controllers.len(), 1);
    assert_eq!(controllers[0]["controller_id"], cid);
    assert_eq!(controllers[0]["name"], "Test Controller");
    assert_eq!(controllers[0]["platform"], "web");
    assert_eq!(controllers[0]["online"], false);

    // controller pairings
    let r = http(
        s.addr,
        "GET",
        "/api/v1/controller/pairings",
        &[("authorization", &format!("Bearer {ctok}"))],
        None,
    )
    .await;
    assert_eq!(r.status, 200);
    let j = r.json();
    let hosts = j["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0]["device_id"], dev);
    assert_eq!(hosts[0]["name"], "My PC");
    assert_eq!(hosts[0]["platform"], "windows");
    assert_eq!(hosts[0]["online"], false);

    // unpair from host
    let r = http(
        s.addr,
        "DELETE",
        &format!("/api/v1/host/pairings/{cid}"),
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 204);
    // again → 404
    let r = http(
        s.addr,
        "DELETE",
        &format!("/api/v1/host/pairings/{cid}"),
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 404);
    assert_eq!(r.json()["error"]["code"], "NOT_FOUND");

    // both lists are now empty
    let r = http(
        s.addr,
        "GET",
        "/api/v1/host/pairings",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(r.json()["controllers"].as_array().unwrap().len(), 0);
    let r = http(
        s.addr,
        "GET",
        "/api/v1/controller/pairings",
        &[("authorization", &format!("Bearer {ctok}"))],
        None,
    )
    .await;
    assert_eq!(r.json()["hosts"].as_array().unwrap().len(), 0);

    // audit trail
    let creates = s.audit("pair_code_create");
    assert_eq!(creates.len(), 1);
    let detail = creates[0].detail.as_object().unwrap();
    assert_eq!(detail.len(), 1, "unexpected create audit detail: {detail:?}");
    assert!(detail.contains_key("expires_at"));
    assert!(s.audit("pair_code_claim_ok").len() == 1);
    assert!(s.audit("pair_code_claim_fail").len() >= 2);
    assert!(s.audit("unpair").len() == 1);
}

#[tokio::test]
async fn pairing_code_expiry_attempt_budget_and_supersede() {
    let s = TestServer::start(Config::for_tests()).await;

    // --- attempt budget: 5 wrong attempts burn the code ---
    let (_, tok1) = register(&s, "PC1", "windows", "10.0.0.1").await;
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &format!("Bearer {tok1}"))],
        None,
    )
    .await;
    let code1 = r.json()["code"].as_str().unwrap().to_string();
    let wrong = if code1 == "000000" { "000001" } else { "000000" };
    for i in 0..4 {
        let r = claim(&s, wrong, "10.0.0.2").await;
        assert_eq!(r.status, 400, "wrong attempt {i}: {}", r.body);
        assert_eq!(r.json()["error"]["code"], "PAIR_CODE_INVALID");
    }
    // 5th wrong attempt burns the code but still answers PAIR_CODE_INVALID
    let r = claim(&s, wrong, "10.0.0.2").await;
    assert_eq!(r.status, 400);
    assert_eq!(r.json()["error"]["code"], "PAIR_CODE_INVALID");
    // the correct code is now rejected as attempts exceeded
    let r = claim(&s, &code1, "10.0.0.2").await;
    assert_eq!(r.status, 429);
    assert_eq!(r.json()["error"]["code"], "PAIR_ATTEMPTS_EXCEEDED");

    // --- expiry: TTL 300 s ---
    let (_, tok2) = register(&s, "PC2", "windows", "10.0.0.3").await;
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &format!("Bearer {tok2}"))],
        None,
    )
    .await;
    let code2 = r.json()["code"].as_str().unwrap().to_string();
    s.advance(300_001);
    let r = claim(&s, &code2, "10.0.0.4").await;
    assert_eq!(r.status, 410);
    assert_eq!(r.json()["error"]["code"], "PAIR_CODE_EXPIRED");

    // --- supersede: a new code invalidates the previous unused one ---
    let (_, tok3) = register(&s, "PC3", "windows", "10.0.0.5").await;
    let auth3 = format!("Bearer {tok3}");
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &auth3)],
        None,
    )
    .await;
    let old_code = r.json()["code"].as_str().unwrap().to_string();
    s.advance(5_001);
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &auth3)],
        None,
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let new_code = r.json()["code"].as_str().unwrap().to_string();
    assert_ne!(old_code, new_code);
    let r = claim(&s, &old_code, "10.0.0.6").await;
    assert_eq!(r.status, 400, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "PAIR_CODE_INVALID");
    let r = claim(&s, &new_code, "10.0.0.6").await;
    assert_eq!(r.status, 200, "{}", r.body);
}

#[tokio::test]
async fn claim_origin_check_and_rate_limit() {
    let s = TestServer::start(Config::for_tests()).await;

    // disallowed Origin → 403 FORBIDDEN + audit
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/claim",
        &[("origin", "http://evil.example"), ("x-forwarded-for", "10.1.1.1")],
        Some(&json!({"code": "123456", "controller": {"name": "Web", "platform": "web"}})),
    )
    .await;
    assert_eq!(r.status, 403);
    assert_eq!(r.json()["error"]["code"], "FORBIDDEN");
    assert!(s
        .audit("forbidden_route")
        .iter()
        .any(|e| e.detail["scope"] == "pairing/claim" && e.detail["origin"] == "http://evil.example"));

    // Origin matching public_url is allowed (bad code → 400, not 403)
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/claim",
        &[("origin", "http://localhost:27183"), ("x-forwarded-for", "10.1.1.1")],
        Some(&json!({"code": "123456", "controller": {"name": "Web", "platform": "web"}})),
    )
    .await;
    assert_eq!(r.status, 400);

    // per-IP rate limit: 10 claims/min → 11th is 429
    for i in 0..10 {
        let r = claim(&s, "123456", "10.1.1.2").await;
        assert_eq!(r.status, 400, "claim {i}: {}", r.body);
    }
    let r = claim(&s, "123456", "10.1.1.2").await;
    assert_eq!(r.status, 429);
    assert_eq!(r.json()["error"]["code"], "RATE_LIMITED");
    assert!(s
        .audit("rate_limit")
        .iter()
        .any(|e| e.detail["scope"] == "pairing/claim"));
}

// ---------------------------------------------------------------------------
// WS: authentication
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ws_auth_errors_and_audit() {
    let s = TestServer::start(Config::for_tests()).await;
    let (dev, tok) = register(&s, "PC", "windows", "10.0.0.1").await;

    // first message is not hello → AUTH_REQUIRED / 4001
    let mut ws = Ws::connect(s.addr, &[]).await.unwrap();
    ws.send_json(&json!({"type": "ping", "id": "p1", "payload": {}})).await;
    ws.expect_error("AUTH_REQUIRED").await;
    ws.expect_close(close_code::AUTH_REQUIRED).await;

    // wrong proto version → UNSUPPORTED_VERSION / 4005
    let mut ws = Ws::connect(s.addr, &[]).await.unwrap();
    let mut h = hello_host(&dev, &tok, "windows", "PC");
    h["payload"]["proto"] = json!(2);
    ws.send_json(&h).await;
    ws.expect_error("UNSUPPORTED_VERSION").await;
    ws.expect_close(close_code::UNSUPPORTED_VERSION).await;

    // bad token → AUTH_FAILED / 4002
    let mut ws = Ws::connect(s.addr, &[]).await.unwrap();
    ws.send_json(&hello_host(&dev, "not-the-token", "windows", "PC")).await;
    ws.expect_error("AUTH_FAILED").await;
    ws.expect_close(close_code::AUTH_FAILED).await;

    // platform mismatch (registered windows, hello claims android_phone) → AUTH_FAILED / 4002
    let mut ws = Ws::connect(s.addr, &[]).await.unwrap();
    ws.send_json(&hello_host(&dev, &tok, "android_phone", "PC")).await;
    ws.expect_error("AUTH_FAILED").await;
    ws.expect_close(close_code::AUTH_FAILED).await;

    // missing identity → INVALID_REQUEST / 4002
    let mut ws = Ws::connect(s.addr, &[]).await.unwrap();
    ws.send_json(&json!({
        "type": "hello", "id": "h-1",
        "payload": {"proto": 1, "role": "host", "token": tok,
                    "client": {"name": "PC", "platform": "windows", "version": "0.1.0"}}
    }))
    .await;
    ws.expect_error("INVALID_REQUEST").await;
    ws.expect_close(close_code::AUTH_FAILED).await;

    // failed attempts are audited
    let fails = s.audit("ws_auth_fail");
    assert!(fails.iter().any(|e| e.detail["reason"] == "first_not_hello"));
    assert!(fails.iter().any(|e| e.detail["reason"] == "invalid_token"));
    assert!(fails.iter().any(|e| e.detail["reason"] == "platform_mismatch"));
    // no token ever reaches the audit log
    let raw = format!("{:?}", s.state.store.audit_entries(500));
    assert!(!raw.contains(&tok));
    assert!(!raw.contains("not-the-token"));
}

#[tokio::test]
async fn ws_hello_timeout() {
    let mut cfg = Config::for_tests();
    cfg.hello_timeout_ms = 150;
    let s = TestServer::start(cfg).await;
    let mut ws = Ws::connect(s.addr, &[]).await.unwrap();
    ws.expect_error("AUTH_REQUIRED").await;
    ws.expect_close(close_code::AUTH_REQUIRED).await;
    assert!(s
        .audit("ws_auth_fail")
        .iter()
        .any(|e| e.detail["reason"] == "hello_timeout"));
}

#[tokio::test]
async fn ws_hello_ok_echoes_id_limits_and_ping() {
    let s = TestServer::start(Config::for_tests()).await;
    let (dev, tok) = register(&s, "PC", "windows", "10.0.0.1").await;
    let mut ws = Ws::connect(s.addr, &[]).await.unwrap();
    let mut h = hello_host(&dev, &tok, "windows", "PC");
    h["id"] = json!("h-1");
    ws.send_json(&h).await;
    let ok = ws.expect("hello.ok").await;
    assert_eq!(ok["id"], "h-1");
    let p = &ok["payload"];
    assert_eq!(p["proto"], 1);
    assert_eq!(p["role"], "host");
    assert_eq!(p["device_id"], dev);
    assert_eq!(p["limits"]["max_control_bytes"], 65_536);
    assert_eq!(p["limits"]["max_frame_bytes"], 524_288);
    assert_eq!(p["limits"]["max_input_msg_per_sec"], 60);
    assert_eq!(p["limits"]["heartbeat_interval_ms"], 10_000);
    assert_eq!(p["limits"]["heartbeat_timeout_ms"], 30_000);
    assert_eq!(p["limits"]["invite_timeout_ms"], 30_000);

    // ping → pong echoes id and payload.echo
    ws.send_json(&json!({"type": "ping", "id": "p-7", "payload": {"echo": "abc"}}))
        .await;
    let pong = ws.expect("pong").await;
    assert_eq!(pong["id"], "p-7");
    assert_eq!(pong["payload"]["echo"], "abc");
    assert!(pong["payload"]["server_time"].as_u64().unwrap() >= T0);

    // unknown type → non-fatal UNSUPPORTED_TYPE
    ws.send_json(&json!({"type": "whatever", "id": "u-1", "payload": {}}))
        .await;
    let e = ws.expect_error("UNSUPPORTED_TYPE").await;
    assert_eq!(e["payload"]["ref"], "u-1");

    // second hello after auth → UNSUPPORTED_TYPE, connection stays alive
    ws.send_json(&h).await;
    ws.expect_error("UNSUPPORTED_TYPE").await;
    ws.send_json(&json!({"type": "ping", "id": "p-8", "payload": {}}))
        .await;
    ws.expect("pong").await;

    // audit ws_auth_ok + healthz online count
    assert_eq!(s.audit("ws_auth_ok").len(), 1);
    let r = http(s.addr, "GET", "/healthz", &[], None).await;
    assert_eq!(r.json()["devices_online"], 1);
}

#[tokio::test]
async fn ws_device_replaced_closes_old_connection() {
    let s = TestServer::start(Config::for_tests()).await;
    let (dev, tok) = register(&s, "PC", "windows", "10.0.0.1").await;

    let mut ws1 = Ws::connect(s.addr, &[]).await.unwrap();
    ws1.send_json(&hello_host(&dev, &tok, "windows", "PC")).await;
    ws1.expect("hello.ok").await;

    let mut ws2 = Ws::connect(s.addr, &[]).await.unwrap();
    ws2.send_json(&hello_host(&dev, &tok, "windows", "PC")).await;
    ws2.expect("hello.ok").await;

    ws1.expect_error("DEVICE_REPLACED").await;
    ws1.expect_close(close_code::DEVICE_REPLACED).await;

    // the new connection keeps working
    ws2.send_json(&json!({"type": "ping", "id": "p-1", "payload": {}}))
        .await;
    ws2.expect("pong").await;
}

#[tokio::test]
async fn ws_origin_rejected_before_upgrade() {
    let s = TestServer::start(Config::for_tests()).await;
    let err = Ws::connect(s.addr, &[("origin", "http://evil.example")])
        .await
        .err()
        .expect("handshake should fail");
    assert!(err.contains("403"), "unexpected handshake error: {err}");
    assert!(s
        .audit("forbidden_route")
        .iter()
        .any(|e| e.detail["scope"] == "ws"));

    // allowed origin (public_url) upgrades and reaches the WS auth layer
    let mut ws = Ws::connect(s.addr, &[("origin", "http://localhost:27183")])
        .await
        .unwrap();
    ws.send_json(&json!({"type": "ping", "id": "x", "payload": {}})).await;
    ws.expect_error("AUTH_REQUIRED").await;
}

#[tokio::test]
async fn ws_heartbeat_timeout_closes_4012() {
    let mut cfg = Config::for_tests();
    // The test client (tungstenite) auto-replies Pong to server Pings, so keep the
    // server's ping interval well above the timeout: a silent peer must time out.
    cfg.heartbeat_interval_ms = 60_000;
    cfg.heartbeat_timeout_ms = 300;
    let s = TestServer::start(cfg).await;
    let (dev, tok) = register(&s, "PC", "windows", "10.0.0.1").await;
    let mut ws = Ws::connect(s.addr, &[]).await.unwrap();
    ws.send_json(&hello_host(&dev, &tok, "windows", "PC")).await;
    ws.expect("hello.ok").await;
    ws.expect_error("HEARTBEAT_TIMEOUT").await;
    ws.expect_close(close_code::HEARTBEAT_TIMEOUT).await;

    // the device is eventually removed from the hub
    for _ in 0..50 {
        let r = http(s.addr, "GET", "/healthz", &[], None).await;
        if r.json()["devices_online"] == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("device still online after heartbeat timeout");
}

// ---------------------------------------------------------------------------
// WS: sessions, frames, input, mode/stream control
// ---------------------------------------------------------------------------

#[tokio::test]
async fn session_flow_forwards_frames_input_and_control() {
    let s = TestServer::start(Config::for_tests()).await;
    let p = paired(&s, "10.2.0.1").await;
    let mut host = ws_host(&s, &p).await;
    let mut ctrl = ws_ctrl(&s, &p).await;

    // pairings report the peers online
    let r = http(
        s.addr,
        "GET",
        "/api/v1/host/pairings",
        &[("authorization", &format!("Bearer {}", p.host_token))],
        None,
    )
    .await;
    assert_eq!(r.json()["controllers"][0]["online"], true);
    let r = http(
        s.addr,
        "GET",
        "/api/v1/controller/pairings",
        &[("authorization", &format!("Bearer {}", p.ctrl_token))],
        None,
    )
    .await;
    assert_eq!(r.json()["hosts"][0]["online"], true);

    let sid = open_session(&s, &p, &mut host, &mut ctrl).await;

    // binary frame host → controller, byte-for-byte identical
    let frame = build_frame(7, 1_800_000_000_123, 1280, 720, &[0xFF, 0xD8, 0x11, 0x22, 0x33, 0xFF, 0xD9]);
    host.send_bin(&frame).await;
    assert_eq!(ctrl.expect_bin().await, frame);

    // golden frame from the protocol spec
    host.send_bin(&rd_protocol::frame::GOLDEN_FRAME).await;
    assert_eq!(
        ctrl.expect_bin().await,
        rd_protocol::frame::GOLDEN_FRAME.to_vec()
    );

    // input controller → host (forwarded with session_id and relay ts)
    ctrl.send_json(&json!({
        "type": "input", "id": "in-1", "session_id": sid,
        "payload": {"action": {"kind": "pointer.click", "x": 0.5, "y": 0.25, "button": "left"}}
    }))
    .await;
    let inp = host.expect("input").await;
    assert_eq!(inp["id"], "in-1");
    assert_eq!(inp["session_id"], sid);
    assert_eq!(inp["payload"]["action"]["kind"], "pointer.click");
    assert_eq!(inp["payload"]["action"]["x"], 0.5);
    assert!(inp["ts"].as_i64().is_some());

    // invalid input action → INVALID_ACTION (non-fatal, not forwarded)
    ctrl.send_json(&json!({
        "type": "input", "id": "in-bad", "session_id": sid,
        "payload": {"action": {"kind": "hack"}}
    }))
    .await;
    let e = ctrl.expect_error("INVALID_ACTION").await;
    assert_eq!(e["payload"]["ref"], "in-bad");
    assert_eq!(e["payload"]["retryable"], false);

    // host error frame is forwarded to the controller
    host.send_json(&json!({
        "type": "error", "id": "e-1", "session_id": sid,
        "payload": {"code": "UNSUPPORTED_ACTION", "message": "no such key", "retryable": false, "ref": "in-1"}
    }))
    .await;
    let e = ctrl.expect("error").await;
    assert_eq!(e["payload"]["code"], "UNSUPPORTED_ACTION");
    assert_eq!(e["payload"]["ref"], "in-1");
    assert_eq!(e["session_id"], sid);

    // stream.configure forwarded
    ctrl.send_json(&json!({
        "type": "stream.configure", "id": "sc-1", "session_id": sid,
        "payload": {"fps": 15, "long_edge": 1280, "quality": 70}
    }))
    .await;
    let sc = host.expect("stream.configure").await;
    assert_eq!(sc["payload"]["fps"], 15);

    // host stream.state forwarded back
    host.send_json(&json!({
        "type": "stream.state", "id": "ss-1", "session_id": sid,
        "payload": {"actual_fps": 15, "frame_seq": 2, "dropped": 0, "adaptive": "none"}
    }))
    .await;
    let ss = ctrl.expect("stream.state").await;
    assert_eq!(ss["payload"]["actual_fps"], 15);

    // mode.get forwarded
    ctrl.send_json(&json!({"type": "mode.get", "id": "mg-1", "session_id": sid}))
        .await;
    let mg = host.expect("mode.get").await;
    assert_eq!(mg["id"], "mg-1");

    // host reports remote switching disabled → controller mode.set is refused
    host.send_json(&json!({
        "type": "mode.state", "id": "ms-1", "session_id": sid,
        "payload": {"mode": "nonroot", "active": "nonroot", "remote_switch_allowed": false, "available": ["nonroot"], "reason": null}
    }))
    .await;
    let ms = ctrl.expect("mode.state").await;
    assert_eq!(ms["payload"]["remote_switch_allowed"], false);

    ctrl.send_json(&json!({"type": "mode.set", "id": "mst-1", "session_id": sid, "payload": {"mode": "root"}}))
        .await;
    let e = ctrl.expect_error("FORBIDDEN").await;
    assert_eq!(e["payload"]["ref"], "mst-1");
    assert_eq!(e["payload"]["mode_state"]["mode"], "nonroot");
    assert!(s
        .audit("forbidden_route")
        .iter()
        .any(|x| x.detail["scope"] == "mode.set" && x.detail["reason"] == "remote_switch_disabled"));

    // host re-enables → mode.set forwarded
    host.send_json(&json!({
        "type": "mode.state", "id": "ms-2", "session_id": sid,
        "payload": {"mode": "nonroot", "active": "nonroot", "remote_switch_allowed": true, "available": ["root", "nonroot"]}
    }))
    .await;
    ctrl.expect("mode.state").await;
    ctrl.send_json(&json!({"type": "mode.set", "id": "mst-2", "session_id": sid, "payload": {"mode": "root"}}))
        .await;
    let fwd = host.expect("mode.set").await;
    assert_eq!(fwd["id"], "mst-2");
    assert_eq!(fwd["payload"]["mode"], "root");

    // second mode.set within 2 s → RATE_LIMITED
    ctrl.send_json(&json!({"type": "mode.set", "id": "mst-3", "session_id": sid, "payload": {"mode": "nonroot"}}))
        .await;
    let e = ctrl.expect_error("RATE_LIMITED").await;
    assert_eq!(e["payload"]["ref"], "mst-3");
    assert!(s.audit("rate_limit").iter().any(|x| x.detail["scope"] == "mode.set"));

    // controller closes → both sides get session.closed(user_closed)
    ctrl.send_json(&json!({"type": "session.close", "id": "cl-1", "session_id": sid}))
        .await;
    let c1 = ctrl.expect("session.closed").await;
    let c2 = host.expect("session.closed").await;
    assert_eq!(c1["session_id"], sid);
    assert_eq!(c1["payload"]["reason"], "user_closed");
    assert_eq!(c2["payload"]["reason"], "user_closed");

    // audit
    let opens = s.audit("session_open");
    assert_eq!(opens.len(), 1);
    let open = &opens[0];
    assert_eq!(open.detail["session_id"], sid);
    assert_eq!(open.detail["host_id"], p.host_id);
    assert_eq!(open.detail["controller_id"], p.ctrl_id);
    assert_eq!(open.detail["preset"], "balanced");
    assert!(s
        .audit("session_close")
        .iter()
        .any(|e| e.detail["reason"] == "user_closed" && e.detail["session_id"] == sid));
}

#[tokio::test]
async fn session_request_errors_unpaired_offline_busy() {
    let s = TestServer::start(Config::for_tests()).await;
    // two hosts + two controllers; only p1 paired with p1's controller
    let p1 = paired(&s, "10.3.0.1").await;
    let p2 = paired(&s, "10.3.0.2").await;

    // controller of p1 requests p2 (not paired with it) → FORBIDDEN, non-fatal
    let mut ctrl1 = ws_ctrl(&s, &p1).await;
    let mut host2 = ws_host(&s, &p2).await;
    ctrl1
        .send_json(&json!({
            "type": "session.request", "id": "sr-1",
            "payload": {"host_device_id": p2.host_id}
        }))
        .await;
    let e = ctrl1.expect_error("FORBIDDEN").await;
    assert_eq!(e["payload"]["ref"], "sr-1");
    assert!(s
        .audit("forbidden_route")
        .iter()
        .any(|x| x.detail["scope"] == "session.request" && x.detail["reason"] == "not_paired"));

    // request own host while it is offline → HOST_OFFLINE
    ctrl1
        .send_json(&json!({
            "type": "session.request", "id": "sr-2",
            "payload": {"host_device_id": p1.host_id}
        }))
        .await;
    let e = ctrl1.expect_error("HOST_OFFLINE").await;
    assert_eq!(e["payload"]["ref"], "sr-2");

    // bring host1 online, request → invite; then a second request while pending → SESSION_BUSY
    let mut host1 = ws_host(&s, &p1).await;
    ctrl1
        .send_json(&json!({
            "type": "session.request", "id": "sr-3",
            "payload": {"host_device_id": p1.host_id, "stream": {"preset": "low"}}
        }))
        .await;
    let invite = host1.expect("session.invite").await;
    assert_eq!(invite["payload"]["requested"]["preset"], "low");
    ctrl1
        .send_json(&json!({
            "type": "session.request", "id": "sr-4",
            "payload": {"host_device_id": p1.host_id}
        }))
        .await;
    let e = ctrl1.expect_error("SESSION_BUSY").await;
    assert_eq!(e["payload"]["ref"], "sr-4");

    // host rejects → both get session.closed(rejected, detail=user_denied)
    let sid = invite["session_id"].as_str().unwrap().to_string();
    host1
        .send_json(&json!({
            "type": "session.reject", "id": "rej-1", "session_id": sid,
            "payload": {"reason": "user_denied"}
        }))
        .await;
    let c = ctrl1.expect("session.closed").await;
    let h = host1.expect("session.closed").await;
    assert_eq!(c["payload"]["reason"], "rejected");
    assert_eq!(c["payload"]["detail"], "user_denied");
    assert_eq!(h["payload"]["reason"], "rejected");
    assert!(s
        .audit("session_close")
        .iter()
        .any(|e| e.detail["reason"] == "rejected" && e.detail["detail"] == "user_denied"));

    // host2 untouched
    host2.send_json(&json!({"type": "ping", "id": "p-1", "payload": {}})).await;
    host2.expect("pong").await;
}

#[tokio::test]
async fn session_invite_timeout_closes_both() {
    let mut cfg = Config::for_tests();
    cfg.invite_timeout_ms = 200;
    let s = TestServer::start(cfg).await;
    let p = paired(&s, "10.4.0.1").await;
    let mut host = ws_host(&s, &p).await;
    let mut ctrl = ws_ctrl(&s, &p).await;
    ctrl.send_json(&json!({
        "type": "session.request", "id": "sr-1",
        "payload": {"host_device_id": p.host_id}
    }))
    .await;
    let invite = host.expect("session.invite").await;
    let sid = invite["session_id"].as_str().unwrap().to_string();
    // no accept from host → both sides get session.closed(timeout)
    let c = ctrl.expect("session.closed").await;
    let h = host.expect("session.closed").await;
    assert_eq!(c["payload"]["reason"], "timeout");
    assert_eq!(c["payload"]["reason"], "timeout");
    assert_eq!(c["session_id"], sid);
    assert_eq!(h["session_id"], sid);
    assert!(s
        .audit("session_close")
        .iter()
        .any(|e| e.detail["reason"] == "timeout" && e.detail["session_id"] == sid));
}

#[tokio::test]
async fn session_non_member_and_role_violations() {
    let s = TestServer::start(Config::for_tests()).await;
    let p = paired(&s, "10.5.0.1").await;
    let mut host = ws_host(&s, &p).await;
    let mut ctrl = ws_ctrl(&s, &p).await;
    let sid = open_session(&s, &p, &mut host, &mut ctrl).await;

    // second controller (paired with the same host) is not a member of the session
    let (h2_id, h2_tok) = register(&s, "Host PC 2", "windows", "10.5.0.2").await;
    let _ = (h2_id, h2_tok);
    // pair a second controller with p.host using a fresh code
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &format!("Bearer {}", p.host_token))],
        None,
    )
    .await;
    // code creation is rate-limited (one per 5 s per host) → advance the mock clock
    s.advance(5_001);
    let r2 = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &format!("Bearer {}", p.host_token))],
        None,
    )
    .await;
    let r = if r.status == 201 { r } else { r2 };
    assert_eq!(r.status, 201, "{}", r.body);
    let code = r.json()["code"].as_str().unwrap().to_string();
    let r = claim(&s, &code, "10.5.0.3").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let cj = r.json();
    let ctrl2_id = cj["controller_id"].as_str().unwrap().to_string();
    let ctrl2_tok = cj["controller_token"].as_str().unwrap().to_string();
    let mut ctrl2 = Ws::connect(s.addr, &[]).await.unwrap();
    ctrl2
        .send_json(&hello_ctrl(&ctrl2_id, &ctrl2_tok, "web", "Test Controller"))
        .await;
    ctrl2.expect("hello.ok").await;

    // non-member sends input to the session → FORBIDDEN + close 4006
    ctrl2
        .send_json(&json!({
            "type": "input", "id": "in-x", "session_id": sid,
            "payload": {"action": {"kind": "pointer.move", "x": 0.1, "y": 0.1}}
        }))
        .await;
    ctrl2.expect_error("FORBIDDEN").await;
    ctrl2.expect_close(close_code::FORBIDDEN).await;
    assert!(s
        .audit("forbidden_route")
        .iter()
        .any(|x| x.detail["scope"] == "input" && x.detail["session_id"] == sid));

    // host sending input → FORBIDDEN (non-fatal)
    host.send_json(&json!({
        "type": "input", "id": "in-h", "session_id": sid,
        "payload": {"action": {"kind": "pointer.move", "x": 0.1, "y": 0.1}}
    }))
    .await;
    let e = host.expect_error("FORBIDDEN").await;
    assert_eq!(e["payload"]["ref"], "in-h");

    // controller sending a binary frame → FORBIDDEN + close 4006
    ctrl.send_bin(&build_frame(1, T0, 640, 360, &[0xFF, 0xD8, 0xFF, 0xD9])).await;
    ctrl.expect_error("FORBIDDEN").await;
    ctrl.expect_close(close_code::FORBIDDEN).await;
    assert!(s
        .audit("forbidden_route")
        .iter()
        .any(|x| x.detail["scope"] == "binary_frame"));

    // host is told the controller disconnected
    let closed = host.expect("session.closed").await;
    assert_eq!(closed["payload"]["reason"], "controller_disconnected");
    assert_eq!(closed["session_id"], sid);
}

#[tokio::test]
async fn frame_validation_errors() {
    let s = TestServer::start(Config::for_tests()).await;
    let p = paired(&s, "10.6.0.1").await;
    let mut host = ws_host(&s, &p).await;
    let mut ctrl = ws_ctrl(&s, &p).await;
    let sid = open_session(&s, &p, &mut host, &mut ctrl).await;

    // too short → INVALID_FRAME, non-fatal, not forwarded
    host.send_bin(&[0u8; 8]).await;
    let e = host.expect_error("INVALID_FRAME").await;
    // rd-protocol's ErrorCode::retryable() marks INVALID_FRAME retryable (PROTOCOL.md
    // error table); the single-frame error is non-fatal.
    assert_eq!(e["payload"]["retryable"], true);

    // wrong magic
    s.advance(1_001); // relay rate-limits invalid-frame error replies to 1/s
    let mut bad = build_frame(1, T0, 640, 360, &[0xFF, 0xD8, 0xFF, 0xD9]);
    bad[0] = b'X';
    host.send_bin(&bad).await;
    host.expect_error("INVALID_FRAME").await;

    // too large → FRAME_TOO_LARGE + close 4009
    s.advance(1_001);
    let mut huge = build_frame(2, T0, 640, 360, &[0xFF, 0xD8, 0xFF, 0xD9]);
    huge.resize(rd_protocol::frame::MAX_FRAME_BYTES + 1, 0);
    host.send_bin(&huge).await;
    host.expect_error("FRAME_TOO_LARGE").await;
    host.expect_close(close_code::FRAME_TOO_LARGE).await;

    // controller sees the host go away
    let closed = ctrl.expect("session.closed").await;
    assert_eq!(closed["payload"]["reason"], "host_disconnected");
    assert_eq!(closed["session_id"], sid);
    assert!(s
        .audit("session_close")
        .iter()
        .any(|e| e.detail["reason"] == "host_disconnected" && e.detail["session_id"] == sid));
    // the invalid frames were audited without payload bytes
    assert!(s.audit("invalid_frame").len() >= 2);
}

#[tokio::test]
async fn input_rate_limit_and_sustained_overflow_close() {
    let s = TestServer::start(Config::for_tests()).await;
    let p = paired(&s, "10.7.0.1").await;
    let mut host = ws_host(&s, &p).await;
    let mut ctrl = ws_ctrl(&s, &p).await;
    let sid = open_session(&s, &p, &mut host, &mut ctrl).await;

    let action = json!({"kind": "pointer.move", "x": 0.5, "y": 0.5});
    // burst of 121 inputs at t0: 120 allowed, 1 rejected with RATE_LIMITED
    for i in 0..120 {
        ctrl.send_json(&json!({
            "type": "input", "id": format!("b-{i}"), "session_id": sid,
            "payload": {"action": action}
        }))
        .await;
    }
    ctrl.send_json(&json!({
        "type": "input", "id": "b-over", "session_id": sid,
        "payload": {"action": action}
    }))
    .await;
    let e = ctrl.expect_error("RATE_LIMITED").await;
    assert_eq!(e["payload"]["ref"], "b-over");
    assert!(s
        .audit("rate_limit")
        .iter()
        .any(|x| x.detail["scope"] == "input" && x.detail["session_id"] == sid));

    // keep exceeding the bucket (1 input per 10 ms, bucket refills 0.6/step) until
    // the relay closes the connection after 5 s of continuous overflow
    let mut closed = false;
    for i in 0..800u32 {
        s.advance(10);
        let id = format!("s-{i}");
        let _ = ctrl
            .try_send_json(&json!({
                "type": "input", "id": id, "session_id": sid,
                "payload": {"action": action}
            }))
            .await;
        match ctrl.recv(10).await {
            Inbound::Closed(Some((code, _))) => {
                assert_eq!(code, close_code::RATE_LIMITED, "expected close 4004");
                closed = true;
                break;
            }
            Inbound::Closed(None) => panic!("closed without frame"),
            _ => {}
        }
    }
    assert!(closed, "controller was not closed after sustained input overflow");

    // host is notified (it first receives the inputs forwarded before the close)
    let closed_ev = loop {
        match host.recv(3000).await {
            Inbound::Json(v) if v["type"] == "session.closed" => break v,
            Inbound::Json(v) if v["type"] == "input" => continue,
            Inbound::Json(v) => panic!("unexpected frame while waiting for session.closed: {v}"),
            Inbound::Binary(_) => continue,
            Inbound::Closed(c) => panic!("host closed unexpectedly: {c:?}"),
            Inbound::Timeout => panic!("timed out waiting for session.closed"),
        }
    };
    assert_eq!(closed_ev["payload"]["reason"], "controller_disconnected");
    assert_eq!(closed_ev["session_id"], sid);
}

#[tokio::test]
async fn mode_set_and_stream_configure_validation() {
    let s = TestServer::start(Config::for_tests()).await;
    let p = paired(&s, "10.8.0.1").await;
    let mut host = ws_host(&s, &p).await;
    let mut ctrl = ws_ctrl(&s, &p).await;
    let sid = open_session(&s, &p, &mut host, &mut ctrl).await;

    // invalid mode value
    ctrl.send_json(&json!({"type": "mode.set", "id": "m-bad", "session_id": sid, "payload": {"mode": "sudo"}}))
        .await;
    let e = ctrl.expect_error("INVALID_REQUEST").await;
    assert_eq!(e["payload"]["ref"], "m-bad");

    // stream.configure validation failures → INVALID_REQUEST (PROTOCOL.md §9 v1.5 ranges)
    for (id, payload) in [
        ("sc-fps", json!({"fps": 241, "long_edge": 1280, "quality": 70})),
        ("sc-fps0", json!({"fps": 0, "long_edge": 1280, "quality": 70})),
        ("sc-edge", json!({"fps": 10, "long_edge": 100, "quality": 70})),
        ("sc-q", json!({"fps": 10, "long_edge": 1280, "quality": 90})),
        ("sc-preset", json!({"fps": 10, "long_edge": 1280, "quality": 70, "preset": "ultra"})),
        ("sc-type", json!({"fps": "fast", "long_edge": 1280, "quality": 70})),
        ("sc-br-hi", json!({"fps": 60, "long_edge": 1280, "quality": 70, "max_bitrate_kbps": 200_001})),
        ("sc-br-neg", json!({"fps": 60, "long_edge": 1280, "quality": 70, "max_bitrate_kbps": -1})),
        ("sc-br-type", json!({"fps": 60, "long_edge": 1280, "quality": 70, "max_bitrate_kbps": "12M"})),
    ] {
        ctrl.send_json(&json!({"type": "stream.configure", "id": id, "session_id": sid, "payload": payload}))
            .await;
        let e = ctrl.expect_error("INVALID_REQUEST").await;
        assert_eq!(e["payload"]["ref"], id);
    }

    // 5 stream.configure per second per session → 6th is RATE_LIMITED.
    // High-refresh fps (120/144/165) and the bitrate cap are forwarded verbatim.
    for (i, (fps, kbps)) in [(120, 8000), (144, 18_000), (165, 0), (60, 200_000), (240, 12_000)]
        .into_iter()
        .enumerate()
    {
        ctrl.send_json(&json!({
            "type": "stream.configure", "id": format!("sc-{i}"), "session_id": sid,
            "payload": {"fps": fps, "long_edge": 1280, "quality": 65, "max_bitrate_kbps": kbps}
        }))
        .await;
        let fwd = host.expect("stream.configure").await;
        assert_eq!(fwd["payload"]["fps"], fps);
        assert_eq!(fwd["payload"]["max_bitrate_kbps"], kbps);
    }
    ctrl.send_json(&json!({
        "type": "stream.configure", "id": "sc-over", "session_id": sid,
        "payload": {"fps": 60, "long_edge": 1280, "quality": 65, "max_bitrate_kbps": 12000}
    }))
    .await;
    let e = ctrl.expect_error("RATE_LIMITED").await;
    assert_eq!(e["payload"]["ref"], "sc-over");
    assert!(s
        .audit("rate_limit")
        .iter()
        .any(|x| x.detail["scope"] == "stream.configure"));

    // mode.get / stream.configure from the host are FORBIDDEN (non-fatal)
    host.send_json(&json!({"type": "mode.get", "id": "mg-h", "session_id": sid}))
        .await;
    host.expect_error("FORBIDDEN").await;

    // controller sending mode.state / stream.state → FORBIDDEN (non-fatal)
    ctrl.send_json(&json!({
        "type": "mode.state", "id": "ms-c", "session_id": sid,
        "payload": {"mode": "nonroot", "active": "nonroot", "remote_switch_allowed": true}
    }))
    .await;
    ctrl.expect_error("FORBIDDEN").await;

    // host closes with backend_lost → both get session.closed(backend_lost)
    host.send_json(&json!({"type": "session.close", "id": "cl-h", "session_id": sid, "payload": {"reason": "backend_lost"}}))
        .await;
    let c = ctrl.expect("session.closed").await;
    let h = host.expect("session.closed").await;
    assert_eq!(c["payload"]["reason"], "backend_lost");
    assert_eq!(h["payload"]["reason"], "backend_lost");

    // controller is not allowed to use backend_lost
    let sid2 = open_session(&s, &p, &mut host, &mut ctrl).await;
    ctrl.send_json(&json!({"type": "session.close", "id": "cl-c", "session_id": sid2, "payload": {"reason": "backend_lost"}}))
        .await;
    ctrl.expect_error("INVALID_REQUEST").await;
}

#[tokio::test]
async fn unpair_closes_active_session() {
    let s = TestServer::start(Config::for_tests()).await;
    let p = paired(&s, "10.10.0.1").await;
    let mut host = ws_host(&s, &p).await;
    let mut ctrl = ws_ctrl(&s, &p).await;
    let sid = open_session(&s, &p, &mut host, &mut ctrl).await;

    let r = http(
        s.addr,
        "DELETE",
        &format!("/api/v1/host/pairings/{}", p.ctrl_id),
        &[("authorization", &format!("Bearer {}", p.host_token))],
        None,
    )
    .await;
    assert_eq!(r.status, 204);
    let c = ctrl.expect("session.closed").await;
    let h = host.expect("session.closed").await;
    assert_eq!(c["payload"]["reason"], "rejected");
    assert_eq!(c["payload"]["detail"], "unpaired");
    assert_eq!(h["payload"]["reason"], "rejected");
    assert_eq!(c["session_id"], sid);
    assert!(s
        .audit("session_close")
        .iter()
        .any(|e| e.detail["reason"] == "rejected" && e.detail["detail"] == "unpaired"));
}

#[tokio::test]
async fn host_disconnect_notifies_controller_and_cleans_up() {
    let s = TestServer::start(Config::for_tests()).await;
    let p = paired(&s, "10.11.0.1").await;
    let mut host = ws_host(&s, &p).await;
    let mut ctrl = ws_ctrl(&s, &p).await;
    let sid = open_session(&s, &p, &mut host, &mut ctrl).await;

    drop(host);
    let closed = ctrl.expect("session.closed").await;
    assert_eq!(closed["payload"]["reason"], "host_disconnected");
    assert_eq!(closed["session_id"], sid);
    assert!(s
        .audit("session_close")
        .iter()
        .any(|e| e.detail["reason"] == "host_disconnected" && e.detail["session_id"] == sid));

    // host back online, controller can open a fresh session
    let mut host = ws_host(&s, &p).await;
    let sid2 = open_session(&s, &p, &mut host, &mut ctrl).await;
    assert_ne!(sid2, sid);
}

// ---------------------------------------------------------------------------
// Process-level: graceful shutdown and startup failures
// ---------------------------------------------------------------------------

#[tokio::test]
async fn graceful_shutdown_closes_sessions_and_audits() {
    let s = TestServer::start(Config::for_tests()).await;
    let p = paired(&s, "10.12.0.1").await;
    let mut host = ws_host(&s, &p).await;
    let mut ctrl = ws_ctrl(&s, &p).await;
    let sid = open_session(&s, &p, &mut host, &mut ctrl).await;

    s.state.shutdown();
    let c = ctrl.expect("session.closed").await;
    let h = host.expect("session.closed").await;
    assert_eq!(c["payload"]["reason"], "relay_shutdown");
    assert_eq!(h["payload"]["reason"], "relay_shutdown");
    ctrl.expect_error("SHUTDOWN").await;
    host.expect_error("SHUTDOWN").await;
    ctrl.expect_close(close_code::SHUTDOWN).await;
    host.expect_close(close_code::SHUTDOWN).await;

    let closes = s.audit("session_close");
    assert!(closes
        .iter()
        .any(|e| e.detail["reason"] == "relay_shutdown" && e.detail["session_id"] == sid));
}

#[test]
fn binary_exits_nonzero_on_port_conflict_and_bad_db() {
    let exe = env!("CARGO_BIN_EXE_relay");
    // Occupy a port, then start the relay on it.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind probe port");
    let port = listener.local_addr().unwrap().port();
    let db = std::env::temp_dir().join(format!("relay-conflict-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&db);
    let out = std::process::Command::new(exe)
        .env("RELAY_BIND", "127.0.0.1")
        .env("RELAY_PORT", port.to_string())
        .env("RELAY_DB_PATH", &db)
        .env("RELAY_LOG_LEVEL", "error")
        .output()
        .expect("spawn relay");
    drop(listener);
    assert!(!out.status.success(), "expected non-zero exit on port conflict");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cannot bind"),
        "stderr missing bind error: {stderr}"
    );
    let _ = std::fs::remove_file(&db);

    // Unwritable / invalid DB path → non-zero exit with a clear message.
    let bad_dir = std::env::temp_dir().join(format!("relay-nodb-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&bad_dir);
    std::fs::create_dir_all(&bad_dir).unwrap();
    // A directory cannot be opened as a SQLite database file.
    let out = std::process::Command::new(exe)
        .env("RELAY_BIND", "127.0.0.1")
        .env("RELAY_PORT", "0")
        .env("RELAY_DB_PATH", &bad_dir)
        .env("RELAY_LOG_LEVEL", "error")
        .output()
        .expect("spawn relay");
    let _ = std::fs::remove_dir_all(&bad_dir);
    assert!(!out.status.success(), "expected non-zero exit on bad db path");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cannot open database"),
        "stderr missing db error: {stderr}"
    );
}

// ---------------------------------------------------------------------------
// WS: transport hard limit (> 1 MiB) and quiet sustained rate-limit close
// ---------------------------------------------------------------------------

/// Messages above the 1 MiB transport limit must be rejected by the relay itself
/// (after the WS library has read the message in full), so the peer receives a
/// graceful close 1009 instead of a TCP reset. The oversize message is never
/// parsed, audited as a frame, or forwarded.
#[tokio::test]
async fn oversize_ws_message_closes_1009_gracefully() {
    let s = TestServer::start(Config::for_tests()).await;

    // binary > 1 MiB from a host
    let p = paired(&s, "10.9.0.1").await;
    let mut host = ws_host(&s, &p).await;
    let mut big = build_frame(1, T0, 1280, 720, &[0xFF, 0xD8, 0xFF, 0xD9]);
    big.resize(1024 * 1024 + 1, 0);
    host.send_bin(&big).await;
    let reason = host.expect_close(close_code::MESSAGE_TOO_BIG).await;
    assert_eq!(reason, "MESSAGE_TOO_BIG");
    assert!(
        !s.audit("invalid_frame").iter().any(|e| e.detail["error"]
            .as_str()
            .map(|x| x.contains("too large") || x.contains("exceeds"))
            .unwrap_or(false)),
        "oversize transport message must not be parsed as a frame"
    );

    // text > 1 MiB from a second host (never parsed as a control message)
    let (dev2, tok2) = register(&s, "Host Big Text", "windows", "10.9.0.2").await;
    let mut host2 = Ws::connect(s.addr, &[]).await.unwrap();
    host2
        .send_json(&hello_host(&dev2, &tok2, "windows", "Host Big Text"))
        .await;
    host2.expect("hello.ok").await;
    let huge_text = "x".repeat(1024 * 1024 + 1);
    host2.send_text(&huge_text).await;
    let reason = host2.expect_close(close_code::MESSAGE_TOO_BIG).await;
    assert_eq!(reason, "MESSAGE_TOO_BIG");
}

/// Exactly 1 MiB is still inside the transport limit; the relay parses it as a
/// frame and answers FRAME_TOO_LARGE + close 4009 (protocol boundary).
#[tokio::test]
async fn one_mib_exact_binary_is_frame_too_large_4009() {
    let s = TestServer::start(Config::for_tests()).await;
    let p = paired(&s, "10.9.1.1").await;
    let mut host = ws_host(&s, &p).await;
    let mut exact = build_frame(1, T0, 1280, 720, &[0xFF, 0xD8, 0xFF, 0xD9]);
    exact.resize(1024 * 1024, 0);
    host.send_bin(&exact).await;
    host.expect_error("FRAME_TOO_LARGE").await;
    host.expect_close(close_code::FRAME_TOO_LARGE).await;
}

/// Sustained input overflow closes the connection with 4004 even when the client
/// stops sending after crossing the 5 s mark (the relay's timer fires on its own).
#[tokio::test]
async fn sustained_input_rate_limit_closes_quiet_controller_after_5s() {
    let s = TestServer::start(Config::for_tests()).await;
    let p = paired(&s, "10.9.2.1").await;
    let mut host = ws_host(&s, &p).await;
    let mut ctrl = ws_ctrl(&s, &p).await;
    let sid = open_session(&s, &p, &mut host, &mut ctrl).await;
    let action = json!({"kind": "pointer.move", "x": 0.5, "y": 0.5});
    let input = |i: u32| {
        json!({"type": "input", "id": format!("q-{i}"), "session_id": sid, "payload": {"action": action}})
    };

    // Read the expected RATE_LIMITED error frames. Because the mock clock is
    // fixed while we do this, receiving them is a deterministic barrier: it
    // proves the relay has processed every message sent before the next
    // virtual-clock advance (no timing sleep needed, and no flake on slow CI).
    async fn drain_rate_errors(ctrl: &mut Ws, count: usize) {
        for _ in 0..count {
            loop {
                match ctrl.recv(2000).await {
                    Inbound::Json(v)
                        if v["type"] == "error"
                            && v["payload"]["code"] == "RATE_LIMITED" =>
                    {
                        break
                    }
                    Inbound::Json(v) => panic!("unexpected error frame: {v}"),
                    Inbound::Binary(_) => continue,
                    Inbound::Closed(c) => panic!("closed while draining errors: {c:?}"),
                    Inbound::Timeout => panic!("timed out waiting for RATE_LIMITED"),
                }
            }
        }
    }

    // Exhaust the burst (120 tokens) and one over-limit message at T0.
    for i in 0..121u32 {
        ctrl.send_json(&input(i)).await;
    }
    drain_rate_errors(&mut ctrl, 1).await;
    // Keep overflowing at 100 msg/s (bucket refills 60/s): 20 inputs per
    // 200 ms of virtual time, 8 of them over the limit each cycle.
    let mut n = 121u32;
    for _ in 0..24 {
        s.advance(200);
        for _ in 0..20 {
            ctrl.send_json(&input(n)).await;
            n += 1;
        }
        drain_rate_errors(&mut ctrl, 8).await;
    }
    // Stop sending, then jump just past the 5 s mark. The bucket is empty and
    // the relay is already armed for the T0+5 s deadline, so it must close
    // with 4004 even though no further input arrives.
    s.advance(250);

    let mut closed = false;
    loop {
        match ctrl.recv(2000).await {
            Inbound::Json(v) if v["type"] == "error" && v["payload"]["code"] == "RATE_LIMITED" => {
                continue
            }
            Inbound::Json(v) => panic!("unexpected frame while waiting for close: {v}"),
            Inbound::Binary(_) => continue,
            Inbound::Closed(Some((code, _))) => {
                assert_eq!(code, close_code::RATE_LIMITED, "expected close 4004");
                closed = true;
                break;
            }
            Inbound::Closed(None) => panic!("closed without a close frame"),
            Inbound::Timeout => break,
        }
    }
    assert!(
        closed,
        "quiet controller over the sustained input limit must be closed with 4004"
    );
    assert!(s
        .audit("rate_limit")
        .iter()
        .any(|x| x.detail["scope"] == "input"
            && x.detail["sustained"] == true
            && x.detail["session_id"] == sid));
}

/// If the token bucket has refilled to full by the time the 5 s timer fires, the
/// over-limit period ends and the connection stays open.
#[tokio::test]
async fn sustained_input_rate_limit_resets_when_bucket_refills() {
    let s = TestServer::start(Config::for_tests()).await;
    let p = paired(&s, "10.9.3.1").await;
    let mut host = ws_host(&s, &p).await;
    let mut ctrl = ws_ctrl(&s, &p).await;
    let sid = open_session(&s, &p, &mut host, &mut ctrl).await;
    let action = json!({"kind": "pointer.move", "x": 0.5, "y": 0.5});
    for i in 0..121u32 {
        ctrl.send_json(&json!({
            "type": "input", "id": format!("r-{i}"), "session_id": sid,
            "payload": {"action": action}
        }))
        .await;
    }
    // The 121st message is over the limit; the bucket is empty at T0.
    loop {
        match ctrl.recv(1000).await {
            Inbound::Json(v) if v["payload"]["code"] == "RATE_LIMITED" => break,
            Inbound::Json(v) => panic!("unexpected frame: {v}"),
            Inbound::Closed(c) => panic!("closed unexpectedly: {c:?}"),
            Inbound::Binary(_) => continue,
            Inbound::Timeout => panic!("expected RATE_LIMITED"),
        }
    }
    // Jump past the 5 s mark: the bucket has refilled to full → no close.
    s.advance(5_100);
    tokio::time::sleep(Duration::from_millis(150)).await;
    // The connection is still alive: a ping is answered with pong.
    ctrl.send_json(&json!({"type": "ping", "id": "p-after"}))
        .await;
    loop {
        match ctrl.recv(1000).await {
            Inbound::Json(v) if v["type"] == "pong" => break,
            Inbound::Json(v) if v["type"] == "input" => continue,
            Inbound::Json(v) => panic!("unexpected frame after refill: {v}"),
            Inbound::Binary(_) => continue,
            Inbound::Closed(c) => panic!("connection closed after bucket refilled: {c:?}"),
            Inbound::Timeout => panic!("timed out waiting for pong"),
        }
    }
    let _ = sid;
}

#[tokio::test]
async fn android_tv_controller_platform_is_accepted_and_can_say_hello() {
    let s = TestServer::start(Config::for_tests()).await;
    let (host_id, host_token) = register(&s, "Living Room PC", "windows", "10.9.4.1").await;
    let auth = format!("Bearer {host_token}");
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let code = r.json()["code"].as_str().unwrap().to_string();
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/claim",
        &[("x-forwarded-for", "10.9.4.2")],
        Some(&json!({
            "code": code,
            "controller": {"name": "客厅电视", "platform": "android_tv"}
        })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let j = r.json();
    assert!(s
        .audit("pair_code_claim_ok")
        .iter()
        .any(|e| e.detail["controller_platform"] == "android_tv"));
    let cid = j["controller_id"].as_str().unwrap().to_string();
    let ctok = j["controller_token"].as_str().unwrap().to_string();

    let mut ws = Ws::connect(s.addr, &[]).await.unwrap();
    ws.send_json(&hello_ctrl(&cid, &ctok, "android_tv", "客厅电视"))
        .await;
    let ok = ws.expect("hello.ok").await;
    assert_eq!(ok["payload"]["role"], "controller");
    assert!(s
        .audit("ws_auth_ok")
        .iter()
        .any(|e| e.detail["platform"] == "android_tv"));

    // The stored platform must match the registered one.
    let mut bad = Ws::connect(s.addr, &[]).await.unwrap();
    bad.send_json(&hello_ctrl(&cid, &ctok, "android", "客厅电视"))
        .await;
    let err = bad.expect_error("AUTH_FAILED").await;
    assert_eq!(err["payload"]["code"], "AUTH_FAILED");
    let _ = host_id;
}

// ---------------------------------------------------------------------------
// Relay accounts: register / login / me / logout and gating
// ---------------------------------------------------------------------------

fn account_cfg() -> Config {
    Config {
        require_account: true,
        ..Config::for_tests()
    }
}

async fn account_register(s: &TestServer, username: &str, password: &str) -> HttpResp {
    http(
        s.addr,
        "POST",
        "/api/v1/auth/register",
        &[("x-forwarded-for", "10.20.0.1")],
        Some(&json!({"username": username, "password": password})),
    )
    .await
}

async fn account_login(s: &TestServer, username: &str, password: &str) -> HttpResp {
    http(
        s.addr,
        "POST",
        "/api/v1/auth/login",
        &[("x-forwarded-for", "10.20.0.1")],
        Some(&json!({"username": username, "password": password})),
    )
    .await
}

async fn new_account(s: &TestServer, username: &str) -> (String, String) {
    let r = account_register(s, username, "correct-horse-9").await;
    assert_eq!(r.status, 201, "register account failed: {}", r.body);
    let j = r.json();
    (
        j["user_id"].as_str().unwrap().to_string(),
        j["user_token"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn account_register_login_me_logout_flow() {
    let s = TestServer::start(account_cfg()).await;

    let r = account_register(&s, "  Alice_01 ", "correct-horse-9").await;
    assert_eq!(r.status, 201, "{}", r.body);
    let j = r.json();
    assert_eq!(j["username"], "alice_01", "username is normalized");
    assert_eq!(j["proto"], 1);
    let user_id = j["user_id"].as_str().unwrap().to_string();
    let token = j["user_token"].as_str().unwrap().to_string();
    assert!(user_id.starts_with("usr_"), "{user_id}");
    assert!(token.starts_with("rdu_"), "{token}");
    assert_eq!(
        j["expires_at"].as_u64().unwrap(),
        T0 + 30 * 86_400_000,
        "default session TTL is 30 days"
    );
    assert_eq!(s.audit("user_register").len(), 1);
    assert!(s.audit("user_register")[0].detail["username"] == "alice_01");

    // Duplicate username (case-insensitive) → 409.
    let dup = account_register(&s, "ALICE_01", "another-pass-1").await;
    assert_eq!(dup.status, 409, "{}", dup.body);
    assert_eq!(dup.json()["error"]["code"], "INVALID_REQUEST");

    // Validation failures → 400, no account created.
    for (u, p) in [
        ("ab", "correct-horse-9"),
        ("1_ok_name", "short"),
        ("bad name", "correct-horse-9"),
        ("bob", "has\ncontrol-char"),
    ] {
        let bad = account_register(&s, u, p).await;
        assert_eq!(bad.status, 400, "username {u:?} password {p:?}: {}", bad.body);
        assert_eq!(bad.json()["error"]["code"], "INVALID_REQUEST");
    }

    // me with the account session token.
    let auth = format!("Bearer {token}");
    let me = http(s.addr, "GET", "/api/v1/auth/me", &[("authorization", &auth)], None).await;
    assert_eq!(me.status, 200, "{}", me.body);
    assert_eq!(me.json()["user_id"], user_id);
    assert_eq!(me.json()["username"], "alice_01");
    // Device tokens are not account sessions.
    let wrong_kind = http(
        s.addr,
        "GET",
        "/api/v1/auth/me",
        &[("authorization", "Bearer rdt_not_a_real_token")],
        None,
    )
    .await;
    assert_eq!(wrong_kind.status, 401);
    assert_eq!(wrong_kind.json()["error"]["code"], "AUTH_FAILED");
    let missing = http(s.addr, "GET", "/api/v1/auth/me", &[], None).await;
    assert_eq!(missing.status, 401);
    assert_eq!(missing.json()["error"]["code"], "AUTH_REQUIRED");

    // Wrong password and unknown user both → 401 AUTH_FAILED with the same message.
    let bad_pw = account_login(&s, "alice_01", "wrong-password").await;
    assert_eq!(bad_pw.status, 401);
    let unknown = account_login(&s, "nobody_here", "wrong-password").await;
    assert_eq!(unknown.status, 401);
    assert_eq!(
        bad_pw.json()["error"]["message"], unknown.json()["error"]["message"],
        "must not reveal whether the username exists"
    );
    assert_eq!(s.audit("login_fail").len(), 2);

    // Login with the right password issues a fresh session.
    let ok = account_login(&s, "ALICE_01", "correct-horse-9").await;
    assert_eq!(ok.status, 200, "{}", ok.body);
    let j = ok.json();
    assert_eq!(j["user_id"], user_id);
    let token2 = j["user_token"].as_str().unwrap().to_string();
    assert!(token2.starts_with("rdu_") && token2 != token);
    assert_eq!(s.audit("login").len(), 1);

    // Logout revokes only the presented session.
    let auth2 = format!("Bearer {token2}");
    let out = http(s.addr, "POST", "/api/v1/auth/logout", &[("authorization", &auth2)], None).await;
    assert_eq!(out.status, 200, "{}", out.body);
    assert_eq!(out.json()["ok"], true);
    let me2 = http(s.addr, "GET", "/api/v1/auth/me", &[("authorization", &auth2)], None).await;
    assert_eq!(me2.status, 401);
    assert_eq!(me2.json()["error"]["code"], "AUTH_FAILED");
    let me1 = http(s.addr, "GET", "/api/v1/auth/me", &[("authorization", &auth)], None).await;
    assert_eq!(me1.status, 200, "first session still valid");
    assert_eq!(s.audit("logout").len(), 1);

    // A token with no session behind it → 401.
    let forged = http(
        s.addr,
        "GET",
        "/api/v1/auth/me",
        &[("authorization", "Bearer rdu_forged_token_value")],
        None,
    )
    .await;
    assert_eq!(forged.status, 401);
}

#[tokio::test]
async fn account_required_gates_register_and_claim() {
    let s = TestServer::start(account_cfg()).await;

    // Registration requires an account session.
    let anon = http(
        s.addr,
        "POST",
        "/api/v1/devices/register",
        &[("x-forwarded-for", "10.20.0.2")],
        Some(&json!({"name": "Anon PC", "platform": "windows", "client_version": "0.1.0"})),
    )
    .await;
    assert_eq!(anon.status, 401, "{}", anon.body);
    assert_eq!(anon.json()["error"]["code"], "AUTH_REQUIRED");

    let (user_a, token_a) = new_account(&s, "alice_01").await;
    let (user_b, token_b) = new_account(&s, "bob_02").await;
    let auth_a = format!("Bearer {token_a}");
    let auth_b = format!("Bearer {token_b}");

    // A device token is not an account session.
    let legacy_auth = "Bearer rdt_device_token_not_an_account".to_string();
    let r = http(
        s.addr,
        "POST",
        "/api/v1/devices/register",
        &[("authorization", &legacy_auth), ("x-forwarded-for", "10.20.0.3")],
        Some(&json!({"name": "Confused PC", "platform": "windows", "client_version": "0.1.0"})),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "AUTH_FAILED");

    // Registering with the account binds ownership and records it in the audit log.
    let r = http(
        s.addr,
        "POST",
        "/api/v1/devices/register",
        &[("authorization", &auth_a), ("x-forwarded-for", "10.20.0.2")],
        Some(&json!({"name": "Alice PC", "platform": "windows", "client_version": "0.1.0"})),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let host_a_id = r.json()["device_id"].as_str().unwrap().to_string();
    let host_token = r.json()["device_token"].as_str().unwrap().to_string();
    let host_auth = format!("Bearer {host_token}");
    assert!(s
        .audit("register")
        .iter()
        .any(|e| e.detail["user_id"] == user_a.as_str()));

    // Pairing code is created by the host as usual.
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &host_auth), ("x-forwarded-for", "10.20.0.2")],
        None,
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let code = r.json()["code"].as_str().unwrap().to_string();

    // Claim without an account → 401 AUTH_REQUIRED.
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/claim",
        &[("x-forwarded-for", "10.20.0.4")],
        Some(&json!({"code": code, "controller": {"name": "Anon Phone", "platform": "ios"}})),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "AUTH_REQUIRED");

    // Another account cannot claim a host owned by someone else.
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/claim",
        &[("authorization", &auth_b), ("x-forwarded-for", "10.20.0.4")],
        Some(&json!({"code": code, "controller": {"name": "Bob Phone", "platform": "ios"}})),
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "PAIR_CODE_INVALID");

    // The owner can still claim it afterwards (attempts were not exhausted).
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/claim",
        &[("authorization", &auth_a), ("x-forwarded-for", "10.20.0.4")],
        Some(&json!({"code": code, "controller": {"name": "Alice Phone", "platform": "ios"}})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let j = r.json();
    assert_eq!(j["host"]["device_id"], host_a_id);
    let ctrl_token = j["controller_token"].as_str().unwrap().to_string();
    let ctrl_auth = format!("Bearer {ctrl_token}");

    // Pairings are listed for the owning account.
    let r = http(
        s.addr,
        "GET",
        "/api/v1/controller/pairings",
        &[("authorization", &ctrl_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["hosts"].as_array().unwrap().len(), 1);
    assert!(s
        .audit("pair_code_claim_ok")
        .iter()
        .any(|e| e.detail["user_id"] == user_a.as_str()));

    let _ = user_b;
}

#[tokio::test]
async fn account_signup_code_and_registration_toggle() {
    let cfg = Config {
        require_account: true,
        signup_code: Some("LETMEIN-2026".to_string()),
        ..Config::for_tests()
    };
    let s = TestServer::start(cfg).await;

    let body = |code: Option<&str>| {
        let mut v = json!({"username": "carol_03", "password": "correct-horse-9"});
        if let Some(c) = code {
            v["signup_code"] = json!(c);
        }
        v
    };
    let r = http(
        s.addr,
        "POST",
        "/api/v1/auth/register",
        &[("x-forwarded-for", "10.20.0.5")],
        Some(&body(None)),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "FORBIDDEN");
    let r = http(
        s.addr,
        "POST",
        "/api/v1/auth/register",
        &[("x-forwarded-for", "10.20.0.5")],
        Some(&body(Some("wrong-code"))),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(s.audit("user_register_fail").len(), 2);
    let r = http(
        s.addr,
        "POST",
        "/api/v1/auth/register",
        &[("x-forwarded-for", "10.20.0.5")],
        Some(&body(Some("LETMEIN-2026"))),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);

    // Registration can be switched off entirely.
    let closed = TestServer::start(Config {
        require_account: true,
        allow_registration: false,
        ..Config::for_tests()
    })
    .await;
    let r = account_register(&closed, "dave_04", "correct-horse-9").await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert!(r.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("registration is disabled"));
}

#[tokio::test]
async fn account_host_limit_session_expiry_and_auth_rate_limit() {
    let cfg = Config {
        require_account: true,
        max_hosts_per_user: 2,
        session_ttl_days: 1,
        auth_per_min: 4,
        ..Config::for_tests()
    };
    let s = TestServer::start(cfg).await;
    let (user_id, token) = new_account(&s, "erin_05").await;
    let auth = format!("Bearer {token}");
    let reg = |name: &'static str| {
        let addr = s.addr;
        let auth = auth.clone();
        async move {
            http(
                addr,
                "POST",
                "/api/v1/devices/register",
                &[("authorization", &auth), ("x-forwarded-for", "10.20.0.6")],
                Some(&json!({"name": name, "platform": "windows", "client_version": "0.1.0"})),
            )
            .await
        }
    };
    assert_eq!(reg("PC one").await.status, 201);
    assert_eq!(reg("PC two").await.status, 201);
    let third = reg("PC three").await;
    assert_eq!(third.status, 403, "{}", third.body);
    assert!(third.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("host limit reached"));
    assert_eq!(
        s.state.store.count_hosts_for_user(&user_id),
        2,
        "only the first two hosts are bound to the account"
    );

    // Sessions expire after session_ttl_days.
    let me = http(s.addr, "GET", "/api/v1/auth/me", &[("authorization", &auth)], None).await;
    assert_eq!(me.status, 200);
    s.advance(86_400_000 + 1);
    let me = http(s.addr, "GET", "/api/v1/auth/me", &[("authorization", &auth)], None).await;
    assert_eq!(me.status, 401, "expired session: {}", me.body);
    assert_eq!(me.json()["error"]["code"], "AUTH_FAILED");

    // The per-IP auth limiter (auth_per_min = 4) is enforced.
    let r = http(
        s.addr,
        "POST",
        "/api/v1/auth/login",
        &[("x-forwarded-for", "10.20.0.9")],
        Some(&json!({"username": "erin_05", "password": "wrong-password"})),
    )
    .await;
    assert_eq!(r.status, 401);
    let r = http(
        s.addr,
        "POST",
        "/api/v1/auth/login",
        &[("x-forwarded-for", "10.20.0.9")],
        Some(&json!({"username": "erin_05", "password": "wrong-password"})),
    )
    .await;
    assert_eq!(r.status, 401);
    let r = http(
        s.addr,
        "POST",
        "/api/v1/auth/login",
        &[("x-forwarded-for", "10.20.0.9")],
        Some(&json!({"username": "erin_05", "password": "correct-horse-9"})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    // auth_per_min = 4: this was the 3rd request; the 4th is still allowed.
    let r = http(
        s.addr,
        "POST",
        "/api/v1/auth/login",
        &[("x-forwarded-for", "10.20.0.9")],
        Some(&json!({"username": "erin_05", "password": "correct-horse-9"})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = http(
        s.addr,
        "POST",
        "/api/v1/auth/login",
        &[("x-forwarded-for", "10.20.0.9")],
        Some(&json!({"username": "erin_05", "password": "correct-horse-9"})),
    )
    .await;
    assert_eq!(r.status, 429, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "RATE_LIMITED");
}

#[tokio::test]
async fn optional_accounts_bind_ownership_when_presented() {
    // require_account = false (default for_tests): anonymous flows still work,
    // but a presented account session binds ownership and is enforced.
    let s = TestServer::start(Config::for_tests()).await;
    let (user_a, token_a) = new_account(&s, "frank_06").await;
    let auth_a = format!("Bearer {token_a}");
    let r = http(
        s.addr,
        "POST",
        "/api/v1/devices/register",
        &[("authorization", &auth_a), ("x-forwarded-for", "10.20.0.7")],
        Some(&json!({"name": "Frank PC", "platform": "windows", "client_version": "0.1.0"})),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let host_token = r.json()["device_token"].as_str().unwrap().to_string();
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &format!("Bearer {host_token}"))],
        None,
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let code = r.json()["code"].as_str().unwrap().to_string();

    // Anonymous claim of an owned host is refused; the owner can claim.
    let r = claim(&s, &code, "10.20.0.8").await;
    assert_eq!(r.status, 400, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "PAIR_CODE_INVALID");
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/claim",
        &[("authorization", &auth_a), ("x-forwarded-for", "10.20.0.8")],
        Some(&json!({"code": code, "controller": {"name": "Frank Phone", "platform": "android"}})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["host"]["name"], "Frank PC");
    assert!(s
        .audit("pair_code_claim_ok")
        .iter()
        .any(|e| e.detail["user_id"] == user_a.as_str()));
}

// ---------------------------------------------------------------------------
// P2P signalling (PROTOCOL.md §10, v1.5)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn p2p_signalling_forwarded_and_guarded() {
    let s = TestServer::start(Config::for_tests()).await;
    let p = paired(&s, "10.9.0.1").await;
    let p2 = paired(&s, "10.9.0.2").await;
    let mut host = ws_host(&s, &p).await;
    let mut ctrl = ws_ctrl(&s, &p).await;
    let sid = open_session(&s, &p, &mut host, &mut ctrl).await;

    // controller → host: p2p.offer, SDP body forwarded verbatim (~7 KB, above the
    // old 8 KB intuition but below the 64 KiB control limit).
    let sdp = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n".repeat(200);
    assert!(sdp.len() > 4096 && sdp.len() < 65_536, "sdp len {}", sdp.len());
    ctrl.send_json(&json!({
        "type": "p2p.offer", "id": "po-1", "session_id": sid,
        "payload": {"session_id": sid, "sdp": {"type": "offer", "sdp": sdp}}
    }))
    .await;
    let offer = host.expect("p2p.offer").await;
    assert_eq!(offer["id"], "po-1");
    assert_eq!(offer["session_id"], sid);
    assert_eq!(offer["payload"]["session_id"], sid);
    assert_eq!(offer["payload"]["sdp"]["type"], "offer");
    assert_eq!(offer["payload"]["sdp"]["sdp"], sdp);
    assert!(offer["ts"].as_i64().is_some());

    // host → controller: p2p.answer
    host.send_json(&json!({
        "type": "p2p.answer", "id": "pa-1", "session_id": sid,
        "payload": {"session_id": sid, "sdp": {"type": "answer", "sdp": "v=0\r\nanswer"}}
    }))
    .await;
    let answer = ctrl.expect("p2p.answer").await;
    assert_eq!(answer["id"], "pa-1");
    assert_eq!(answer["session_id"], sid);
    assert_eq!(answer["payload"]["sdp"]["type"], "answer");

    // p2p.ice both directions; candidate may be null (end-of-candidates)
    ctrl.send_json(&json!({
        "type": "p2p.ice", "id": "pi-1", "session_id": sid,
        "payload": {"session_id": sid, "candidate": {
            "candidate": "candidate:1 1 udp 2122260223 192.168.1.2 50000 typ host",
            "sdpMid": "0", "sdpMLineIndex": 0, "usernameFragment": "abcd"
        }}
    }))
    .await;
    let ice_c = host.expect("p2p.ice").await;
    assert_eq!(ice_c["payload"]["candidate"]["sdpMid"], "0");
    assert_eq!(ice_c["payload"]["candidate"]["sdpMLineIndex"], 0);
    assert_eq!(ice_c["payload"]["candidate"]["usernameFragment"], "abcd");

    host.send_json(&json!({
        "type": "p2p.ice", "id": "pi-2", "session_id": sid,
        "payload": {"session_id": sid, "candidate": null}
    }))
    .await;
    let ice_h = ctrl.expect("p2p.ice").await;
    assert!(ice_h["payload"]["candidate"].is_null());

    // p2p.failed both directions
    host.send_json(&json!({
        "type": "p2p.failed", "id": "pf-1", "session_id": sid,
        "payload": {"session_id": sid, "reason": "ice_failed"}
    }))
    .await;
    let failed = ctrl.expect("p2p.failed").await;
    assert_eq!(failed["payload"]["reason"], "ice_failed");

    // wrong direction: host may not send p2p.offer, controller may not send p2p.answer
    host.send_json(&json!({
        "type": "p2p.offer", "id": "po-h", "session_id": sid,
        "payload": {"session_id": sid, "sdp": {"type": "offer", "sdp": "v=0"}}
    }))
    .await;
    let e = host.expect_error("FORBIDDEN").await;
    assert_eq!(e["payload"]["ref"], "po-h");
    ctrl.send_json(&json!({
        "type": "p2p.answer", "id": "pa-c", "session_id": sid,
        "payload": {"session_id": sid, "sdp": {"type": "answer", "sdp": "v=0"}}
    }))
    .await;
    let e = ctrl.expect_error("FORBIDDEN").await;
    assert_eq!(e["payload"]["ref"], "pa-c");

    // missing session_id → INVALID_REQUEST
    ctrl.send_json(&json!({
        "type": "p2p.offer", "id": "po-x",
        "payload": {"sdp": {"type": "offer", "sdp": "v=0"}}
    }))
    .await;
    let e = ctrl.expect_error("INVALID_REQUEST").await;
    assert_eq!(e["payload"]["ref"], "po-x");

    // payload.session_id disagreeing with the envelope → INVALID_REQUEST
    ctrl.send_json(&json!({
        "type": "p2p.offer", "id": "po-m", "session_id": sid,
        "payload": {"session_id": "ses_0000000000000000", "sdp": {"type": "offer", "sdp": "v=0"}}
    }))
    .await;
    let e = ctrl.expect_error("INVALID_REQUEST").await;
    assert_eq!(e["payload"]["ref"], "po-m");

    // unknown session → SESSION_NOT_FOUND
    ctrl.send_json(&json!({
        "type": "p2p.offer", "id": "po-y", "session_id": "ses_0000000000000000",
        "payload": {"session_id": "ses_0000000000000000", "sdp": {"type": "offer", "sdp": "v=0"}}
    }))
    .await;
    let e = ctrl.expect_error("SESSION_NOT_FOUND").await;
    assert_eq!(e["payload"]["ref"], "po-y");

    // non-member (another paired controller) → FORBIDDEN + close 4006
    let mut outsider = ws_ctrl(&s, &p2).await;
    outsider
        .send_json(&json!({
            "type": "p2p.offer", "id": "po-o", "session_id": sid,
            "payload": {"session_id": sid, "sdp": {"type": "offer", "sdp": "v=0"}}
        }))
        .await;
    let e = outsider.expect_error("FORBIDDEN").await;
    assert_eq!(e["payload"]["ref"], "po-o");
    outsider.expect_close(4006).await;
    assert!(s
        .audit("forbidden_route")
        .iter()
        .any(|x| x.detail["scope"] == "p2p.offer"));

    // the rejected messages did not disturb the session: signalling still flows
    ctrl.send_json(&json!({
        "type": "p2p.failed", "id": "pf-2", "session_id": sid,
        "payload": {"session_id": sid, "reason": "closed"}
    }))
    .await;
    let f = host.expect("p2p.failed").await;
    assert_eq!(f["payload"]["reason"], "closed");
}

#[tokio::test]
async fn stream_state_and_configure_keep_bitrate_fields() {
    let s = TestServer::start(Config::for_tests()).await;
    let p = paired(&s, "10.9.1.1").await;
    let mut host = ws_host(&s, &p).await;
    let mut ctrl = ws_ctrl(&s, &p).await;
    let sid = open_session(&s, &p, &mut host, &mut ctrl).await;

    // stream.configure carries max_bitrate_kbps through to the host
    ctrl.send_json(&json!({
        "type": "stream.configure", "id": "sc-br", "session_id": sid,
        "payload": {"preset": "high", "max_bitrate_kbps": 25000}
    }))
    .await;
    let fwd = host.expect("stream.configure").await;
    assert_eq!(fwd["payload"]["preset"], "high");
    assert_eq!(fwd["payload"]["max_bitrate_kbps"], 25000);

    // stream.state with the new v1.5 fields reaches the controller intact
    host.send_json(&json!({
        "type": "stream.state", "id": "ss-1", "session_id": sid,
        "payload": {
            "preset": "high", "long_edge": 1280, "fps": 60, "quality": 70,
            "actual_fps": 59, "actual_kbps": 18432, "max_bitrate_kbps": 25000,
            "frame_seq": 120, "dropped": 2, "adaptive": "none"
        }
    }))
    .await;
    let st = ctrl.expect("stream.state").await;
    assert_eq!(st["payload"]["actual_fps"], 59);
    assert_eq!(st["payload"]["actual_kbps"], 18_432);
    assert_eq!(st["payload"]["max_bitrate_kbps"], 25_000);
    assert_eq!(st["payload"]["fps"], 60);
}

// ---------------------------------------------------------------------------
// Accounts v1.7: roles, controller/session, account devices, admin, WS trust
// ---------------------------------------------------------------------------

async fn account_register_with_ip(
    s: &TestServer,
    username: &str,
    password: &str,
    ip: &str,
) -> HttpResp {
    http(
        s.addr,
        "POST",
        "/api/v1/auth/register",
        &[("x-forwarded-for", ip)],
        Some(&json!({"username": username, "password": password})),
    )
    .await
}

async fn register_as(
    s: &TestServer,
    auth: &str,
    name: &str,
    platform: &str,
    ip: &str,
) -> (String, String) {
    let r = http(
        s.addr,
        "POST",
        "/api/v1/devices/register",
        &[("authorization", auth), ("x-forwarded-for", ip)],
        Some(&json!({"name": name, "platform": platform, "client_version": "0.2.0"})),
    )
    .await;
    assert_eq!(r.status, 201, "register_as failed: {}", r.body);
    let j = r.json();
    (
        j["device_id"].as_str().unwrap().to_string(),
        j["device_token"].as_str().unwrap().to_string(),
    )
}

async fn controller_session_req(
    s: &TestServer,
    auth: &str,
    body: Value,
    ip: &str,
) -> HttpResp {
    http(
        s.addr,
        "POST",
        "/api/v1/controller/session",
        &[("authorization", auth), ("x-forwarded-for", ip)],
        Some(&body),
    )
    .await
}

async fn create_controller_session(
    s: &TestServer,
    auth: &str,
    name: &str,
    platform: &str,
    ip: &str,
) -> (String, String) {
    let r = controller_session_req(
        s,
        auth,
        json!({"name": name, "platform": platform}),
        ip,
    )
    .await;
    assert_eq!(r.status, 201, "controller/session failed: {}", r.body);
    let j = r.json();
    (
        j["controller_id"].as_str().unwrap().to_string(),
        j["controller_token"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn first_user_is_admin_and_controller_session_reuses_same_name_platform() {
    let s = TestServer::start(account_cfg()).await;

    let r = account_register(&s, "alice_01", "correct-horse-9").await;
    assert_eq!(r.status, 201, "{}", r.body);
    let j = r.json();
    assert_eq!(j["role"], "admin", "first user becomes admin: {}", r.body);
    let alice_id = j["user_id"].as_str().unwrap().to_string();
    let alice_token = j["user_token"].as_str().unwrap().to_string();
    let alice_auth = format!("Bearer {alice_token}");

    let me = http(
        s.addr,
        "GET",
        "/api/v1/auth/me",
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    assert_eq!(me.status, 200, "{}", me.body);
    assert_eq!(me.json()["role"], "admin");
    assert_eq!(me.json()["user_id"], alice_id);
    assert_eq!(me.json()["username"], "alice_01");

    let r = account_register(&s, "bob_02", "correct-horse-9").await;
    assert_eq!(r.status, 201, "{}", r.body);
    let j = r.json();
    assert_eq!(j["role"], "user", "subsequent users are plain users");
    let bob_token = j["user_token"].as_str().unwrap().to_string();
    let bob_auth = format!("Bearer {bob_token}");
    let login = account_login(&s, "bob_02", "correct-horse-9").await;
    assert_eq!(login.status, 200, "{}", login.body);
    assert_eq!(login.json()["role"], "user");
    let me = http(
        s.addr,
        "GET",
        "/api/v1/auth/me",
        &[("authorization", &bob_auth)],
        None,
    )
    .await;
    assert_eq!(me.status, 200, "{}", me.body);
    assert_eq!(me.json()["role"], "user");

    // Default platform + name → fresh controller with a generated ctl_ id.
    let c1 = controller_session_req(&s, &bob_auth, json!({"platform": "web"}), "10.30.0.1").await;
    assert_eq!(c1.status, 201, "{}", c1.body);
    let c1j = c1.json();
    assert_eq!(c1j["proto"], 1);
    let ctrl_id = c1j["controller_id"].as_str().unwrap().to_string();
    let tok1 = c1j["controller_token"].as_str().unwrap().to_string();
    assert!(tok1.starts_with("rdt_"), "{tok1}");

    // Same name + platform without a controller_id creates a separate row:
    // controller identity is the generated id, never the display name.
    let c2 = controller_session_req(
        &s,
        &bob_auth,
        json!({"name": "Controller", "platform": "web"}),
        "10.30.0.2",
    )
    .await;
    assert_eq!(c2.status, 201, "{}", c2.body);
    let c2j = c2.json();
    let ctrl2_id = c2j["controller_id"].as_str().unwrap().to_string();
    assert_ne!(
        ctrl2_id, ctrl_id,
        "same name+platform without controller_id must not merge rows"
    );
    let tok2 = c2j["controller_token"].as_str().unwrap().to_string();
    assert!(tok2.starts_with("rdt_"), "{tok2}");
    assert_ne!(tok2, tok1);

    // Presenting the generated controller_id rotates *that* controller's token
    // (the client may also have renamed its display name in the meantime).
    let c2b = controller_session_req(
        &s,
        &bob_auth,
        json!({"name": "Bob Web Renamed", "platform": "web", "controller_id": ctrl_id}),
        "10.30.0.2",
    )
    .await;
    assert_eq!(c2b.status, 201, "{}", c2b.body);
    let c2bj = c2b.json();
    assert_eq!(c2bj["controller_id"], ctrl_id, "controller_id selects the row");
    let tok1b = c2bj["controller_token"].as_str().unwrap().to_string();
    assert_ne!(tok1b, tok1, "token is rotated");
    assert_ne!(tok1b, tok2, "other controllers keep their tokens");

    // Old token no longer authenticates; new one does.
    let old_auth = format!("Bearer {tok1}");
    let old = http(
        s.addr,
        "GET",
        "/api/v1/controller/pairings",
        &[("authorization", &old_auth)],
        None,
    )
    .await;
    assert_eq!(old.status, 401, "{}", old.body);
    let new_auth = format!("Bearer {tok1b}");
    let new = http(
        s.addr,
        "GET",
        "/api/v1/controller/pairings",
        &[("authorization", &new_auth)],
        None,
    )
    .await;
    assert_eq!(new.status, 200, "{}", new.body);
    assert_eq!(new.json()["hosts"].as_array().unwrap().len(), 0);
    // The second controller's token was not affected by rotating the first.
    let second_auth = format!("Bearer {tok2}");
    let second = http(
        s.addr,
        "GET",
        "/api/v1/controller/pairings",
        &[("authorization", &second_auth)],
        None,
    )
    .await;
    assert_eq!(second.status, 200, "{}", second.body);

    // A controller_id owned by another account cannot be rotated: the relay
    // ignores it and creates a fresh controller for the caller.
    let c_alice = controller_session_req(
        &s,
        &alice_auth,
        json!({"name": "Controller", "platform": "web", "controller_id": ctrl_id}),
        "10.30.0.2",
    )
    .await;
    assert_eq!(c_alice.status, 201, "{}", c_alice.body);
    assert_ne!(
        c_alice.json()["controller_id"],
        ctrl_id,
        "foreign controller_id must not rotate another account's controller"
    );
    // Bob's rotated token still works after Alice's attempt.
    let new = http(
        s.addr,
        "GET",
        "/api/v1/controller/pairings",
        &[("authorization", &new_auth)],
        None,
    )
    .await;
    assert_eq!(new.status, 200, "{}", new.body);

    // Different name creates a new controller row.
    let c3 = controller_session_req(
        &s,
        &bob_auth,
        json!({"name": "Bob Phone", "platform": "web"}),
        "10.30.0.3",
    )
    .await;
    assert_eq!(c3.status, 201, "{}", c3.body);
    assert_ne!(c3.json()["controller_id"], ctrl_id);
    assert_ne!(c3.json()["controller_id"], ctrl2_id);

    // Validation and auth.
    for bad in [
        json!({"platform": "linux"}),
        json!({"platform": "web", "name": ""}),
        json!({"platform": "web", "name": "x".repeat(65)}),
        json!({"platform": "web", "controller_id": 7}),
        json!({"platform": "web", "controller_id": "not-a-ctl-id"}),
    ] {
        let r = controller_session_req(&s, &bob_auth, bad.clone(), "10.30.0.4").await;
        assert_eq!(r.status, 400, "body {bad}: {}", r.body);
        assert_eq!(r.json()["error"]["code"], "INVALID_REQUEST");
    }
    let r = controller_session_req(&s, &bob_auth, json!({}), "10.30.0.5").await;
    assert_eq!(r.status, 400, "{}", r.body);
    let no_auth = http(
        s.addr,
        "POST",
        "/api/v1/controller/session",
        &[("x-forwarded-for", "10.30.0.6")],
        Some(&json!({"platform": "web"})),
    )
    .await;
    assert_eq!(no_auth.status, 401, "{}", no_auth.body);
    assert_eq!(no_auth.json()["error"]["code"], "AUTH_REQUIRED");
    // Device tokens are not account sessions.
    let r = register_as(&s, &bob_auth, "Bob PC", "windows", "10.30.0.6").await;
    let dev_auth = format!("Bearer {}", r.1);
    let r = controller_session_req(&s, &dev_auth, json!({"platform": "web"}), "10.30.0.7").await;
    assert_eq!(r.status, 401, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "AUTH_FAILED");

    assert_eq!(s.audit("controller_session").len(), 5);
}

#[tokio::test]
async fn admin_username_env_promotes_matching_account() {
    let cfg = Config {
        require_account: true,
        admin_username: Some("boss".to_string()),
        ..Config::for_tests()
    };
    let s = TestServer::start(cfg).await;
    let r = account_register_with_ip(&s, "alice_01", "correct-horse-9", "10.31.0.1").await;
    assert_eq!(r.json()["role"], "admin", "first user is admin");
    let r = account_register_with_ip(&s, "carol_03", "correct-horse-9", "10.31.0.2").await;
    assert_eq!(r.json()["role"], "user");
    let r = account_register_with_ip(&s, " BOSS ", "correct-horse-9", "10.31.0.3").await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.json()["role"], "admin", "RELAY_ADMIN_USERNAME elevates");
    assert_eq!(r.json()["username"], "boss");
}

#[tokio::test]
async fn controller_pairings_merge_account_hosts_and_dedupe_with_source() {
    let s = TestServer::start(account_cfg()).await;
    let (_, alice_tok) = new_account(&s, "alice_01").await;
    let (_, bob_tok) = new_account(&s, "bob_02").await;
    let alice_auth = format!("Bearer {alice_tok}");
    let bob_auth = format!("Bearer {bob_tok}");

    let (h1_id, h1_tok) = register_as(&s, &alice_auth, "Alpha PC", "windows", "10.32.0.1").await;
    let (h2_id, h2_tok) = register_as(&s, &alice_auth, "Zeta PC", "windows", "10.32.0.2").await;
    let (h3_id, _) = register_as(&s, &bob_auth, "Bob PC", "windows", "10.32.0.3").await;

    // Explicitly pair the controller claimed with Alice's account to h1.
    let h1_auth = format!("Bearer {h1_tok}");
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &h1_auth), ("x-forwarded-for", "10.32.0.4")],
        None,
    )
    .await;
    let code = r.json()["code"].as_str().unwrap().to_string();
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/claim",
        &[("authorization", &alice_auth), ("x-forwarded-for", "10.32.0.5")],
        Some(&json!({"code": code, "controller": {"name": "Alice Web", "platform": "web"}})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let j = r.json();
    let pair_ctrl_id = j["controller_id"].as_str().unwrap().to_string();
    let pair_ctrl_tok = j["controller_token"].as_str().unwrap().to_string();
    let pair_ctrl_auth = format!("Bearer {pair_ctrl_tok}");

    // h1 must come from the explicit pairing (not duplicated by account merge).
    let r = http(
        s.addr,
        "GET",
        "/api/v1/controller/pairings",
        &[("authorization", &pair_ctrl_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let hosts = r.json()["hosts"].clone();
    let hosts = hosts.as_array().unwrap();
    assert_eq!(hosts.len(), 2, "deduped: {hosts:?}");
    assert_eq!(hosts[0]["device_id"], h1_id);
    assert_eq!(hosts[0]["name"], "Alpha PC");
    assert_eq!(hosts[0]["platform"], "windows");
    assert_eq!(hosts[0]["source"], "pairing");
    assert!(hosts[0]["paired_at"].as_u64().is_some(), "paired_at is a number");
    assert_eq!(hosts[0]["online"], false);
    assert_eq!(hosts[1]["device_id"], h2_id);
    assert_eq!(hosts[1]["name"], "Zeta PC");
    assert_eq!(hosts[1]["source"], "account");
    assert!(hosts[1]["paired_at"].is_null(), "account hosts have null paired_at");
    assert!(!hosts.iter().any(|h| h["device_id"] == h3_id.as_str()));

    // Bring h2 online: online hosts sort first regardless of name.
    {
        let mut ws = Ws::connect(s.addr, &[]).await.unwrap();
        ws.send_json(&hello_host(&h2_id, &h2_tok, "windows", "Zeta PC"))
            .await;
        let ok = ws.expect("hello.ok").await;
        assert_eq!(ok["payload"]["role"], "host");
        let r = http(
            s.addr,
            "GET",
            "/api/v1/controller/pairings",
            &[("authorization", &pair_ctrl_auth)],
            None,
        )
        .await;
        let j = r.json();
        let hosts = j["hosts"].as_array().unwrap();
        assert_eq!(hosts[0]["device_id"], h2_id);
        assert_eq!(hosts[0]["online"], true);
        assert_eq!(hosts[0]["source"], "account");
        assert_eq!(hosts[1]["device_id"], h1_id);
        assert_eq!(hosts[1]["online"], false);
    }

    // A controller created via controller/session sees all of Alice's active hosts
    // with source=account and paired_at=null.
    let (sess_ctrl_id, sess_ctrl_tok) =
        create_controller_session(&s, &alice_auth, "Alice Desktop", "windows", "10.32.0.6").await;
    assert_ne!(sess_ctrl_id, pair_ctrl_id);
    let sess_auth = format!("Bearer {sess_ctrl_tok}");
    let r = http(
        s.addr,
        "GET",
        "/api/v1/controller/pairings",
        &[("authorization", &sess_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let j = r.json();
    let hosts = j["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 2);
    for h in hosts {
        assert_eq!(h["source"], "account");
        assert!(h["paired_at"].is_null());
    }
    assert!(!hosts.iter().any(|h| h["device_id"] == h3_id.as_str()));
}

#[tokio::test]
async fn account_devices_list_and_delete_revokes_token_and_pairings() {
    let s = TestServer::start(account_cfg()).await;
    let (_, alice_tok) = new_account(&s, "alice_01").await;
    let (_, bob_tok) = new_account(&s, "bob_02").await;
    let alice_auth = format!("Bearer {alice_tok}");
    let bob_auth = format!("Bearer {bob_tok}");

    let (h1_id, h1_tok) = register_as(&s, &alice_auth, "Alpha PC", "windows", "10.33.0.1").await;
    let (h2_id, _) = register_as(&s, &alice_auth, "Zeta PC", "windows", "10.33.0.2").await;
    let (h3_id, _) = register_as(&s, &bob_auth, "Bob PC", "windows", "10.33.0.3").await;

    // Pair h1 with a controller (claimed by Alice) and open a WS session.
    let h1_auth = format!("Bearer {h1_tok}");
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &h1_auth), ("x-forwarded-for", "10.33.0.4")],
        None,
    )
    .await;
    let code = r.json()["code"].as_str().unwrap().to_string();
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/claim",
        &[("authorization", &alice_auth), ("x-forwarded-for", "10.33.0.5")],
        Some(&json!({"code": code, "controller": {"name": "Test Controller", "platform": "web"}})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let j = r.json();
    let p = Paired {
        host_id: h1_id.clone(),
        host_token: h1_tok.clone(),
        ctrl_id: j["controller_id"].as_str().unwrap().to_string(),
        ctrl_token: j["controller_token"].as_str().unwrap().to_string(),
    };
    let ctrl_auth = format!("Bearer {}", p.ctrl_token);
    let mut host_ws = ws_host(&s, &p).await;
    let mut ctrl_ws = ws_ctrl(&s, &p).await;
    let _sid = open_session(&s, &p, &mut host_ws, &mut ctrl_ws).await;

    // List devices for Alice: online first, fields present, paired count for h1.
    let r = http(
        s.addr,
        "GET",
        "/api/v1/account/devices",
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let j = r.json();
    let devices = j["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2, "only Alice's active devices: {devices:?}");
    assert_eq!(devices[0]["device_id"], h1_id, "online device first");
    assert_eq!(devices[0]["online"], true);
    assert_eq!(devices[0]["name"], "Alpha PC");
    assert_eq!(devices[0]["platform"], "windows");
    assert_eq!(devices[0]["client_version"], "0.2.0");
    assert_eq!(devices[0]["paired_controllers"], 1);
    assert!(
        devices[0].get("last_seen_at").is_some(),
        "last_seen_at field is present (nullable)"
    );
    assert!(devices[0]["created_at"].as_u64().is_some());
    assert_eq!(devices[1]["device_id"], h2_id);
    assert_eq!(devices[1]["online"], false);
    assert_eq!(devices[1]["paired_controllers"], 0);
    assert!(!devices.iter().any(|d| d["device_id"] == h3_id.as_str()));

    // Another account's delete → 404 NOT_FOUND (no existence leak).
    let r = http(
        s.addr,
        "DELETE",
        &format!("/api/v1/account/devices/{h1_id}"),
        &[("authorization", &bob_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "NOT_FOUND");
    let r = http(
        s.addr,
        "DELETE",
        "/api/v1/account/devices/dev_does_not_exist",
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.body);

    // Owner delete → 204.
    let r = http(
        s.addr,
        "DELETE",
        &format!("/api/v1/account/devices/{h1_id}"),
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.body);
    assert!(r.body.is_empty());

    // Old device token is no longer accepted.
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &h1_auth), ("x-forwarded-for", "10.33.0.6")],
        None,
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "AUTH_FAILED");

    // Device list drops h1.
    let r = http(
        s.addr,
        "GET",
        "/api/v1/account/devices",
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    let j = r.json();
    let devices = j["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0]["device_id"], h2_id);

    // Pairings for the controller drop h1 (pairing deleted; account merge excludes revoked).
    let r = http(
        s.addr,
        "GET",
        "/api/v1/controller/pairings",
        &[("authorization", &ctrl_auth)],
        None,
    )
    .await;
    let j = r.json();
    let hosts = j["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 1, "{hosts:?}");
    assert_eq!(hosts[0]["device_id"], h2_id);
    assert_eq!(hosts[0]["source"], "account");

    // The host's WS connection is kicked with AUTH_FAILED close code.
    let mut closed = false;
    for _ in 0..6 {
        match host_ws.recv(1000).await {
            Inbound::Closed(Some((code, _))) => {
                assert_eq!(code, 4002);
                closed = true;
                break;
            }
            Inbound::Closed(None) | Inbound::Timeout => break,
            _ => continue,
        }
    }
    assert!(closed, "host WS should be closed with 4002 after device delete");

    assert_eq!(s.audit("account_device_delete").len(), 1);
}

#[tokio::test]
async fn ws_session_request_allows_same_account_unpaired_and_denies_others() {
    let s = TestServer::start(account_cfg()).await;
    let (_, alice_tok) = new_account(&s, "alice_01").await;
    let (_, bob_tok) = new_account(&s, "bob_02").await;
    let alice_auth = format!("Bearer {alice_tok}");
    let bob_auth = format!("Bearer {bob_tok}");

    let (h_id, h_tok) = register_as(&s, &alice_auth, "Alice PC", "windows", "10.34.0.1").await;
    let (c_id, c_tok) =
        create_controller_session(&s, &alice_auth, "Alice Web", "web", "10.34.0.2").await;

    let mut host_ws = Ws::connect(s.addr, &[]).await.unwrap();
    host_ws
        .send_json(&hello_host(&h_id, &h_tok, "windows", "Alice PC"))
        .await;
    assert_eq!(host_ws.expect("hello.ok").await["payload"]["role"], "host");
    let mut ctrl_ws = Ws::connect(s.addr, &[]).await.unwrap();
    ctrl_ws
        .send_json(&hello_ctrl(&c_id, &c_tok, "web", "Alice Web"))
        .await;
    assert_eq!(ctrl_ws.expect("hello.ok").await["payload"]["role"], "controller");

    // Same account, no explicit pairing → session.request is allowed.
    ctrl_ws
        .send_json(&json!({
            "type": "session.request", "id": "sr-1",
            "payload": {"host_device_id": h_id, "stream": {"preset": "balanced"}}
        }))
        .await;
    let invite = host_ws.expect("session.invite").await;
    let sid = invite["session_id"].as_str().unwrap().to_string();
    assert_eq!(invite["payload"]["controller"]["name"], "Alice Web");
    host_ws.send_json(&accept_msg(&sid, true)).await;
    let opened_c = ctrl_ws.expect("session.opened").await;
    let opened_h = host_ws.expect("session.opened").await;
    assert_eq!(opened_c["session_id"], sid);
    assert_eq!(opened_h["payload"]["host"]["device_id"], h_id);

    // Different account, no pairing → FORBIDDEN with the original message.
    let (cb_id, cb_tok) =
        create_controller_session(&s, &bob_auth, "Bob Web", "web", "10.34.0.3").await;
    let mut bob_ws = Ws::connect(s.addr, &[]).await.unwrap();
    bob_ws
        .send_json(&hello_ctrl(&cb_id, &cb_tok, "web", "Bob Web"))
        .await;
    assert_eq!(bob_ws.expect("hello.ok").await["payload"]["role"], "controller");
    bob_ws
        .send_json(&json!({
            "type": "session.request", "id": "sr-2",
            "payload": {"host_device_id": h_id, "stream": {"preset": "balanced"}}
        }))
        .await;
    let err = bob_ws.expect_error("FORBIDDEN").await;
    assert_eq!(err["payload"]["message"], "controller is not paired with host");
}

#[tokio::test]
async fn disabled_user_sessions_invalidate_and_admin_gating() {
    let s = TestServer::start(account_cfg()).await;
    let (alice_id, alice_tok) = new_account(&s, "alice_01").await;
    let (bob_id, bob_tok) = new_account(&s, "bob_02").await;
    let (_, carol_tok) = new_account(&s, "carol_03").await;
    let alice_auth = format!("Bearer {alice_tok}");
    let bob_auth = format!("Bearer {bob_tok}");
    let carol_auth = format!("Bearer {carol_tok}");

    // Bob has a second session, a host and a controller.
    let r = account_login(&s, "bob_02", "correct-horse-9").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let bob_tok2 = r.json()["user_token"].as_str().unwrap().to_string();
    let bob_auth2 = format!("Bearer {bob_tok2}");
    let (bob_dev, _) = register_as(&s, &bob_auth, "Bob PC", "windows", "10.35.0.1").await;
    let (_bob_ctrl, _) =
        create_controller_session(&s, &bob_auth, "Bob Web", "web", "10.35.0.2").await;
    let (carol_dev, carol_dev_tok) =
        register_as(&s, &carol_auth, "Carol PC", "windows", "10.35.0.3").await;

    // Non-admin → 403; missing/bad token → 401.
    let r = http(
        s.addr,
        "GET",
        "/api/v1/admin/overview",
        &[("authorization", &bob_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "FORBIDDEN");
    assert_eq!(r.json()["error"]["message"], "admin role required");
    let r = http(s.addr, "GET", "/api/v1/admin/overview", &[], None).await;
    assert_eq!(r.status, 401, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "AUTH_REQUIRED");
    let r = http(
        s.addr,
        "GET",
        "/api/v1/admin/users",
        &[("authorization", "Bearer rdu_not_a_session")],
        None,
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.body);

    // Overview.
    let r = http(
        s.addr,
        "GET",
        "/api/v1/admin/overview",
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let j = r.json();
    assert_eq!(j["users"], 3, "{j}");
    assert_eq!(j["devices"], 2, "{j}");
    assert_eq!(j["online_devices"], 0, "{j}");
    assert_eq!(j["controllers"], 1, "{j}");
    assert_eq!(j["active_sessions"], 0, "{j}");

    // Users list.
    let r = http(
        s.addr,
        "GET",
        "/api/v1/admin/users",
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let j = r.json();
    let users = j["users"].as_array().unwrap();
    assert_eq!(users.len(), 3);
    let alice = users.iter().find(|u| u["user_id"] == alice_id.as_str()).unwrap();
    assert_eq!(alice["username"], "alice_01");
    assert_eq!(alice["role"], "admin");
    assert_eq!(alice["disabled"], false);
    assert_eq!(alice["devices"], 0);
    assert_eq!(alice["controllers"], 0);
    assert!(alice["created_at"].as_u64().is_some());
    let bob = users.iter().find(|u| u["user_id"] == bob_id.as_str()).unwrap();
    assert_eq!(bob["role"], "user");
    assert_eq!(bob["devices"], 1);
    assert_eq!(bob["controllers"], 1);

    // Can't disable/delete self.
    let r = http(
        s.addr,
        "PATCH",
        &format!("/api/v1/admin/users/{alice_id}"),
        &[("authorization", &alice_auth)],
        Some(&json!({"disabled": true})),
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "INVALID_REQUEST");
    let r = http(
        s.addr,
        "DELETE",
        &format!("/api/v1/admin/users/{alice_id}"),
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "INVALID_REQUEST");

    // Unknown user → 404.
    let r = http(
        s.addr,
        "PATCH",
        "/api/v1/admin/users/usr_does_not_exist",
        &[("authorization", &alice_auth)],
        Some(&json!({"disabled": true})),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "NOT_FOUND");
    let r = http(
        s.addr,
        "DELETE",
        "/api/v1/admin/users/usr_does_not_exist",
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.body);

    // Disable Bob → both existing sessions die, login is refused.
    let r = http(
        s.addr,
        "PATCH",
        &format!("/api/v1/admin/users/{bob_id}"),
        &[("authorization", &alice_auth)],
        Some(&json!({"disabled": true})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json(), json!({"user_id": bob_id, "disabled": true}));
    for auth in [&bob_auth, &bob_auth2] {
        let me = http(
            s.addr,
            "GET",
            "/api/v1/auth/me",
            &[("authorization", auth)],
            None,
        )
        .await;
        assert_eq!(me.status, 401, "disabled user's session must be invalid: {}", me.body);
    }
    let login = account_login(&s, "bob_02", "correct-horse-9").await;
    assert_eq!(login.status, 403, "disabled account login is rejected: {}", login.body);
    assert_eq!(login.json()["error"]["code"], "FORBIDDEN");
    assert_eq!(login.json()["error"]["message"], "account is disabled");
    let r = http(
        s.addr,
        "GET",
        "/api/v1/admin/users",
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    let j = r.json();
    let bob = j["users"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["user_id"] == bob_id.as_str())
        .unwrap()
        .clone();
    assert_eq!(bob["disabled"], true);
    assert_eq!(s.audit("admin_user_disable").len(), 1, "self-attempt is rejected before audit; only successful disable audited");

    // Re-enable Bob → login works again.
    let r = http(
        s.addr,
        "PATCH",
        &format!("/api/v1/admin/users/{bob_id}"),
        &[("authorization", &alice_auth)],
        Some(&json!({"disabled": false})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["disabled"], false);
    let login = account_login(&s, "bob_02", "correct-horse-9").await;
    assert_eq!(login.status, 200, "{}", login.body);
    assert_eq!(s.audit("admin_user_enable").len(), 1);

    // Admin devices list shows ownership.
    let r = http(
        s.addr,
        "GET",
        "/api/v1/admin/devices",
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let j = r.json();
    let devices = j["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2);
    let bob_dev_row = devices
        .iter()
        .find(|d| d["device_id"] == bob_dev.as_str())
        .unwrap();
    assert_eq!(bob_dev_row["name"], "Bob PC");
    assert_eq!(bob_dev_row["platform"], "windows");
    assert_eq!(bob_dev_row["client_version"], "0.2.0");
    assert_eq!(bob_dev_row["online"], false);
    assert_eq!(bob_dev_row["owner_user_id"], bob_id);
    assert_eq!(bob_dev_row["owner_username"], "bob_02");
    let carol_dev_row = devices
        .iter()
        .find(|d| d["device_id"] == carol_dev.as_str())
        .unwrap();
    assert_eq!(carol_dev_row["owner_username"], "carol_03");
    assert!(carol_dev_row["created_at"].as_u64().is_some());

    // Admin deletes Carol's device (no ownership check; token revoked).
    let r = http(
        s.addr,
        "DELETE",
        &format!("/api/v1/admin/devices/{carol_dev}"),
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.body);
    let carol_dev_auth = format!("Bearer {carol_dev_tok}");
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &carol_dev_auth), ("x-forwarded-for", "10.35.0.4")],
        None,
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.body);
    let r = http(
        s.addr,
        "DELETE",
        &format!("/api/v1/admin/devices/{carol_dev}"),
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 404, "already revoked: {}", r.body);

    // Admin deletes Bob as a user → Bob's sessions, controllers, devices & pairings go away.
    let r = http(
        s.addr,
        "DELETE",
        &format!("/api/v1/admin/users/{bob_id}"),
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.body);
    let r = http(
        s.addr,
        "GET",
        "/api/v1/auth/me",
        &[("authorization", &bob_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.body);
    let r = http(
        s.addr,
        "GET",
        "/api/v1/admin/users",
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    let j = r.json();
    let users = j["users"].as_array().unwrap();
    assert_eq!(users.len(), 2, "{users:?}");
    assert!(!users.iter().any(|u| u["user_id"] == bob_id.as_str()));
    let r = http(
        s.addr,
        "GET",
        "/api/v1/admin/devices",
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    let j = r.json();
    let devices = j["devices"].as_array().unwrap();
    assert!(!devices.iter().any(|d| d["device_id"] == bob_dev.as_str()));
    assert!(s.audit("admin_device_delete").len() == 1);
    assert!(s.audit("admin_user_delete").len() == 1);
    let del = &s.audit("admin_user_delete")[0];
    assert_eq!(del.actor_type, "account");
    assert_eq!(del.actor_id.as_deref(), Some(alice_id.as_str()));
    assert_eq!(del.peer_id.as_deref(), Some(bob_id.as_str()));
}

#[tokio::test]
async fn optional_account_mode_keeps_anonymous_hosts_and_denies_unpaired_ws() {
    // RELAY_REQUIRE_ACCOUNT=0: accounts still exist (first user is admin), hosts
    // can register without an owner; anonymous controllers stay unpaired-only.
    let s = TestServer::start(Config::for_tests()).await;
    let (_, alice_tok) = new_account(&s, "alice_01").await;
    let alice_auth = format!("Bearer {alice_tok}");
    let (alice_dev, _) = register_as(&s, &alice_auth, "Alice PC", "windows", "10.36.0.1").await;
    let (legacy_id, legacy_tok) = register(&s, "Legacy PC", "windows", "10.36.0.2").await;

    let r = http(
        s.addr,
        "GET",
        "/api/v1/admin/devices",
        &[("authorization", &alice_auth)],
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let j = r.json();
    let devices = j["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2, "{devices:?}");
    let legacy = devices
        .iter()
        .find(|d| d["device_id"] == legacy_id.as_str())
        .unwrap();
    assert!(legacy["owner_user_id"].is_null(), "{legacy}");
    assert!(legacy["owner_username"].is_null(), "{legacy}");
    let owned = devices
        .iter()
        .find(|d| d["device_id"] == alice_dev.as_str())
        .unwrap();
    assert_eq!(owned["owner_username"], "alice_01");

    // Account-bound controller only sees Alice's own host as source=account.
    let (c_id, c_tok) =
        create_controller_session(&s, &alice_auth, "Alice Web", "web", "10.36.0.3").await;
    let ctrl_auth = format!("Bearer {c_tok}");
    let r = http(
        s.addr,
        "GET",
        "/api/v1/controller/pairings",
        &[("authorization", &ctrl_auth)],
        None,
    )
    .await;
    let j = r.json();
    let hosts = j["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 1, "{hosts:?}");
    assert_eq!(hosts[0]["device_id"], alice_dev);
    assert_eq!(hosts[0]["source"], "account");

    // Anonymous pairing claim of the unowned legacy host works; its controller
    // has no user_id, so it cannot open a session without a pairing.
    let legacy_auth = format!("Bearer {legacy_tok}");
    let r = http(
        s.addr,
        "POST",
        "/api/v1/pairing/codes",
        &[("authorization", &legacy_auth), ("x-forwarded-for", "10.36.0.4")],
        None,
    )
    .await;
    let code = r.json()["code"].as_str().unwrap().to_string();
    let r = claim(&s, &code, "10.36.0.5").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let j = r.json();
    let anon_ctrl_id = j["controller_id"].as_str().unwrap().to_string();
    let anon_ctrl_tok = j["controller_token"].as_str().unwrap().to_string();
    let anon_ctrl_auth = format!("Bearer {anon_ctrl_tok}");
    let r = http(
        s.addr,
        "GET",
        "/api/v1/controller/pairings",
        &[("authorization", &anon_ctrl_auth)],
        None,
    )
    .await;
    let j = r.json();
    let hosts = j["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0]["device_id"], legacy_id);
    assert_eq!(hosts[0]["source"], "pairing");
    assert!(hosts[0]["paired_at"].as_u64().is_some());

    // An anonymous (unpaired) controller cannot request Alice's host.
    let mut ctrl_ws = Ws::connect(s.addr, &[]).await.unwrap();
    ctrl_ws
        .send_json(&hello_ctrl(&anon_ctrl_id, &anon_ctrl_tok, "web", "Test Controller"))
        .await;
    assert_eq!(ctrl_ws.expect("hello.ok").await["payload"]["role"], "controller");
    ctrl_ws
        .send_json(&json!({
            "type": "session.request", "id": "sr-x",
            "payload": {"host_device_id": alice_dev, "stream": {"preset": "balanced"}}
        }))
        .await;
    let err = ctrl_ws.expect_error("FORBIDDEN").await;
    assert_eq!(err["payload"]["message"], "controller is not paired with host");
    let _ = c_id;
}

#[tokio::test]
async fn legacy_database_migration_adds_role_and_promotes_earliest_user() {
    let path = std::env::temp_dir().join(format!(
        "relay-legacy-role-{}-{}.db",
        std::process::id(),
        T0
    ));
    let _ = std::fs::remove_file(&path);
    {
        let conn = rusqlite::Connection::open(&path).expect("open legacy db");
        conn.execute_batch(
            "CREATE TABLE users (
               user_id TEXT PRIMARY KEY,
               username TEXT NOT NULL UNIQUE,
               password_hash TEXT NOT NULL,
               created_at INTEGER NOT NULL,
               disabled_at INTEGER
             );
             INSERT INTO users (user_id, username, password_hash, created_at, disabled_at)
               VALUES ('usr_late', 'late_user', 'x', 2000, NULL),
                      ('usr_early', 'early_user', 'x', 1000, NULL);",
        )
        .unwrap();
    }
    let clock: Clock = Arc::new(|| T0);
    let path_str = path.to_string_lossy().to_string();
    let store = Store::open_with_clock(&path_str, clock.clone()).expect("migrate legacy db");
    let users = store.list_admin_users();
    let early = users.iter().find(|u| u.user_id == "usr_early").unwrap();
    let late = users.iter().find(|u| u.user_id == "usr_late").unwrap();
    assert_eq!(early.role, "admin", "earliest user is promoted to admin");
    assert_eq!(late.role, "user");
    drop(store);

    // Re-opening keeps the promoted admin and does not re-run destructive changes.
    let store = Store::open_with_clock(&path_str, clock).expect("reopen migrated db");
    let users = store.list_admin_users();
    assert_eq!(
        users.iter().find(|u| u.user_id == "usr_early").unwrap().role,
        "admin"
    );
    let _ = std::fs::remove_file(&path);
}
