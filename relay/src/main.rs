//! Relay server binary (axum + tokio). Configuration comes from environment
//! variables (see `.env.example` and `docs/DEPLOYMENT.md`).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use relay::config::{resolve_static_dir, Config};
use relay::http::{router, AppState};
use relay::store::Store;

#[tokio::main]
async fn main() {
    let t0 = Instant::now();
    let (mut cfg, warnings) = Config::from_env();
    if cfg.static_dir.is_none() {
        cfg.static_dir = resolve_static_dir(None);
    }

    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(&cfg.log_level));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .init();

    for w in &warnings {
        tracing::warn!(target: "relay", "{w}");
    }
    match &cfg.static_dir {
        Some(dir) => tracing::info!(target: "relay", static_dir = %dir.display(), "serving PWA static files"),
        None => tracing::warn!(
            target: "relay",
            "clients/web not found; PWA static hosting disabled (build it or set RELAY_STATIC_DIR)"
        ),
    }
    if cfg.enroll_secret.is_none() {
        tracing::warn!(
            target: "relay",
            "RELAY_ENROLL_SECRET is not set: device registration is open to anyone who can reach this relay"
        );
    }
    if cfg.require_account {
        tracing::info!(
            target: "relay",
            "accounts required: host registration and pairing claims need a logged-in relay account"
        );
        if cfg.allow_registration && cfg.signup_code.is_none() {
            tracing::warn!(
                target: "relay",
                "RELAY_SIGNUP_CODE is not set: anyone who can reach this relay can create an account; set RELAY_SIGNUP_CODE to require an invite code"
            );
        }
    } else {
        tracing::warn!(
            target: "relay",
            "RELAY_REQUIRE_ACCOUNT=0: accounts are optional; host registration is open to anyone who can reach this relay"
        );
    }

    let store = match Store::open(&cfg.db_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("relay: cannot open database {}: {e}", cfg.db_path);
            std::process::exit(1);
        }
    };
    store.purge_old(cfg.audit_retention_days);

    let addr: SocketAddr = match format!("{}:{}", cfg.bind, cfg.port).parse() {
        Ok(a) => a,
        Err(_) => {
            eprintln!(
                "relay: invalid RELAY_BIND/RELAY_PORT ({}:{})",
                cfg.bind, cfg.port
            );
            std::process::exit(1);
        }
    };
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("relay: cannot bind {addr}: {e}");
            std::process::exit(1);
        }
    };
    let local = listener.local_addr().unwrap();

    let public_url = cfg.public_url.clone();
    let db_path = cfg.db_path.clone();
    let state = AppState::new(cfg, store);
    let app = router(state.clone());
    tracing::info!(
        target: "relay",
        "listening on http://{local} (public_url={public_url}, proto={}, db={db_path}, startup_ms={})",
        rd_protocol::PROTO_VERSION,
        t0.elapsed().as_millis()
    );

    let shutdown_state: Arc<AppState> = state.clone();
    let serve = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        wait_for_signal().await;
        tracing::info!(target: "relay", "shutdown signal received; closing connections");
        shutdown_state.shutdown();
    });

    if let Err(e) = serve.await {
        eprintln!("relay: server error: {e}");
        std::process::exit(1);
    }
    tracing::info!(target: "relay", "stopped");
}

#[cfg(unix)]
async fn wait_for_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let mut term = match signal(SignalKind::terminate()) {
        Ok(s) => s,
        Err(_) => {
            let _ = tokio::signal::ctrl_c().await;
            return;
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {},
        _ = term.recv() => {},
    }
}

#[cfg(not(unix))]
async fn wait_for_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
