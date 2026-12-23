//! SQLite persistence (rusqlite `bundled`): devices, pairing codes, pairings.

use std::sync::Mutex;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use rd_protocol::errors::ErrorCode;
use rd_protocol::envelope::rest_error_body;
use rd_protocol::PAIR_CODE_TTL_MS;

use crate::util::{now_ms, random_id, random_token, sha256_hex};

/// REST-layer error: HTTP status + protocol error code + message (§2.4).
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub code: ErrorCode,
    pub message: String,
}

impl ApiError {
    pub fn new(status: u16, code: ErrorCode, message: impl Into<String>) -> Self {
        ApiError {
            status,
            code,
            message: message.into(),
        }
    }
    /// HTTP status derived from the protocol table (§10.2).
    pub fn of(code: ErrorCode, message: impl Into<String>) -> Self {
        ApiError {
            status: code.http_status().unwrap_or(500),
            code,
            message: message.into(),
        }
    }
    pub fn body(&self) -> Value {
        rest_error_body(self.code, &self.message)
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        ApiError::of(ErrorCode::Internal, format!("store error: {e}"))
    }
}

#[derive(Debug, Clone)]
pub struct Device {
    pub id: String,
    pub role: String,
    pub name: String,
    pub platform: String,
}

#[derive(Debug, Clone)]
pub struct PairingRow {
    pub device_id: String,
    pub name: String,
    pub platform: String,
}

