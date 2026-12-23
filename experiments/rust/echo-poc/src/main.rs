use std::sync::Arc;

use relay_echo_poc::{serve, EchoState};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let addr = std::env::args()
        .nth(1)
        .or_else(|| std::env::var("RELAY_POC_ADDR").ok())
        .unwrap_or_else(|| "127.0.0.1:8787".to_string());

    let t0 = std::time::Instant::now();
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    let local = listener.local_addr()?;
    let bind_us = t0.elapsed().as_micros();

    eprintln!("relay-echo-poc listening on ws://{local}/ws (bind_us={bind_us})");

    let state = Arc::new(EchoState::default());
    serve(listener, state).await?;
    Ok(())
}
