//! Minimal axum + tokio WebSocket echo server used as the t14 Rust PoC.
//!
//! Routes:
//!   GET /healthz -> 200 "ok"                (liveness probe)
//!   GET /stats   -> JSON counters           (frames echoed, bytes echoed)
//!   GET /ws      -> WebSocket upgrade:
//!       * Binary frames are echoed back byte-for-byte (the relay data path).
//!       * Text frames are echoed back as text (control/JSON path).
//!       * Ping frames are answered with Pong carrying the same payload.
//!       * Close frames terminate the connection.
//!
//! The binary echo is the property the relay depends on: an opaque payload
//! (arbitrary bytes, including invalid UTF-8) must arrive unchanged.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;

/// Hard caps applied by `WebSocketUpgrade`; mirror what the relay will allow.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub struct EchoState {
    pub connections_total: AtomicU64,
    pub binary_frames_echoed: AtomicU64,
    pub text_frames_echoed: AtomicU64,
    pub bytes_echoed: AtomicU64,
}

#[derive(Serialize)]
pub struct Stats {
    pub connections_total: u64,
    pub binary_frames_echoed: u64,
    pub text_frames_echoed: u64,
    pub bytes_echoed: u64,
}

impl EchoState {
    pub fn snapshot(&self) -> Stats {
        Stats {
            connections_total: self.connections_total.load(Ordering::Relaxed),
            binary_frames_echoed: self.binary_frames_echoed.load(Ordering::Relaxed),
            text_frames_echoed: self.text_frames_echoed.load(Ordering::Relaxed),
            bytes_echoed: self.bytes_echoed.load(Ordering::Relaxed),
        }
    }
}

/// Build the router. Kept in the library so tests and `main` share one graph.
pub fn build_router(state: Arc<EchoState>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/stats", get(stats))
        .route("/ws", get(ws_handler))
        .with_state(state)
}

async fn healthz() -> (StatusCode, &'static str) {
    (StatusCode::OK, "ok")
}

async fn stats(State(state): State<Arc<EchoState>>) -> Json<Stats> {
    Json(state.snapshot())
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<EchoState>>,
) -> impl IntoResponse {
    state.connections_total.fetch_add(1, Ordering::Relaxed);
    ws.max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_FRAME_BYTES)
        .on_upgrade(move |socket| echo_socket(socket, state))
}

/// Echo loop: one task per connection, single reader + single writer over `split`.
pub async fn echo_socket(socket: WebSocket, state: Arc<EchoState>) {
    let (mut sink, mut stream) = socket.split();

    while let Some(next) = stream.next().await {
        let msg = match next {
            Ok(m) => m,
            Err(err) => {
                eprintln!("[relay-echo-poc] ws receive error: {err}");
                break;
            }
        };

        match msg {
            Message::Binary(payload) => {
                state.binary_frames_echoed.fetch_add(1, Ordering::Relaxed);
                state
                    .bytes_echoed
                    .fetch_add(payload.len() as u64, Ordering::Relaxed);
                if sink.send(Message::Binary(payload)).await.is_err() {
                    break;
                }
            }
            Message::Text(text) => {
                state.text_frames_echoed.fetch_add(1, Ordering::Relaxed);
                if sink.send(Message::Text(text)).await.is_err() {
                    break;
                }
            }
            Message::Ping(payload) => {
                if sink.send(Message::Pong(payload)).await.is_err() {
                    break;
                }
            }
            Message::Pong(_) => {}
            Message::Close(_) => break,
        }
    }

    let _ = sink.close().await;
}

/// Serve the router on an already-bound listener (tests bind port 0).
pub async fn serve(
    listener: tokio::net::TcpListener,
    state: Arc<EchoState>,
) -> std::io::Result<()> {
    axum::serve(listener, build_router(state)).await
}
