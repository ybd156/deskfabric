//! Manual local client for the t14 PoC.
//!
//! Usage:
//!   cargo run -p relay-echo-poc --example ws_echo_client -- ws://127.0.0.1:8787/ws 1048576 5
//!
//! Sends `iterations` binary frames of `size` pseudo-random bytes, verifies each
//! echo byte-for-byte, then checks a text frame and a ping/pong heartbeat.

use std::time::Instant;

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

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

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let url = args
        .next()
        .unwrap_or_else(|| "ws://127.0.0.1:8787/ws".to_string());
    let size: usize = args
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1024 * 1024);
    let iterations: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(5);

    let t_connect = Instant::now();
    let (mut ws, resp) = connect_async(&url)
        .await
        .unwrap_or_else(|e| panic!("connect {url} failed: {e}"));
    println!(
        "connected {url} status={} handshake={:.2} ms",
        resp.status(),
        t_connect.elapsed().as_secs_f64() * 1e3
    );

    let mut total_bytes = 0usize;
    for i in 0..iterations {
        let payload = pseudo_random(size, 100 + i as u64);
        let t0 = Instant::now();
        ws.send(Message::Binary(payload.clone().into()))
            .await
            .expect("send binary");
        let echoed = match ws.next().await.expect("stream ended").expect("ws error") {
            Message::Binary(b) => b,
            other => panic!("expected binary echo, got {other:?}"),
        };
        let elapsed = t0.elapsed();
        assert_eq!(echoed.len(), payload.len(), "length mismatch");
        assert!(echoed[..] == payload[..], "payload mismatch on iteration {i}");
        total_bytes += size;
        println!(
            "binary iter={i} size={size} B roundtrip={:.2} ms ({:.1} MiB/s) match=ok",
            elapsed.as_secs_f64() * 1e3,
            (size as f64 / (1024.0 * 1024.0)) / elapsed.as_secs_f64().max(1e-9)
        );
    }

    ws.send(Message::Text("hello-relay".into())).await.unwrap();
    match ws.next().await.unwrap().unwrap() {
        Message::Text(t) => {
            assert_eq!(t.as_str(), "hello-relay");
            println!("text echo=ok");
        }
        other => panic!("expected text echo, got {other:?}"),
    }

    ws.send(Message::Ping(b"hb-poc".to_vec().into()))
        .await
        .unwrap();
    match ws.next().await.unwrap().unwrap() {
        Message::Pong(p) => {
            assert_eq!(&p[..], b"hb-poc");
            println!("ping/pong=ok");
        }
        other => panic!("expected pong, got {other:?}"),
    }

    ws.close(None).await.unwrap();
    println!("ALL OK: echoed {total_bytes} binary bytes over {iterations} frames");
}