pub struct Store {
    conn: Mutex<Connection>,
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS devices (
  id TEXT PRIMARY KEY,
  role TEXT NOT NULL CHECK (role IN ('host','controller')),
  name TEXT NOT NULL,
  platform TEXT NOT NULL,
  token_hash TEXT NOT NULL UNIQUE,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS pairing_codes (
  code TEXT PRIMARY KEY,
  host_id TEXT NOT NULL,
  expires_at INTEGER NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  used_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_pairing_codes_host ON pairing_codes(host_id);
CREATE TABLE IF NOT EXISTS pairings (
  host_id TEXT NOT NULL,
  controller_id TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (host_id, controller_id)
);
"#;

impl Store {
    pub fn open(path: &str) -> Result<Store, ApiError> {
        let conn = Connection::open(path)?;
        Store::init(conn)
    }

    pub fn open_in_memory() -> Result<Store, ApiError> {
        let conn = Connection::open_in_memory()?;
        Store::init(conn)
    }

    fn init(conn: Connection) -> Result<Store, ApiError> {
        conn.busy_timeout(Duration::from_millis(2000))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Store {
            conn: Mutex::new(conn),
        })
    }

    pub fn device_count(&self) -> i64 {
        let c = self.conn.lock().unwrap();
        c.query_row("SELECT COUNT(*) FROM devices", [], |r| r.get(0))
            .unwrap_or(0)
    }

    /// Register a host device; returns `(device, plaintext_token)`. Only the sha256 of
    /// the token is persisted.
    pub fn register_host(&self, name: &str, platform: &str) -> Result<(Device, String), ApiError> {
        let id = random_id("dev_");
        let token = random_token();
        let c = self.conn.lock().unwrap();
        c.execute(
            "INSERT INTO devices (id, role, name, platform, token_hash, created_at) VALUES (?1,'host',?2,?3,?4,?5)",
            params![id, name, platform, sha256_hex(&token), now_ms() as i64],
        )?;
        Ok((
            Device {
                id,
                role: "host".into(),
                name: name.to_string(),
                platform: platform.to_string(),
            },
            token,
        ))
    }

    /// REST bearer auth: look a device up by the sha256 of the presented token.
    pub fn auth_bearer(&self, token: &str) -> Option<Device> {
        if !token.starts_with("rdt_") {
            return None;
        }
        let hash = sha256_hex(token);
        let c = self.conn.lock().unwrap();
        c.query_row(
            "SELECT id, role, name, platform FROM devices WHERE token_hash = ?1",
            params![hash],
            |r| {
                Ok(Device {
                    id: r.get(0)?,
                    role: r.get(1)?,
                    name: r.get(2)?,
                    platform: r.get(3)?,
                })
            },
        )
        .optional()
        .ok()
        .flatten()
    }

    /// WS `hello` auth: device id + token must both match.
    pub fn verify_token(&self, device_id: &str, token: &str) -> Option<Device> {
        if !token.starts_with("rdt_") {
            return None;
        }
        let hash = sha256_hex(token);
        let c = self.conn.lock().unwrap();
        c.query_row(
            "SELECT id, role, name, platform FROM devices WHERE id = ?1 AND token_hash = ?2",
            params![device_id, hash],
            |r| {
                Ok(Device {
                    id: r.get(0)?,
                    role: r.get(1)?,
                    name: r.get(2)?,
                    platform: r.get(3)?,
                })
            },
        )
        .optional()
        .ok()
        .flatten()
    }

    pub fn device(&self, id: &str) -> Option<Device> {
        let c = self.conn.lock().unwrap();
        c.query_row(
            "SELECT id, role, name, platform FROM devices WHERE id = ?1",
            params![id],
            |r| {
                Ok(Device {
                    id: r.get(0)?,
                    role: r.get(1)?,
                    name: r.get(2)?,
                    platform: r.get(3)?,
                })
            },
        )
        .optional()
        .ok()
        .flatten()
    }

    /// Rotate a host token (invalidates the previous one immediately).
    pub fn rotate_token(&self, device_id: &str) -> Result<Option<String>, ApiError> {
        let token = random_token();
        let c = self.conn.lock().unwrap();
        let n = c.execute(
            "UPDATE devices SET token_hash = ?1 WHERE id = ?2 AND role = 'host'",
            params![sha256_hex(&token), device_id],
        )?;
        Ok(if n == 1 { Some(token) } else { None })
    }

    /// Create a 6-digit pairing code for a host; invalidates the host's previous unused codes.
    pub fn create_pair_code(&self, host_id: &str) -> Result<(String, u64), ApiError> {
        let now = now_ms();
        let expires_at = now + PAIR_CODE_TTL_MS;
        let mut c = self.conn.lock().unwrap();
        let tx = c.transaction()?;
        tx.execute(
            "DELETE FROM pairing_codes WHERE host_id = ?1 AND used_at IS NULL",
            params![host_id],
        )?;
        let mut last_err: Option<rusqlite::Error> = None;
        for _ in 0..16 {
            // CSPRNG uniform 000000..=999999.
            let b = crate::util::rand_bytes(4);
            let n = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) % 1_000_000;
            let code = format!("{n:06}");
            match tx.execute(
                "INSERT INTO pairing_codes (code, host_id, expires_at, attempts, used_at) VALUES (?1,?2,?3,0,NULL)",
                params![code, host_id, expires_at as i64],
            ) {
                Ok(_) => {
                    tx.commit()?;
                    return Ok((code, expires_at));
                }
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err
            .map(ApiError::from)
            .unwrap_or_else(|| ApiError::of(ErrorCode::Internal, "could not allocate pairing code")))
    }

    /// Claim a pairing code as a controller: creates the controller device, marks the code
    /// used and records the pairing atomically.
    pub fn claim_pair_code(
        &self,
        code: &str,
        controller_name: &str,
        controller_platform: &str,
    ) -> Result<(Device, String, Device), ApiError> {
        let now = now_ms() as i64;
        let mut c = self.conn.lock().unwrap();
        let tx = c.transaction()?;
        let row: Option<(String, i64, i64, Option<i64>)> = tx
            .query_row(
                "SELECT host_id, expires_at, attempts, used_at FROM pairing_codes WHERE code = ?1",
                params![code],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let (host_id, expires_at, attempts, used_at) = match row {
            Some(r) => r,
            None => {
                return Err(ApiError::of(
                    ErrorCode::PairCodeInvalid,
                    "pairing code is incorrect",
                ))
            }
        };
        if used_at.is_some() {
            return Err(ApiError::of(ErrorCode::PairCodeUsed, "pairing code already used"));
        }
        if attempts >= 5 {
            return Err(ApiError::of(
                ErrorCode::PairAttemptsExceeded,
                "pairing code invalidated after too many attempts",
            ));
        }
        if expires_at <= now {
            return Err(ApiError::of(ErrorCode::PairCodeExpired, "pairing code expired"));
        }
        let host = tx
            .query_row(
                "SELECT id, role, name, platform FROM devices WHERE id = ?1",
                params![host_id],
                |r| {
                    Ok(Device {
                        id: r.get(0)?,
                        role: r.get(1)?,
                        name: r.get(2)?,
                        platform: r.get(3)?,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| ApiError::of(ErrorCode::Internal, "host vanished"))?;

        let controller_id = random_id("ctl_");
        let token = random_token();
        tx.execute(
            "INSERT INTO devices (id, role, name, platform, token_hash, created_at) VALUES (?1,'controller',?2,?3,?4,?5)",
            params![controller_id, controller_name, controller_platform, sha256_hex(&token), now],
        )?;
        tx.execute(
            "UPDATE pairing_codes SET used_at = ?1 WHERE code = ?2",
            params![now, code],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO pairings (host_id, controller_id, created_at) VALUES (?1,?2,?3)",
            params![host_id, controller_id, now],
        )?;
        tx.commit()?;
        Ok((
            Device {
                id: controller_id,
                role: "controller".into(),
                name: controller_name.to_string(),
                platform: controller_platform.to_string(),
            },
            token,
            host,
        ))
    }

    pub fn is_paired(&self, host_id: &str, controller_id: &str) -> bool {
        let c = self.conn.lock().unwrap();
        let n: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM pairings WHERE host_id = ?1 AND controller_id = ?2",
                params![host_id, controller_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        n > 0
    }

    pub fn list_pairings(&self, controller_id: &str) -> Vec<PairingRow> {
        let c = self.conn.lock().unwrap();
        let mut stmt = match c.prepare(
            "SELECT d.id, d.name, d.platform FROM pairings p JOIN devices d ON d.id = p.host_id WHERE p.controller_id = ?1 ORDER BY p.created_at",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows = stmt.query_map(params![controller_id], |r| {
            Ok(PairingRow {
                device_id: r.get(0)?,
                name: r.get(1)?,
                platform: r.get(2)?,
            })
        });
        match rows {
            Ok(it) => it.filter_map(|r| r.ok()).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Remove one pairing; returns true when a row was deleted.
    pub fn unpair(&self, controller_id: &str, host_id: &str) -> bool {
        let c = self.conn.lock().unwrap();
        c.execute(
            "DELETE FROM pairings WHERE host_id = ?1 AND controller_id = ?2",
            params![host_id, controller_id],
        )
        .map(|n| n > 0)
        .unwrap_or(false)
    }
}

/// REST error JSON for a 401/403 etc. helper used by HTTP handlers.
pub fn auth_error(code: ErrorCode, msg: &str) -> Value {
    json!({"error": {"code": code.as_str(), "message": msg, "retryable": code.retryable()}})
}
