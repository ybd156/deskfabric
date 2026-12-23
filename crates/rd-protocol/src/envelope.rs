//! JSON message envelope (PROTOCOL.md §5.2).

use serde_json::{json, Map, Value};

use crate::errors::ErrorCode;

/// Parsed text-frame envelope.
#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    pub msg_type: String,
    pub id: Option<String>,
    pub session_id: Option<String>,
    pub ts: Option<i64>,
    pub payload: Value,
}

/// Envelope parse failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvelopeError {
    /// Not valid JSON (→ PROTOCOL_ERROR, fatal 4003).
    InvalidJson(String),
    /// Top-level JSON value is not an object (→ PROTOCOL_ERROR, fatal 4003).
    NotObject,
    /// `type` missing or empty (→ INVALID_REQUEST, non-fatal).
    MissingType,
    /// `type` is not a string.
    InvalidType,
    /// `id` is not a 1..=32 char string.
    InvalidId,
    /// `session_id` is not a non-empty string.
    InvalidSessionId,
    /// `ts` is not an integer.
    InvalidTs,
    /// `payload` is present but not an object.
    PayloadNotObject,
}

impl EnvelopeError {
    /// The wire error code for this failure.
    ///
    /// The protocol has no `PROTOCOL_ERROR` *error code* (4003 is only a close
    /// code): malformed JSON still replies `INVALID_REQUEST` and then closes
    /// the connection with 4003 (`fatal() == true`).
    pub fn code(&self) -> ErrorCode {
        ErrorCode::InvalidRequest
    }

    /// True when the enclosing WS connection must be closed (4003).
    pub fn fatal(&self) -> bool {
        matches!(self, EnvelopeError::InvalidJson(_) | EnvelopeError::NotObject)
    }

    pub fn message(&self) -> String {
        match self {
            EnvelopeError::InvalidJson(e) => format!("invalid JSON: {e}"),
            EnvelopeError::NotObject => "envelope is not a JSON object".to_string(),
            EnvelopeError::MissingType => "missing or empty 'type'".to_string(),
            EnvelopeError::InvalidType => "'type' must be a string".to_string(),
            EnvelopeError::InvalidId => "'id' must be a 1..=32 char string".to_string(),
            EnvelopeError::InvalidSessionId => "'session_id' must be a non-empty string".to_string(),
            EnvelopeError::InvalidTs => "'ts' must be an integer".to_string(),
            EnvelopeError::PayloadNotObject => "'payload' must be an object".to_string(),
        }
    }
}

impl core::fmt::Display for EnvelopeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for EnvelopeError {}

impl Envelope {
    /// Parse a WS text frame. Missing `payload` is treated as `{}` (§5.2).
    pub fn parse(text: &str) -> Result<Envelope, EnvelopeError> {
        let value: Value =
            serde_json::from_str(text).map_err(|e| EnvelopeError::InvalidJson(e.to_string()))?;
        let obj = value.as_object().ok_or(EnvelopeError::NotObject)?;

        let msg_type = match obj.get("type") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            Some(Value::String(_)) | None => return Err(EnvelopeError::MissingType),
            Some(_) => return Err(EnvelopeError::InvalidType),
        };
        let id = match obj.get("id") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if (1..=32).contains(&s.chars().count()) => Some(s.clone()),
            Some(_) => return Err(EnvelopeError::InvalidId),
        };
        let session_id = match obj.get("session_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(_) => return Err(EnvelopeError::InvalidSessionId),
        };
        let ts = match obj.get("ts") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_i64().ok_or(EnvelopeError::InvalidTs)?),
        };
        let payload = match obj.get("payload") {
            None | Some(Value::Null) => Value::Object(Map::new()),
            Some(v @ Value::Object(_)) => v.clone(),
            Some(_) => return Err(EnvelopeError::PayloadNotObject),
        };

        Ok(Envelope {
            msg_type,
            id,
            session_id,
            ts,
            payload,
        })
    }

    /// Serialise to a compact JSON string suitable for a WS text frame.
    pub fn to_json(&self) -> String {
        let mut obj = Map::new();
        obj.insert("type".into(), Value::String(self.msg_type.clone()));
        if let Some(id) = &self.id {
            obj.insert("id".into(), Value::String(id.clone()));
        }
        if let Some(sid) = &self.session_id {
            obj.insert("session_id".into(), Value::String(sid.clone()));
        }
        if let Some(ts) = self.ts {
            obj.insert("ts".into(), Value::from(ts));
        }
        obj.insert("payload".into(), self.payload.clone());
        Value::Object(obj).to_string()
    }

    /// Convenience constructor without id/session.
    pub fn new(msg_type: &str, payload: Value) -> Self {
        Envelope {
            msg_type: msg_type.to_string(),
            id: None,
            session_id: None,
            ts: None,
            payload,
        }
    }

    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    pub fn with_session(mut self, sid: impl Into<String>) -> Self {
        self.session_id = Some(sid.into());
        self
    }

    /// Build an `error` frame per §2.4.
    pub fn error(code: ErrorCode, message: &str, reference: Option<&str>) -> Self {
        let mut payload = Map::new();
        payload.insert("code".into(), Value::String(code.as_str().to_string()));
        payload.insert("message".into(), Value::String(message.to_string()));
        payload.insert("retryable".into(), Value::Bool(code.retryable()));
        if let Some(r) = reference {
            payload.insert("ref".into(), Value::String(r.to_string()));
        }
        Envelope::new("error", Value::Object(payload))
    }
}

/// Build the `{"code","message","retryable"}` body used by REST errors (§2.4).
pub fn rest_error_body(code: ErrorCode, message: &str) -> Value {
    json!({
        "error": {"code": code.as_str(), "message": message, "retryable": code.retryable()}
    })
}
