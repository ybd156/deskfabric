//! In-memory connection registry, bounded outbound queues and session table.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::sync::Notify;

use rd_protocol::envelope::Envelope;
use rd_protocol::errors::ErrorCode;
use rd_protocol::{MAX_QUEUED_FRAMES, MAX_QUEUED_FRAME_BYTES};

use crate::util::now_ms;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Host,
    Controller,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Host => "host",
            Role::Controller => "controller",
        }
    }
}

/// Item queued for the per-connection writer task.
#[derive(Debug)]
pub enum Outbound {
    Text(String),
    Binary(Vec<u8>),
    Ping,
    Close { code: u16, reason: String },
}

struct OutboxState {
    items: VecDeque<Outbound>,
    frames: usize,
    bytes: usize,
    closed: bool,
}

/// Bounded per-connection outbound queue.
///
/// Control frames (text) are never dropped; binary video frames use the protocol's
/// **drop-oldest** policy: at most `MAX_QUEUED_FRAMES` (8) frames and
/// `MAX_QUEUED_FRAME_BYTES` (4 MiB) queued, dropping the oldest queued frame first.
pub struct Outbox {
    state: Mutex<OutboxState>,
    notify: Notify,
    max_frames: usize,
    pub frames_dropped: AtomicU64,
    pub frames_forwarded: AtomicU64,
    pub bytes_forwarded: AtomicU64,
}

impl Outbox {
    pub fn new() -> Arc<Self> {
        Self::with_frame_limit(MAX_QUEUED_FRAMES)
    }

    /// Outbox whose binary queue holds at most `max_frames` frames (byte cap stays
    /// `MAX_QUEUED_FRAME_BYTES`), drop-oldest when exceeded.
    pub fn with_frame_limit(max_frames: usize) -> Arc<Self> {
        Arc::new(Outbox {
            state: Mutex::new(OutboxState {
                items: VecDeque::new(),
                frames: 0,
                bytes: 0,
                closed: false,
            }),
            notify: Notify::new(),
            max_frames: max_frames.max(1),
            frames_dropped: AtomicU64::new(0),
            frames_forwarded: AtomicU64::new(0),
            bytes_forwarded: AtomicU64::new(0),
        })
    }

    pub fn push_text(&self, s: String) {
        {
            let mut st = self.state.lock().unwrap();
            if st.closed {
                return;
            }
            st.items.push_back(Outbound::Text(s));
        }
        self.notify.notify_one();
    }

    pub fn push_ping(&self) {
        {
            let mut st = self.state.lock().unwrap();
            if st.closed {
                return;
            }
            st.items.push_back(Outbound::Ping);
        }
        self.notify.notify_one();
    }

