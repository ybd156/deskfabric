//! t14 Rust PoC relay binary (used for startup-time / binary-size measurements and
//! manual smoke runs). Tests start the same router in-process.

use std::time::Instant;

use relay_poc::http::{router, AppState};
use relay_poc::store::Store;

#[tokio::main]
async fn main() {
    let t0 = Instant::now();
    let bind = std::env::var("RELAY_BIND").unwrap_or_else(|_| "127.0.0.1".to_string());
    let port: u16 = std::env::var("RELAY_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8787);
    let db = std::env::var("RELAY_DB").unwrap_or_else(|_| "relay-poc.db".to_string());
    let secret = std::env::var("RELAY_ENROLL_SECRET")
        .ok()
        .filter(|s| !s.is_empty());

    let store = match Store::open(&db) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("failed to open store {db}: {e:?}");
            std::process::exit(1);
        }
    };
    let store_ms = t0.elapsed().as_millis();
    let state = AppState::new(store, secret);
    let app = router(state);
    let listener = match tokio::net::TcpListener::bind((bind.as_str(), port)).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("bind {bind}:{port} failed: {e}");
            std::process::exit(1);
        }
    };
    let addr = listener.local_addr().unwrap();
    println!(
        "relay-poc listening on http://{addr} (store_init_ms={store_ms}, startup_ms={})",
        t0.elapsed().as_millis()
    );
    let _ = axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await;
}
