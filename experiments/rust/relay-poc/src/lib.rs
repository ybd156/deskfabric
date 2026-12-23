//! t14 Rust PoC: minimal remote-desktop relay core.
//!
//! Scope (PoC, not the production relay): REST register / pairing / token rotate,
//! WS `hello` auth, session lifecycle (request → invite → accept/reject → opened →
//! close/closed), binary frame validation + forwarding with drop-oldest queue,
//! `input` validation + forwarding + token-bucket rate limit, application `ping/pong`,
//! SQLite persistence (rusqlite bundled). See docs/spikes/rust.md.

pub mod hub;
pub mod http;
pub mod store;
pub mod util;
pub mod ws;