    /// Enqueue a validated binary frame using drop-oldest backpressure (§7 rule 7).
    pub fn push_binary(&self, frame: Vec<u8>) {
        let len = frame.len();
        {
            let mut st = self.state.lock().unwrap();
            if st.closed {
                return;
            }
            while st.frames >= self.max_frames
                || (st.frames > 0 && st.bytes + len > MAX_QUEUED_FRAME_BYTES)
            {
                match st
                    .items
                    .iter()
                    .position(|it| matches!(it, Outbound::Binary(_)))
                {
                    Some(pos) => {
                        if let Some(Outbound::Binary(old)) = st.items.remove(pos) {
                            st.frames -= 1;
                            st.bytes -= old.len();
                            self.frames_dropped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    None => break,
                }
            }
            st.frames += 1;
            st.bytes += len;
            st.items.push_back(Outbound::Binary(frame));
        }
        self.notify.notify_one();
    }

    /// Queue a final close frame and stop accepting further items.
    ///
    /// Pending control (text) frames — e.g. the `error` frame that must precede a fatal
    /// close (§2.4) — are kept and flushed first; queued binary frames are stale and
    /// dropped.
    pub fn close(&self, code: u16, reason: &str) {
        {
            let mut st = self.state.lock().unwrap();
            if st.closed {
                return;
            }
            st.closed = true;
            st.items.retain(|it| !matches!(it, Outbound::Binary(_)));
            st.frames = 0;
            st.bytes = 0;
            st.items.push_back(Outbound::Close {
                code,
                reason: reason.to_string(),
            });
        }
        self.notify.notify_one();
    }

    pub async fn recv(&self) -> Option<Outbound> {
        loop {
            {
                let mut st = self.state.lock().unwrap();
                if let Some(it) = st.items.pop_front() {
                    if let Outbound::Binary(b) = &it {
                        st.frames -= 1;
                        st.bytes -= b.len();
                    }
                    return Some(it);
                }
                if st.closed {
                    return None;
                }
            }
            self.notify.notified().await;
        }
    }
}

/// An authenticated WebSocket connection.
pub struct Conn {
    pub identity: String,
    pub role: Role,
    pub name: String,
    pub platform: String,
    /// Relay account bound to a controller (`None` for hosts and anonymous controllers).
    pub user_id: Option<String>,
    pub ip: String,
    pub outbox: Arc<Outbox>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Pending,
    Active,
}

pub struct Session {
    pub id: String,
    pub host_id: String,
    pub host_name: String,
    pub host_platform: String,
    pub controller_id: String,
    pub controller_name: String,
    pub controller_platform: String,
    pub requested_preset: String,
    pub state: Mutex<SessionState>,
    pub created_at_ms: u64,
    pub active_at_ms: Mutex<Option<u64>>,
    /// `capabilities.backend.remote_switch_allowed` reported by the host at accept.
    remote_switch_allowed: AtomicBool,
    /// Last `mode.state` payload forwarded by the host (attached to FORBIDDEN on
    /// `mode.set` when remote switching is disabled).
    mode_state: Mutex<Option<Value>>,
}

impl Session {
    pub fn state(&self) -> SessionState {
        *self.state.lock().unwrap()
    }
    pub fn set_active(&self) {
        *self.state.lock().unwrap() = SessionState::Active;
        *self.active_at_ms.lock().unwrap() = Some(now_ms());
    }

    /// Apply the host's `session.accept` capabilities: remember
    /// `backend.remote_switch_allowed` (defaults to true when absent).
    pub fn apply_capabilities(&self, capabilities: &Value) {
        let allowed = capabilities
            .get("backend")
            .and_then(|b| b.get("remote_switch_allowed"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        self.remote_switch_allowed.store(allowed, Ordering::Relaxed);
    }

    pub fn remote_switch_allowed(&self) -> bool {
        self.remote_switch_allowed.load(Ordering::Relaxed)
    }

    /// Update from a host-pushed `mode.state.remote_switch_allowed`.
    pub fn set_remote_switch_allowed(&self, allowed: bool) {
        self.remote_switch_allowed.store(allowed, Ordering::Relaxed);
    }

    pub fn set_mode_state(&self, payload: Value) {
        *self.mode_state.lock().unwrap() = Some(payload);
    }

    pub fn mode_state(&self) -> Option<Value> {
        self.mode_state.lock().unwrap().clone()
    }
}

pub struct Hub {
    conns: Mutex<HashMap<String, Arc<Conn>>>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
}

impl Hub {
    pub fn new() -> Arc<Self> {
        Arc::new(Hub {
            conns: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
        })
    }

    /// Install an authenticated connection; returns a previous connection with the same
    /// identity that must be kicked (close 4011).
    pub fn install_conn(&self, conn: Arc<Conn>) -> Option<Arc<Conn>> {
        let mut map = self.conns.lock().unwrap();
        map.insert(conn.identity.clone(), conn)
    }

    pub fn conn(&self, identity: &str) -> Option<Arc<Conn>> {
        self.conns.lock().unwrap().get(identity).cloned()
    }

    pub fn online_count(&self) -> usize {
        self.conns.lock().unwrap().len()
    }

    /// Remove a connection if it is still the current one for its identity; returns true
    /// when removed. Sessions involving it are closed by `close_sessions_for`.
    pub fn remove_conn(&self, identity: &str, conn: &Arc<Conn>) -> bool {
        let mut map = self.conns.lock().unwrap();
        let same = map
            .get(identity)
            .map(|cur| Arc::ptr_eq(cur, conn))
            .unwrap_or(false);
        if same {
            map.remove(identity);
        }
        same
    }

    pub fn session(&self, session_id: &str) -> Option<Arc<Session>> {
        self.sessions.lock().unwrap().get(session_id).cloned()
    }

    pub fn session_by_identity(&self, identity: &str) -> Option<Arc<Session>> {
        let map = self.sessions.lock().unwrap();
        map.values()
            .find(|s| s.host_id == identity || s.controller_id == identity)
            .cloned()
    }

    /// Create a PENDING session after checking online/busy preconditions (§5.4).
    pub fn create_session(
        &self,
        host_id: &str,
        controller: &Arc<Conn>,
        controller_name: &str,
        controller_platform: &str,
        requested_preset: &str,
    ) -> Result<Arc<Session>, ErrorCode> {
        let host_conn = self.conn(host_id).ok_or(ErrorCode::HostOffline)?;
        if host_conn.role != Role::Host {
            return Err(ErrorCode::HostOffline);
        }
        let mut map = self.sessions.lock().unwrap();
        if map
            .values()
            .any(|s| s.host_id == host_id || s.controller_id == controller.identity)
        {
            return Err(ErrorCode::SessionBusy);
        }
        let id = crate::util::random_id("ses_");
        let session = Arc::new(Session {
            id: id.clone(),
            host_id: host_id.to_string(),
            host_name: host_conn.name.clone(),
            host_platform: host_conn.platform.clone(),
            controller_id: controller.identity.clone(),
            controller_name: controller_name.to_string(),
            controller_platform: controller_platform.to_string(),
            requested_preset: requested_preset.to_string(),
            state: Mutex::new(SessionState::Pending),
            created_at_ms: now_ms(),
            active_at_ms: Mutex::new(None),
            remote_switch_allowed: AtomicBool::new(true),
            mode_state: Mutex::new(None),
        });
        map.insert(id, session.clone());
        Ok(session)
    }

    pub fn remove_session(&self, session_id: &str) -> Option<Arc<Session>> {
        self.sessions.lock().unwrap().remove(session_id)
    }

    /// Remove all sessions bound to an identity and return them (caller notifies peers).
    pub fn take_sessions_for(&self, identity: &str) -> Vec<Arc<Session>> {
        let mut map = self.sessions.lock().unwrap();
        let ids: Vec<String> = map
            .values()
            .filter(|s| s.host_id == identity || s.controller_id == identity)
            .map(|s| s.id.clone())
            .collect();
        ids.into_iter().filter_map(|id| map.remove(&id)).collect()
    }

    /// The session currently binding `device_id` (host) and `controller_id`, if any.
    pub fn session_between(&self, device_id: &str, controller_id: &str) -> Option<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .find(|s| s.host_id == device_id && s.controller_id == controller_id)
            .cloned()
    }

    pub fn sessions_snapshot(&self) -> Vec<Arc<Session>> {
        self.sessions.lock().unwrap().values().cloned().collect()
    }

    pub fn conns_snapshot(&self) -> Vec<Arc<Conn>> {
        self.conns.lock().unwrap().values().cloned().collect()
    }
}

/// Send a JSON envelope to a connection (never dropped).
pub fn send_env(conn: &Conn, env: &Envelope) {
    conn.outbox.push_text(env.to_json());
}

/// Send an `error` frame referencing an optional original message id.
pub fn send_error(conn: &Conn, code: ErrorCode, message: &str, reference: Option<&str>) {
    let env = Envelope::error(code, message, reference);
    send_env(conn, &env);
}

/// Broadcast `session.closed` to both members that are currently online.
pub fn notify_session_closed(hub: &Hub, session: &Session, reason: &str, detail: Option<&str>) {
    let payload = serde_json::json!({ "reason": reason, "detail": detail });
    let env = Envelope::new("session.closed", payload).with_session(&session.id);
    for id in [&session.host_id, &session.controller_id] {
        if let Some(c) = hub.conn(id) {
            send_env(&c, &env);
        }
    }
}
