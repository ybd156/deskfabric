//! Integration tests for the t14 axum + tokio WebSocket echo PoC.
//!
//! Every test spawns the real server on `127.0.0.1:0` and talks to it with a
//! real WebSocket client (`tokio-tungstenite`), so the assertions cover the
//! HTTP upgrade, framing and binary payload integrity — not just a handler call.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use relay_echo_poc::{EchoState, MAX_FRAME_BYTES};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Deterministic pseudo-random payload (LCG) so failures are reproducible.
fn pseudo_random(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        out.push((state >> 33) as u8);
    }
    out
}

async fn spawn_server() -> (SocketAddr, Arc<EchoState>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(EchoState::default());
    let for_task = state.clone();
    tokio::spawn(async move {
        relay_echo_poc::serve(listener, for_task).await.unwrap();
    });
    (addr, state)
}

async fn connect(addr: SocketAddr) -> Ws {
    let (ws, resp) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
    assert_eq!(resp.status(), 101, "WebSocket upgrade must return 101");
    ws
}

async fn next_msg(ws: &mut Ws) -> Message {
    tokio::time::timeout(Duration::from_secs(15), ws.next())
        .await
        .expect("timed out waiting for a server frame")
        .expect("stream ended unexpectedly")
        .expect("websocket error")
}

