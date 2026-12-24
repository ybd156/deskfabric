//! rd-pc-agent — Windows PC host agent for the cross-platform remote desktop MVP.
//!
//! See `agents/pc/README.md` for the wire summary, CLI, environment variables and
//! the real-hardware self-test. Protocol source of truth: `docs/PROTOCOL.md`.

pub mod backoff;
pub mod caps;
pub mod capture;
pub mod client_actions;
pub mod client_local;
pub mod config;
pub mod display;
pub mod dpi;
pub mod encode;
pub mod input;
pub mod logger;
pub mod p2p;
pub mod rest;
pub mod secrets;
pub mod selftest;
pub mod session;
pub mod stream;
pub mod testing;
pub mod timeutil;
pub mod video;
pub mod ws_client;
