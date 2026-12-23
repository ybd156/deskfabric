//! Error codes and WebSocket close codes (PROTOCOL.md §10, frozen).

/// WebSocket close codes used by the protocol (§10.1).
pub mod close_code {
    pub const NORMAL: u16 = 1000;
    pub const MESSAGE_TOO_BIG: u16 = 1009;
    pub const INTERNAL_ERROR: u16 = 1011;
    pub const AUTH_REQUIRED: u16 = 4001;
    pub const AUTH_FAILED: u16 = 4002;
    pub const PROTOCOL_ERROR: u16 = 4003;
    pub const RATE_LIMITED: u16 = 4004;
    pub const UNSUPPORTED_VERSION: u16 = 4005;
    pub const FORBIDDEN: u16 = 4006;
    pub const SESSION_BUSY: u16 = 4007;
    pub const HOST_OFFLINE: u16 = 4008;
    pub const FRAME_TOO_LARGE: u16 = 4009;
    pub const PAYLOAD_TOO_LARGE: u16 = 4010;
    pub const DEVICE_REPLACED: u16 = 4011;
    pub const HEARTBEAT_TIMEOUT: u16 = 4012;
    pub const SESSION_NOT_FOUND: u16 = 4013;
    pub const SHUTDOWN: u16 = 4014;
}

/// Error codes carried in `error.payload.code` (WS) and `error.code` (REST).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    InvalidRequest,
    UnsupportedType,
    UnsupportedVersion,
    AuthRequired,
    AuthFailed,
    Forbidden,
    NotFound,
    HostOffline,
    SessionBusy,
    SessionNotFound,
    PayloadTooLarge,
    FrameTooLarge,
    InvalidFrame,
    InvalidAction,
    UnsupportedAction,
    ActionFailed,
    PairCodeInvalid,
    PairCodeExpired,
    PairCodeUsed,
    PairAttemptsExceeded,
    RateLimited,
    DeviceReplaced,
    HeartbeatTimeout,
    Shutdown,
    Internal,
}

impl ErrorCode {
    /// SCREAMING_SNAKE_CASE wire string.
    pub fn as_str(self) -> &'static str {
        use ErrorCode::*;
        match self {
            InvalidRequest => "INVALID_REQUEST",
            UnsupportedType => "UNSUPPORTED_TYPE",
            UnsupportedVersion => "UNSUPPORTED_VERSION",
            AuthRequired => "AUTH_REQUIRED",
            AuthFailed => "AUTH_FAILED",
            Forbidden => "FORBIDDEN",
            NotFound => "NOT_FOUND",
            HostOffline => "HOST_OFFLINE",
            SessionBusy => "SESSION_BUSY",
            SessionNotFound => "SESSION_NOT_FOUND",
            PayloadTooLarge => "PAYLOAD_TOO_LARGE",
            FrameTooLarge => "FRAME_TOO_LARGE",
            InvalidFrame => "INVALID_FRAME",
            InvalidAction => "INVALID_ACTION",
            UnsupportedAction => "UNSUPPORTED_ACTION",
            ActionFailed => "ACTION_FAILED",
            PairCodeInvalid => "PAIR_CODE_INVALID",
            PairCodeExpired => "PAIR_CODE_EXPIRED",
            PairCodeUsed => "PAIR_CODE_USED",
            PairAttemptsExceeded => "PAIR_ATTEMPTS_EXCEEDED",
            RateLimited => "RATE_LIMITED",
            DeviceReplaced => "DEVICE_REPLACED",
            HeartbeatTimeout => "HEARTBEAT_TIMEOUT",
            Shutdown => "SHUTDOWN",
            Internal => "INTERNAL",
        }
    }

    /// HTTP status for REST error bodies, when the code can appear in REST.
    pub fn http_status(self) -> Option<u16> {
        use ErrorCode::*;
        match self {
            InvalidRequest | InvalidAction | PairCodeInvalid | UnsupportedVersion => Some(400),
            AuthRequired | AuthFailed => Some(401),
            Forbidden => Some(403),
            NotFound | SessionNotFound => Some(404),
            HostOffline | SessionBusy | PairCodeUsed => Some(409),
            PairCodeExpired => Some(410),
            PayloadTooLarge | FrameTooLarge => Some(413),
            PairAttemptsExceeded | RateLimited => Some(429),
            Internal => Some(500),
            // WS-only codes.
            UnsupportedType
            | InvalidFrame
            | UnsupportedAction
            | ActionFailed
            | DeviceReplaced
            | HeartbeatTimeout
            | Shutdown => None,
        }
    }

    /// WS close code when this error is fatal (per §10.2 "WS close（致命时）").
    ///
    /// `INVALID_FRAME` maps to `None`: a single bad frame is non-fatal; only
    /// 10 invalid frames within 10 s escalate to close 4003 (see
    /// `INVALID_FRAME_BURST`).
    pub fn ws_close(self) -> Option<u16> {
        use ErrorCode::*;
        match self {
            UnsupportedVersion => Some(close_code::UNSUPPORTED_VERSION),
            AuthRequired => Some(close_code::AUTH_REQUIRED),
            AuthFailed => Some(close_code::AUTH_FAILED),
            Forbidden => Some(close_code::FORBIDDEN),
            HostOffline => Some(close_code::HOST_OFFLINE),
            SessionBusy => Some(close_code::SESSION_BUSY),
            SessionNotFound => Some(close_code::SESSION_NOT_FOUND),
            PayloadTooLarge => Some(close_code::PAYLOAD_TOO_LARGE),
            FrameTooLarge => Some(close_code::FRAME_TOO_LARGE),
            RateLimited => Some(close_code::RATE_LIMITED),
            DeviceReplaced => Some(close_code::DEVICE_REPLACED),
            HeartbeatTimeout => Some(close_code::HEARTBEAT_TIMEOUT),
            Shutdown => Some(close_code::SHUTDOWN),
            Internal => Some(close_code::INTERNAL_ERROR),
            // Non-fatal or relay-internal codes without a dedicated close code.
            InvalidRequest
            | UnsupportedType
            | NotFound
            | InvalidFrame
            | InvalidAction
            | UnsupportedAction
            | ActionFailed
            | PairCodeInvalid
            | PairCodeExpired
            | PairCodeUsed
            | PairAttemptsExceeded => None,
        }
    }

    /// Whether a client may retry the operation after this error.
    pub fn retryable(self) -> bool {
        use ErrorCode::*;
        matches!(
            self,
            HostOffline
                | SessionBusy
                | InvalidFrame
                | ActionFailed
                | RateLimited
                | HeartbeatTimeout
                | Shutdown
                | Internal
        )
    }
}

impl core::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}
