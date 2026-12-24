//! Remote-desktop relay: REST pairing/registration API, WebSocket signaling and
//! frame forwarding, SQLite persistence, PWA static hosting.

pub mod config;
pub mod auth;
pub mod http;
pub mod hub;
pub mod limits;
pub mod store;
pub mod util;
pub mod ws;