async fn http_get(addr: SocketAddr, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf).to_string();
    let status: u16 = text.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn binary_frame_roundtrip_preserves_all_byte_values() {
    let (addr, state) = spawn_server().await;
    let mut ws = connect(addr).await;

    // Every byte value 0x00..=0xFF, plus invalid UTF-8 sequences: a relay must
    // never decode or re-encode the payload.
    let mut payload: Vec<u8> = (0u8..=255).collect();
    payload.extend_from_slice(&[0xFF, 0xFE, 0x00, 0x80, 0xC0, 0xAF, 0xED, 0xA0, 0x80]);
    assert!(std::str::from_utf8(&payload).is_err());

    ws.send(Message::Binary(payload.clone().into())).await.unwrap();
    let echoed = next_msg(&mut ws).await;
    match echoed {
        Message::Binary(bytes) => assert_eq!(&bytes[..], payload.as_slice()),
        other => panic!("expected binary echo, got {other:?}"),
    }

    let snap = state.snapshot();
    assert_eq!(snap.connections_total, 1);
    assert_eq!(snap.binary_frames_echoed, 1);
    assert_eq!(snap.bytes_echoed, payload.len() as u64);

    ws.close(None).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_frame_ping_pong_and_ordering() {
    let (addr, state) = spawn_server().await;
    let mut ws = connect(addr).await;

    // Text frames are echoed in order.
    for i in 0..5 {
        let text = format!("{{\"seq\":{i},\"kind\":\"hello\"}}");
        ws.send(Message::Text(text.clone().into())).await.unwrap();
        match next_msg(&mut ws).await {
            Message::Text(echo) => assert_eq!(echo.as_str(), text),
            other => panic!("expected text echo, got {other:?}"),
        }
    }

    // Binary and text interleaved: no reordering or type confusion.
    let bin = pseudo_random(4096, 7);
    ws.send(Message::Binary(bin.clone().into())).await.unwrap();
    ws.send(Message::Text("after-bin".into())).await.unwrap();
    match next_msg(&mut ws).await {
        Message::Binary(b) => assert_eq!(&b[..], bin.as_slice()),
        other => panic!("expected binary echo, got {other:?}"),
    }
    match next_msg(&mut ws).await {
        Message::Text(t) => assert_eq!(t.as_str(), "after-bin"),
        other => panic!("expected text echo, got {other:?}"),
    }

    // Control-plane heartbeat: Ping payload must come back as the same Pong.
    ws.send(Message::Ping(b"hb-42".to_vec().into())).await.unwrap();
    match next_msg(&mut ws).await {
        Message::Pong(p) => assert_eq!(&p[..], b"hb-42"),
        other => panic!("expected pong, got {other:?}"),
    }

    let snap = state.snapshot();
    assert_eq!(snap.text_frames_echoed, 6);
    assert_eq!(snap.binary_frames_echoed, 1);

    ws.close(None).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_binary_frames_roundtrip() {
    let (addr, state) = spawn_server().await;
    let mut ws = connect(addr).await;

    // Exercise sizes a remote-desktop relay cares about: a small frame, a
    // 256 KiB frame and a 1 MiB frame (all below the 4 MiB frame cap).
    for (size, seed) in [(1usize, 1u64), (256 * 1024, 2), (1024 * 1024, 3)] {
        let payload = pseudo_random(size, seed);
        let t0 = Instant::now();
        ws.send(Message::Binary(payload.clone().into())).await.unwrap();
        let echoed = next_msg(&mut ws).await;
        let elapsed = t0.elapsed();
        match echoed {
            Message::Binary(bytes) => {
                assert_eq!(bytes.len(), payload.len(), "length mismatch for {size} B");
                assert!(bytes[..] == payload[..], "payload mismatch for {size} B");
            }
            other => panic!("expected binary echo for {size} B, got {other:?}"),
        }
        println!(
            "echo size={size} B roundtrip={:.2} ms ({:.1} MiB/s)",
            elapsed.as_secs_f64() * 1e3,
            (size as f64 / (1024.0 * 1024.0)) / elapsed.as_secs_f64().max(1e-9)
        );
    }

    assert_eq!(state.snapshot().binary_frames_echoed, 3);
    ws.close(None).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_clients_get_their_own_frames_in_order() {
    let (addr, state) = spawn_server().await;
    const CLIENTS: usize = 8;
    const FRAMES_PER_CLIENT: usize = 16;

    let mut tasks = Vec::new();
    for client in 0..CLIENTS {
        tasks.push(tokio::spawn(async move {
            let mut ws = connect(addr).await;
            for seq in 0..FRAMES_PER_CLIENT {
                let mut payload = pseudo_random(1024 + seq * 37, (client * 1000 + seq) as u64);
                // Tag the frame with client + seq so cross-talk is detectable.
                payload[0] = client as u8;
                payload[1] = seq as u8;
                ws.send(Message::Binary(payload.clone().into())).await.unwrap();
                match next_msg(&mut ws).await {
                    Message::Binary(b) => assert_eq!(&b[..], payload.as_slice()),
                    other => panic!("client {client} seq {seq}: got {other:?}"),
                }
            }
            ws.close(None).await.unwrap();
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }

    let snap = state.snapshot();
    assert_eq!(snap.connections_total, CLIENTS as u64);
    assert_eq!(
        snap.binary_frames_echoed,
        (CLIENTS * FRAMES_PER_CLIENT) as u64
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn healthz_and_stats_endpoints() {
    let (addr, state) = spawn_server().await;

    let (status, body) = http_get(addr, "/healthz").await;
    assert_eq!(status, 200);
    assert_eq!(body, "ok");

    let mut ws = connect(addr).await;
    ws.send(Message::Binary(vec![1, 2, 3, 4].into())).await.unwrap();
    assert!(matches!(next_msg(&mut ws).await, Message::Binary(_)));

    let (status, body) = http_get(addr, "/stats").await;
    assert_eq!(status, 200);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["connections_total"], 1);
    assert_eq!(json["binary_frames_echoed"], 1);
    assert_eq!(json["bytes_echoed"], 4);
    assert_eq!(state.snapshot().binary_frames_echoed, 1);

    ws.close(None).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frame_above_limit_is_rejected_without_echo() {
    let (addr, state) = spawn_server().await;
    let mut ws = connect(addr).await;

    // One byte over the 4 MiB frame cap configured on WebSocketUpgrade.
    let oversized = vec![0xABu8; MAX_FRAME_BYTES + 1];
    let _ = ws.send(Message::Binary(oversized.into())).await;

    // The server must refuse the frame: the client either sees a Close frame
    // or a protocol error, and the frame is never echoed/counted.
    let outcome = tokio::time::timeout(Duration::from_secs(15), ws.next()).await;
    let rejected = match outcome {
        Ok(Some(Err(_))) => true,
        Ok(Some(Ok(Message::Close(_)))) => true,
        Ok(None) => true,
        other => {
            eprintln!("unexpected outcome: {other:?}");
            false
        }
    };
    assert!(rejected, "oversized frame should terminate the connection");
    assert_eq!(state.snapshot().binary_frames_echoed, 0);
    assert_eq!(state.snapshot().bytes_echoed, 0);
}
