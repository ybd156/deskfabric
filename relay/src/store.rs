//! SQLite persistence (SECURITY.md §7, ARCHITECTURE.md §7).
//!
//! Frozen tables: `devices`, `controllers`, `pair_codes`, `pairings`, `audit_log`.
//! Tokens and pairing codes are never stored in plaintext: only `sha256(token)`
//! is persisted. The 6-digit pairing code is stored as-is (needed for lookup)
//! and is short-lived (TTL 300 s).

use std::sync::Mutex;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use rd_protocol::ErrorCode;

use crate::util::{self, Clock};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS devices (
  device_id      TEXT PRIMARY KEY,
  name           TEXT NOT NULL,
  platform       TEXT NOT NULL CHECK (platform IN ('windows','android_phone','android_tv')),
  client_version TEXT NOT NULL DEFAULT '',
  token_hash     TEXT NOT NULL UNIQUE,
  created_at     INTEGER NOT NULL,
  last_seen_at   INTEGER,
  revoked_at     INTEGER
);

CREATE TABLE IF NOT EXISTS controllers (
  controller_id TEXT PRIMARY KEY,
  name          TEXT NOT NULL,
  platform      TEXT NOT NULL CHECK (platform IN ('web','ios','windows','android','android_tv')),
  token_hash    TEXT NOT NULL UNIQUE,
  created_at    INTEGER NOT NULL,
  last_seen_at  INTEGER,
  revoked_at    INTEGER
);

CREATE TABLE IF NOT EXISTS pair_codes (
  code_id        INTEGER PRIMARY KEY AUTOINCREMENT,
  device_id      TEXT NOT NULL,
  code           TEXT NOT NULL,
  expires_at     INTEGER NOT NULL,
  attempts       INTEGER NOT NULL DEFAULT 0,
  created_at     INTEGER NOT NULL,
  used_at        INTEGER,
  invalidated_at INTEGER
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_pair_codes_active
  ON pair_codes(code) WHERE used_at IS NULL AND invalidated_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_pair_codes_device ON pair_codes(device_id);

CREATE TABLE IF NOT EXISTS pairings (
  controller_id TEXT NOT NULL,
  device_id     TEXT NOT NULL,
  created_at    INTEGER NOT NULL,
  PRIMARY KEY (controller_id, device_id)
);
CREATE INDEX IF NOT EXISTS idx_pairings_device ON pairings(device_id);

CREATE TABLE IF NOT EXISTS users (
  user_id       TEXT PRIMARY KEY,
  username      TEXT NOT NULL UNIQUE,
  password_hash TEXT NOT NULL,
  created_at    INTEGER NOT NULL,
  disabled_at   INTEGER,
  role          TEXT NOT NULL DEFAULT 'user'
);

CREATE TABLE IF NOT EXISTS user_sessions (
  token_hash   TEXT PRIMARY KEY,
  user_id      TEXT NOT NULL,
  created_at   INTEGER NOT NULL,
  expires_at   INTEGER NOT NULL,
  last_used_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_user_sessions_user ON user_sessions(user_id);

CREATE TABLE IF NOT EXISTS audit_log (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  ts         INTEGER NOT NULL,
  event      TEXT NOT NULL,
  actor_type TEXT NOT NULL,
  actor_id   TEXT,
  peer_id    TEXT,
  ip         TEXT,
  detail     TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX IF NOT EXISTS idx_audit_ts ON audit_log(ts);
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub device_id: String,
    pub name: String,
    pub platform: String,
    pub client_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Controller {
    pub controller_id: String,
    pub name: String,
    pub platform: String,
    /// Owning relay account (`None` = anonymous / legacy controller).
    pub user_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub user_id: String,
    pub username: String,
    pub created_at: u64,
    /// `"admin"` or `"user"`.
    pub role: String,
}

impl User {
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }
}

#[derive(Debug, Clone)]
pub struct AccountDeviceRow {
    pub device_id: String,
    pub name: String,
    pub platform: String,
    pub client_version: String,
    pub last_seen_at: Option<u64>,
    pub created_at: u64,
    pub paired_controllers: i64,
}

#[derive(Debug, Clone)]
pub struct AdminUserRow {
    pub user_id: String,
    pub username: String,
    pub role: String,
    pub disabled: bool,
    pub created_at: u64,
    pub devices: i64,
    pub controllers: i64,
}

#[derive(Debug, Clone)]
pub struct AdminDeviceRow {
    pub device_id: String,
    pub name: String,
    pub platform: String,
    pub client_version: String,
    pub last_seen_at: Option<u64>,
    pub created_at: u64,
    pub owner_user_id: Option<String>,
    pub owner_username: Option<String>,
}

/// Account-owned host as listed by the admin endpoints.
#[derive(Debug, Clone)]
pub struct AccountHostRow {
    pub device_id: String,
    pub name: String,
    pub platform: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateUserError {
    /// Username already exists (UNIQUE constraint).
    Taken,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    Host(Host),
    Controller(Controller),
}

impl Principal {
    pub fn role(&self) -> &'static str {
        match self {
            Principal::Host(_) => "host",
            Principal::Controller(_) => "controller",
        }
    }
    pub fn id(&self) -> &str {
        match self {
            Principal::Host(h) => &h.device_id,
            Principal::Controller(c) => &c.controller_id,
        }
    }
    pub fn platform(&self) -> &str {
        match self {
            Principal::Host(h) => &h.platform,
            Principal::Controller(c) => &c.platform,
        }
    }
    pub fn name(&self) -> &str {
        match self {
            Principal::Host(h) => &h.name,
            Principal::Controller(c) => &c.name,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HostPairing {
    pub controller_id: String,
    pub name: String,
    pub platform: String,
    pub paired_at: u64,
}

#[derive(Debug, Clone)]
pub struct ControllerPairing {
    pub device_id: String,
    pub name: String,
    pub platform: String,
    pub paired_at: u64,
}

#[derive(Debug, Clone)]
pub struct Claimed {
    pub controller: Controller,
    pub controller_token: String,
    pub host: Host,
}

#[derive(Debug, Clone)]
pub struct AuditEntry {
    pub id: i64,
    pub ts: u64,
    pub event: String,
    pub actor_type: String,
    pub actor_id: Option<String>,
    pub peer_id: Option<String>,
    pub ip: Option<String>,
    pub detail: Value,
}

pub struct Store {
    conn: Mutex<Connection>,
    clock: Clock,
}

fn row_host(r: &rusqlite::Row<'_>) -> rusqlite::Result<Host> {
    Ok(Host {
        device_id: r.get(0)?,
        name: r.get(1)?,
        platform: r.get(2)?,
        client_version: r.get(3)?,
    })
}

fn row_controller(r: &rusqlite::Row<'_>) -> rusqlite::Result<Controller> {
    Ok(Controller {
        controller_id: r.get(0)?,
        name: r.get(1)?,
        platform: r.get(2)?,
        user_id: r.get(3)?,
    })
}

fn row_user(r: &rusqlite::Row<'_>) -> rusqlite::Result<User> {
    Ok(User {
        user_id: r.get(0)?,
        username: r.get(1)?,
        created_at: r.get::<_, i64>(2)? as u64,
        role: r.get(3)?,
    })
}

impl Store {
    pub fn open(path: &str) -> Result<Store, String> {
        Self::open_with_clock(path, util::system_clock())
    }

    pub fn open_with_clock(path: &str, clock: Clock) -> Result<Store, String> {
        if let Some(parent) = std::path::Path::new(path).parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("create db dir {}: {e}", parent.display()))?;
            }
        }
        let conn = Connection::open(path).map_err(|e| format!("open db {path}: {e}"))?;
        Self::init(conn, clock).map_err(|e| format!("init db {path}: {e}"))
    }

    pub fn open_in_memory(clock: Clock) -> Result<Store, String> {
        let conn = Connection::open_in_memory().map_err(|e| format!("open in-memory db: {e}"))?;
        Self::init(conn, clock).map_err(|e| format!("init in-memory db: {e}"))
    }

    fn init(conn: Connection, clock: Clock) -> Result<Store, rusqlite::Error> {
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;")?;

        // Detect a database left over from the t14 PoC (different `devices` schema).
        let has_devices: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='devices'",
            [],
            |r| r.get(0),
        )?;
        if has_devices > 0 {
            let mut stmt = conn.prepare("PRAGMA table_info(devices)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<Result<_, _>>()?;
            if !cols.iter().any(|c| c == "client_version") {
                return Err(rusqlite::Error::InvalidParameterName(
                    "legacy PoC schema detected (devices table lacks client_version); \
                     delete the old PoC database or point RELAY_DB_PATH at a new file"
                        .to_string(),
                ));
            }
        }

        conn.execute_batch(SCHEMA)?;
        // Older databases were created when the controllers CHECK constraint
        // did not include `android_tv`. SQLite cannot ALTER a CHECK constraint,
        // so rebuild that one table in place when needed (no FKs reference it).
        let controllers_sql: String = conn.query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='controllers'",
            [],
            |r| r.get(0),
        )?;
        if !controllers_sql.contains("android_tv") {
            conn.execute_batch(
                "PRAGMA foreign_keys=OFF;
                 BEGIN IMMEDIATE;
                 ALTER TABLE controllers RENAME TO controllers_legacy;
                 CREATE TABLE controllers (
                   controller_id TEXT PRIMARY KEY,
                   name          TEXT NOT NULL,
                   platform      TEXT NOT NULL CHECK (platform IN ('web','ios','windows','android','android_tv')),
                   token_hash    TEXT NOT NULL UNIQUE,
                   created_at    INTEGER NOT NULL,
                   last_seen_at  INTEGER,
                   revoked_at    INTEGER
                 );
                 INSERT INTO controllers (controller_id, name, platform, token_hash, created_at, last_seen_at, revoked_at)
                   SELECT controller_id, name, platform, token_hash, created_at, last_seen_at, revoked_at FROM controllers_legacy;
                 DROP TABLE controllers_legacy;
                 COMMIT;
                 PRAGMA foreign_keys=ON;",
            )?;
        }
        // Account ownership columns: older databases have neither column.
        // NULL = legacy / unowned host or controller.
        for table in ["devices", "controllers"] {
            let has_user: bool = {
                let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
                let cols: Vec<String> = stmt
                    .query_map([], |r| r.get::<_, String>(1))?
                    .collect::<Result<_, _>>()?;
                cols.iter().any(|c| c == "user_id")
            };
            if !has_user {
                conn.execute(&format!("ALTER TABLE {table} ADD COLUMN user_id TEXT"), [])?;
            }
        }
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_devices_user ON devices(user_id);
             CREATE INDEX IF NOT EXISTS idx_controllers_user ON controllers(user_id);",
        )?;
        // Account roles: older databases lack `users.role`.
        let has_role: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(users)")?;
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<Result<_, _>>()?;
            cols.iter().any(|c| c == "role")
        };
        if !has_role {
            conn.execute(
                "ALTER TABLE users ADD COLUMN role TEXT NOT NULL DEFAULT 'user'",
                [],
            )?;
        }
        // Migrate: an existing database with accounts but no admin promotes its
        // earliest registered user to admin.
        let admin_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM users WHERE role = 'admin'",
            [],
            |r| r.get(0),
        )?;
        if admin_count == 0 {
            let _ = conn.execute(
                "UPDATE users SET role = 'admin' WHERE user_id = \
                 (SELECT user_id FROM users ORDER BY created_at ASC, rowid ASC LIMIT 1)",
                [],
            );
        }
        Ok(Store {
            conn: Mutex::new(conn),
            clock,
        })
    }

    pub fn clock(&self) -> Clock {
        self.clock.clone()
    }

    // ---- accounts ---------------------------------------------------------

    /// Create an account. `username` must already be normalised and
    /// `password_hash` an Argon2 PHC string.
    pub fn create_user(
        &self,
        username: &str,
        password_hash: &str,
        role: &str,
    ) -> Result<User, CreateUserError> {
        let now = (self.clock)() as i64;
        let user_id = util::random_id("usr_");
        let conn = self.conn.lock().unwrap();
        let res = conn.execute(
            "INSERT INTO users (user_id, username, password_hash, created_at, role) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![user_id, username, password_hash, now, role],
        );
        match res {
            Ok(_) => Ok(User {
                user_id,
                username: username.to_string(),
                created_at: now as u64,
                role: role.to_string(),
            }),
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                Err(CreateUserError::Taken)
            }
            Err(_) => Err(CreateUserError::Internal),
        }
    }

    pub fn count_users(&self) -> i64 {
        let conn = self.conn.lock().unwrap();
        conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
            .unwrap_or(0)
    }

    pub fn has_admin(&self) -> bool {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM users WHERE role = 'admin')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false)
    }

    /// `(user, password_hash, disabled)` for a normalised username.
    pub fn get_user_credentials(&self, username: &str) -> Option<(User, String, bool)> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT user_id, username, created_at, role, password_hash, disabled_at \
             FROM users WHERE username = ?1",
            params![username],
            |r| {
                let disabled_at: Option<i64> = r.get(5)?;
                Ok((
                    User {
                        user_id: r.get(0)?,
                        username: r.get(1)?,
                        created_at: r.get::<_, i64>(2)? as u64,
                        role: r.get(3)?,
                    },
                    r.get::<_, String>(4)?,
                    disabled_at.is_some(),
                ))
            },
        )
        .optional()
        .ok()
        .flatten()
    }

    pub fn create_user_session(&self, user_id: &str, token_hash: &str, expires_at: u64) -> bool {
        let now = (self.clock)() as i64;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO user_sessions (token_hash, user_id, created_at, expires_at) \
             VALUES (?1, ?2, ?3, ?4)",
            params![token_hash, user_id, now, expires_at as i64],
        )
        .map(|n| n == 1)
        .unwrap_or(false)
    }

    /// Resolve an account session token (`rdu_...`) to its user. Expired
    /// sessions and disabled accounts resolve to `None`.
    pub fn resolve_user_session(&self, token: &str) -> Option<User> {
        if token.is_empty() || token.len() > 512 {
            return None;
        }
        let now = (self.clock)() as i64;
        let hash = util::sha256_hex(token);
        let conn = self.conn.lock().unwrap();
        let user: Option<User> = conn
            .query_row(
                "SELECT u.user_id, u.username, u.created_at, u.role FROM user_sessions s \
                 JOIN users u ON u.user_id = s.user_id \
                 WHERE s.token_hash = ?1 AND s.expires_at > ?2 AND u.disabled_at IS NULL",
                params![hash, now],
                row_user,
            )
            .optional()
            .ok()
            .flatten();
        if user.is_some() {
            let _ = conn.execute(
                "UPDATE user_sessions SET last_used_at = ?1 WHERE token_hash = ?2",
                params![now, hash],
            );
        }
        user
    }

    pub fn delete_user_session(&self, token: &str) -> bool {
        let hash = util::sha256_hex(token);
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM user_sessions WHERE token_hash = ?1",
            params![hash],
        )
        .map(|n| n > 0)
        .unwrap_or(false)
    }

    pub fn count_hosts_for_user(&self, user_id: &str) -> i64 {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT COUNT(*) FROM devices WHERE user_id = ?1 AND revoked_at IS NULL",
            params![user_id],
            |r| r.get(0),
        )
        .unwrap_or(0)
    }

    /// Active (unrevoked) hosts owned by `user_id`, newest first is not required:
    /// ordering is applied by the caller.
    pub fn list_account_hosts(&self, user_id: &str) -> Vec<AccountHostRow> {
        let conn = self.conn.lock().unwrap();
        let mut out = Vec::new();
        let Ok(mut stmt) = conn.prepare(
            "SELECT device_id, name, platform FROM devices \
             WHERE user_id = ?1 AND revoked_at IS NULL",
        ) else {
            return out;
        };
        if let Ok(rows) = stmt.query_map(params![user_id], |r| {
            Ok(AccountHostRow {
                device_id: r.get(0)?,
                name: r.get(1)?,
                platform: r.get(2)?,
            })
        }) {
            out.extend(rows.flatten());
        }
        out
    }

    /// Hosts of an account with their pairing/online-relevant metadata.
    pub fn list_account_devices(&self, user_id: &str) -> Vec<AccountDeviceRow> {
        let conn = self.conn.lock().unwrap();
        let mut out = Vec::new();
        let Ok(mut stmt) = conn.prepare(
            "SELECT d.device_id, d.name, d.platform, d.client_version, d.last_seen_at, d.created_at, \
                    (SELECT COUNT(*) FROM pairings p JOIN controllers c ON c.controller_id = p.controller_id \
                     WHERE p.device_id = d.device_id AND c.revoked_at IS NULL) \
             FROM devices d WHERE d.user_id = ?1 AND d.revoked_at IS NULL",
        ) else {
            return out;
        };
        if let Ok(rows) = stmt.query_map(params![user_id], |r| {
            Ok(AccountDeviceRow {
                device_id: r.get(0)?,
                name: r.get(1)?,
                platform: r.get(2)?,
                client_version: r.get(3)?,
                last_seen_at: r.get::<_, Option<i64>>(4)?.map(|v| v as u64),
                created_at: r.get::<_, i64>(5)? as u64,
                paired_controllers: r.get(6)?,
            })
        }) {
            out.extend(rows.flatten());
        }
        out
    }

    /// Owning account of an active (unrevoked) host, if any.
    pub fn device_owner_user_id(&self, device_id: &str) -> Option<String> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT user_id FROM devices WHERE device_id = ?1 AND revoked_at IS NULL",
            params![device_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
        .ok()
        .flatten()
        .flatten()
    }

    /// Create a controller bound to `user_id`, or rotate the token of the
    /// account's existing unrevoked controller identified by `controller_id`.
    ///
    /// Identity is the server-generated `ctl_…` id, never the display name: a
    /// client that lost its token and re-presents its stored `controller_id`
    /// keeps the same controller row; a missing/unknown/foreign `controller_id`
    /// always creates a new row (names may repeat freely).
    pub fn create_or_rotate_controller_for_user(
        &self,
        user_id: &str,
        controller_id: Option<&str>,
        name: &str,
        platform: &str,
    ) -> Result<(Controller, String), ErrorCode> {
        let now = (self.clock)() as i64;
        let mut guard = self.conn.lock().unwrap();
        let tx = guard.transaction().map_err(|_| ErrorCode::Internal)?;
        let existing: Option<String> = match controller_id {
            Some(cid) if !cid.is_empty() => tx
                .query_row(
                    "SELECT controller_id FROM controllers \
                     WHERE controller_id = ?1 AND user_id = ?2 AND revoked_at IS NULL",
                    params![cid, user_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|_| ErrorCode::Internal)?,
            _ => None,
        };
        let token = util::random_token();
        if let Some(controller_id) = existing {
            let n = tx
                .execute(
                    "UPDATE controllers SET token_hash = ?1, name = ?2, platform = ?3 \
                     WHERE controller_id = ?4 AND revoked_at IS NULL",
                    params![util::sha256_hex(&token), name, platform, controller_id],
                )
                .map_err(|_| ErrorCode::Internal)?;
            if n == 1 {
                tx.commit().map_err(|_| ErrorCode::Internal)?;
                return Ok((
                    Controller {
                        controller_id,
                        name: name.to_string(),
                        platform: platform.to_string(),
                        user_id: Some(user_id.to_string()),
                    },
                    token,
                ));
            }
        }
        let controller_id = util::random_id("ctl_");
        tx.execute(
            "INSERT INTO controllers (controller_id, name, platform, token_hash, created_at, user_id) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                controller_id,
                name,
                platform,
                util::sha256_hex(&token),
                now,
                user_id
            ],
        )
        .map_err(|_| ErrorCode::Internal)?;
        tx.commit().map_err(|_| ErrorCode::Internal)?;
        Ok((
            Controller {
                controller_id,
                name: name.to_string(),
                platform: platform.to_string(),
                user_id: Some(user_id.to_string()),
            },
            token,
        ))
    }

    /// Revoke an active device that belongs to `user_id`. Returns the controller
    /// IDs that were paired with it (empty when none) or `None` when the device
    /// does not exist, belongs to another account, or is already revoked.
    pub fn revoke_device_for_user(&self, user_id: &str, device_id: &str) -> Option<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let owned: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM devices WHERE device_id = ?1 AND user_id = ?2 AND revoked_at IS NULL)",
                params![device_id, user_id],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(false);
        if !owned {
            return None;
        }
        self.revoke_device_inner(&conn, device_id)
    }

    /// Revoke any active device (admin path; no ownership check).
    pub fn revoke_device(&self, device_id: &str) -> Option<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM devices WHERE device_id = ?1 AND revoked_at IS NULL)",
                params![device_id],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(false);
        if !exists {
            return None;
        }
        self.revoke_device_inner(&conn, device_id)
    }

    /// Revoke the device token, drop its pairings and unused pairing codes.
    /// Returns the controller IDs it had been paired with.
    fn revoke_device_inner(&self, conn: &Connection, device_id: &str) -> Option<Vec<String>> {
        let now = (self.clock)() as i64;
        let mut paired: Vec<String> = Vec::new();
        if let Ok(mut stmt) =
            conn.prepare("SELECT controller_id FROM pairings WHERE device_id = ?1")
        {
            if let Ok(rows) = stmt.query_map(params![device_id], |r| r.get::<_, String>(0)) {
                paired.extend(rows.flatten());
            }
        }
        conn.execute(
            "UPDATE devices SET revoked_at = ?1 WHERE device_id = ?2 AND revoked_at IS NULL",
            params![now, device_id],
        )
        .ok()?;
        let _ = conn.execute("DELETE FROM pairings WHERE device_id = ?1", params![device_id]);
        let _ = conn.execute(
            "DELETE FROM pair_codes WHERE device_id = ?1 AND used_at IS NULL",
            params![device_id],
        );
        Some(paired)
    }

    // ---- devices ---------------------------------------------------------

    pub fn register_host(
        &self,
        name: &str,
        platform: &str,
        client_version: &str,
    ) -> Result<(Host, String), ErrorCode> {
        self.register_host_for_user(name, platform, client_version, None)
    }

    /// Register a host, optionally owned by a relay account.
    pub fn register_host_for_user(
        &self,
        name: &str,
        platform: &str,
        client_version: &str,
        user_id: Option<&str>,
    ) -> Result<(Host, String), ErrorCode> {
        let now = (self.clock)() as i64;
        let device_id = util::random_id("dev_");
        let token = util::random_token();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO devices (device_id, name, platform, client_version, token_hash, created_at, user_id) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![device_id, name, platform, client_version, util::sha256_hex(&token), now, user_id],
        )
        .map_err(|_| ErrorCode::Internal)?;
        Ok((
            Host {
                device_id,
                name: name.to_string(),
                platform: platform.to_string(),
                client_version: client_version.to_string(),
            },
            token,
        ))
    }

    pub fn rotate_token(&self, host_id: &str) -> Option<String> {
        let token = util::random_token();
        let conn = self.conn.lock().unwrap();
        let n = conn
            .execute(
                "UPDATE devices SET token_hash = ?1 WHERE device_id = ?2 AND revoked_at IS NULL",
                params![util::sha256_hex(&token), host_id],
            )
            .ok()?;
        if n == 1 {
            Some(token)
        } else {
            None
        }
    }

    /// Resolve a bearer token to its principal (host or controller).
    pub fn auth_token(&self, token: &str) -> Option<Principal> {
        if token.is_empty() || token.len() > 512 {
            return None;
        }
        let hash = util::sha256_hex(token);
        let conn = self.conn.lock().unwrap();
        let host: Option<Host> = conn
            .query_row(
                "SELECT device_id, name, platform, client_version FROM devices \
                 WHERE token_hash = ?1 AND revoked_at IS NULL",
                params![hash],
                row_host,
            )
            .optional()
            .ok()
            .flatten();
        if let Some(h) = host {
            return Some(Principal::Host(h));
        }
        conn.query_row(
            "SELECT controller_id, name, platform, user_id FROM controllers \
             WHERE token_hash = ?1 AND revoked_at IS NULL",
            params![hash],
            row_controller,
        )
        .optional()
        .ok()
        .flatten()
        .map(Principal::Controller)
    }

    /// Verify `token` belongs to the principal identified by `role` + `id`.
    pub fn verify_identity(&self, role: &str, id: &str, token: &str) -> Option<Principal> {
        if id.is_empty() || token.is_empty() || token.len() > 512 {
            return None;
        }
        let hash = util::sha256_hex(token);
        let conn = self.conn.lock().unwrap();
        match role {
            "host" => conn
                .query_row(
                    "SELECT device_id, name, platform, client_version FROM devices \
                     WHERE device_id = ?1 AND token_hash = ?2 AND revoked_at IS NULL",
                    params![id, hash],
                    row_host,
                )
                .optional()
                .ok()
                .flatten()
                .map(Principal::Host),
            "controller" => conn
                .query_row(
                    "SELECT controller_id, name, platform, user_id FROM controllers \
                     WHERE controller_id = ?1 AND token_hash = ?2 AND revoked_at IS NULL",
                    params![id, hash],
                    row_controller,
                )
                .optional()
                .ok()
                .flatten()
                .map(Principal::Controller),
            _ => None,
        }
    }

    pub fn touch_seen(&self, role: &str, id: &str) {
        let now = (self.clock)() as i64;
        let conn = self.conn.lock().unwrap();
        let sql = match role {
            "host" => "UPDATE devices SET last_seen_at = ?1 WHERE device_id = ?2",
            _ => "UPDATE controllers SET last_seen_at = ?1 WHERE controller_id = ?2",
        };
        let _ = conn.execute(sql, params![now, id]);
    }

    // ---- pairing codes ---------------------------------------------------

    /// Create a fresh 6-digit code for `host_id`, invalidating the host's previous
    /// unused code. Returns `(code, expires_at_ms)`.
    pub fn create_pair_code(&self, host_id: &str, ttl_ms: u64) -> Result<(String, u64), ErrorCode> {
        let now = (self.clock)() as i64;
        let expires_at = (now as u64).saturating_add(ttl_ms);
        let mut guard = self.conn.lock().unwrap();
        let tx = guard.transaction().map_err(|_| ErrorCode::Internal)?;
        tx.execute(
            "UPDATE pair_codes SET invalidated_at = ?1 \
             WHERE device_id = ?2 AND used_at IS NULL AND invalidated_at IS NULL",
            params![now, host_id],
        )
        .map_err(|_| ErrorCode::Internal)?;

        // Rejection sampling for an unbiased value in 0..1_000_000.
        const LIMIT: u32 = (u32::MAX as u64 / 1_000_000 * 1_000_000) as u32;
        for _ in 0..64 {
            let raw = u32::from_le_bytes(util::rand_bytes(4).try_into().unwrap());
            if raw >= LIMIT {
                continue;
            }
            let code = format!("{:06}", raw % 1_000_000);
            let res = tx.execute(
                "INSERT INTO pair_codes (device_id, code, expires_at, attempts, created_at) \
                 VALUES (?1, ?2, ?3, 0, ?4)",
                params![host_id, code, expires_at as i64, now],
            );
            match res {
                Ok(_) => {
                    tx.commit().map_err(|_| ErrorCode::Internal)?;
                    return Ok((code, expires_at));
                }
                Err(rusqlite::Error::SqliteFailure(e, _))
                    if e.code == rusqlite::ErrorCode::ConstraintViolation =>
                {
                    continue;
                }
                Err(_) => return Err(ErrorCode::Internal),
            }
        }
        Err(ErrorCode::Internal)
    }

    /// Redeem a pairing code: creates the controller, consumes the code and writes
    /// the pairing. Wrong codes consume one of the code's 5 attempts.
    pub fn claim_pair_code(
        &self,
        code: &str,
        cname: &str,
        cplatform: &str,
        max_attempts: u32,
    ) -> Result<Claimed, ErrorCode> {
        self.claim_pair_code_for_user(code, cname, cplatform, max_attempts, None)
    }

    /// Redeem a pairing code on behalf of account `user_id` (if any). A host
    /// owned by an account can only be claimed by that same account: any other
    /// caller (another account, or an anonymous one) is refused like a wrong
    /// code (one attempt is consumed) so accounts cannot probe each other's
    /// codes. Unowned (legacy) hosts may be claimed by anyone.
    pub fn claim_pair_code_for_user(
        &self,
        code: &str,
        cname: &str,
        cplatform: &str,
        max_attempts: u32,
        user_id: Option<&str>,
    ) -> Result<Claimed, ErrorCode> {
        let now = (self.clock)() as i64;
        let max_attempts = max_attempts.max(1) as i64;
        let mut guard = self.conn.lock().unwrap();
        let tx = guard.transaction().map_err(|_| ErrorCode::Internal)?;

        // 1. Active (unused, un-invalidated) row for this code.
        let active: Option<(i64, String, i64)> = tx
            .query_row(
                "SELECT code_id, device_id, expires_at FROM pair_codes \
                 WHERE code = ?1 AND used_at IS NULL AND invalidated_at IS NULL \
                 ORDER BY code_id DESC LIMIT 1",
                params![code],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|_| ErrorCode::Internal)?;

        if let Some((code_id, device_id, expires_at)) = active {
            if expires_at <= now {
                return Err(ErrorCode::PairCodeExpired);
            }
            let host_row: Option<(Host, Option<String>)> = tx
                .query_row(
                    "SELECT device_id, name, platform, client_version, user_id FROM devices \
                     WHERE device_id = ?1 AND revoked_at IS NULL",
                    params![device_id],
                    |r| Ok((row_host(r)?, r.get::<_, Option<String>>(4)?)),
                )
                .optional()
                .map_err(|_| ErrorCode::Internal)?;
            let Some((host, owner)) = host_row else {
                return Err(ErrorCode::Internal);
            };
            if owner.as_deref().is_some_and(|o| Some(o) != user_id) {
                {
                    let attempts: i64 = tx
                        .query_row(
                            "SELECT attempts FROM pair_codes WHERE code_id = ?1",
                            params![code_id],
                            |r| r.get(0),
                        )
                        .map_err(|_| ErrorCode::Internal)?;
                    let next = attempts + 1;
                    if next >= max_attempts {
                        tx.execute(
                            "UPDATE pair_codes SET attempts = ?1, invalidated_at = ?2 WHERE code_id = ?3",
                            params![next, now, code_id],
                        )
                        .map_err(|_| ErrorCode::Internal)?;
                    } else {
                        tx.execute(
                            "UPDATE pair_codes SET attempts = ?1 WHERE code_id = ?2",
                            params![next, code_id],
                        )
                        .map_err(|_| ErrorCode::Internal)?;
                    }
                    tx.commit().map_err(|_| ErrorCode::Internal)?;
                    return Err(ErrorCode::PairCodeInvalid);
                }
            }
            let controller_id = util::random_id("ctl_");
            let token = util::random_token();
            tx.execute(
                "INSERT INTO controllers (controller_id, name, platform, token_hash, created_at, user_id) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![controller_id, cname, cplatform, util::sha256_hex(&token), now, user_id],
            )
            .map_err(|_| ErrorCode::Internal)?;
            let n = tx
                .execute(
                    "UPDATE pair_codes SET used_at = ?1 WHERE code_id = ?2 AND used_at IS NULL",
                    params![now, code_id],
                )
                .map_err(|_| ErrorCode::Internal)?;
            if n != 1 {
                return Err(ErrorCode::PairCodeUsed);
            }
            tx.execute(
                "INSERT OR IGNORE INTO pairings (controller_id, device_id, created_at) \
                 VALUES (?1, ?2, ?3)",
                params![controller_id, device_id, now],
            )
            .map_err(|_| ErrorCode::Internal)?;
            tx.commit().map_err(|_| ErrorCode::Internal)?;
            return Ok(Claimed {
                controller: Controller {
                    controller_id,
                    name: cname.to_string(),
                    platform: cplatform.to_string(),
                    user_id: user_id.map(|u| u.to_string()),
                },
                controller_token: token,
                host,
            });
        }

        // 2. No active row: diagnose using the most recent row for this code.
        let last: Option<(i64, i64, Option<i64>)> = tx
            .query_row(
                "SELECT attempts, expires_at, used_at FROM pair_codes \
                 WHERE code = ?1 ORDER BY code_id DESC LIMIT 1",
                params![code],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|_| ErrorCode::Internal)?;
        if let Some((attempts, expires_at, used_at)) = last {
            if used_at.is_some() {
                return Err(ErrorCode::PairCodeUsed);
            }
            if attempts >= max_attempts {
                return Err(ErrorCode::PairAttemptsExceeded);
            }
            if expires_at <= now {
                return Err(ErrorCode::PairCodeExpired);
            }
            // Invalidated by a newer code from the same host.
            return Err(ErrorCode::PairCodeInvalid);
        }

        // 3. Code was never issued: consume one attempt on every active code; a code
        //    that reaches the cap is burned (invalidated) and answers
        //    PAIR_ATTEMPTS_EXCEEDED from the next attempt on.
        let active_codes: Vec<(i64, i64)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT code_id, attempts FROM pair_codes \
                     WHERE used_at IS NULL AND invalidated_at IS NULL AND expires_at > ?1",
                )
                .map_err(|_| ErrorCode::Internal)?;
            let rows = stmt
                .query_map(params![now], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|_| ErrorCode::Internal)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|_| ErrorCode::Internal)?
        };
        if active_codes.is_empty() {
            let burned: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM pair_codes WHERE attempts >= ?1 AND expires_at > ?2)",
                    params![max_attempts, now],
                    |r| r.get(0),
                )
                .map_err(|_| ErrorCode::Internal)?;
            return Err(if burned {
                ErrorCode::PairAttemptsExceeded
            } else {
                ErrorCode::PairCodeInvalid
            });
        }
        for (code_id, attempts) in &active_codes {
            let next = attempts + 1;
            if next >= max_attempts {
                tx.execute(
                    "UPDATE pair_codes SET attempts = ?1, invalidated_at = ?2 WHERE code_id = ?3",
                    params![next, now, code_id],
                )
                .map_err(|_| ErrorCode::Internal)?;
            } else {
                tx.execute(
                    "UPDATE pair_codes SET attempts = ?1 WHERE code_id = ?2",
                    params![next, code_id],
                )
                .map_err(|_| ErrorCode::Internal)?;
            }
        }
        tx.commit().map_err(|_| ErrorCode::Internal)?;
        Err(ErrorCode::PairCodeInvalid)
    }

    // ---- pairings --------------------------------------------------------

    pub fn is_paired(&self, device_id: &str, controller_id: &str) -> bool {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pairings WHERE device_id = ?1 AND controller_id = ?2)",
            params![device_id, controller_id],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false)
    }

    pub fn list_host_pairings(&self, device_id: &str) -> Vec<HostPairing> {
        let conn = self.conn.lock().unwrap();
        let mut out = Vec::new();
        let Ok(mut stmt) = conn.prepare(
            "SELECT p.controller_id, c.name, c.platform, p.created_at FROM pairings p \
             JOIN controllers c ON c.controller_id = p.controller_id \
             WHERE p.device_id = ?1 AND c.revoked_at IS NULL \
             ORDER BY p.created_at DESC, p.controller_id",
        ) else {
            return out;
        };
        if let Ok(rows) = stmt.query_map(params![device_id], |r| {
            Ok(HostPairing {
                controller_id: r.get(0)?,
                name: r.get(1)?,
                platform: r.get(2)?,
                paired_at: r.get::<_, i64>(3)? as u64,
            })
        }) {
            out.extend(rows.flatten());
        }
        out
    }

    pub fn list_controller_pairings(&self, controller_id: &str) -> Vec<ControllerPairing> {
        let conn = self.conn.lock().unwrap();
        let mut out = Vec::new();
        let Ok(mut stmt) = conn.prepare(
            "SELECT p.device_id, d.name, d.platform, p.created_at FROM pairings p \
             JOIN devices d ON d.device_id = p.device_id \
             WHERE p.controller_id = ?1 AND d.revoked_at IS NULL \
             ORDER BY p.created_at DESC, p.device_id",
        ) else {
            return out;
        };
        if let Ok(rows) = stmt.query_map(params![controller_id], |r| {
            Ok(ControllerPairing {
                device_id: r.get(0)?,
                name: r.get(1)?,
                platform: r.get(2)?,
                paired_at: r.get::<_, i64>(3)? as u64,
            })
        }) {
            out.extend(rows.flatten());
        }
        out
    }

    pub fn unpair(&self, device_id: &str, controller_id: &str) -> bool {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM pairings WHERE device_id = ?1 AND controller_id = ?2",
            params![device_id, controller_id],
        )
        .map(|n| n > 0)
        .unwrap_or(false)
    }

    // ---- admin -----------------------------------------------------------

    pub fn count_active_devices(&self) -> i64 {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT COUNT(*) FROM devices WHERE revoked_at IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0)
    }

    pub fn count_active_controllers(&self) -> i64 {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT COUNT(*) FROM controllers WHERE revoked_at IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0)
    }

    pub fn list_admin_users(&self) -> Vec<AdminUserRow> {
        let conn = self.conn.lock().unwrap();
        let mut out = Vec::new();
        let Ok(mut stmt) = conn.prepare(
            "SELECT u.user_id, u.username, u.role, u.disabled_at, u.created_at, \
                    (SELECT COUNT(*) FROM devices d WHERE d.user_id = u.user_id AND d.revoked_at IS NULL), \
                    (SELECT COUNT(*) FROM controllers c WHERE c.user_id = u.user_id AND c.revoked_at IS NULL) \
             FROM users u ORDER BY u.created_at ASC, u.rowid ASC",
        ) else {
            return out;
        };
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok(AdminUserRow {
                user_id: r.get(0)?,
                username: r.get(1)?,
                role: r.get(2)?,
                disabled: r.get::<_, Option<i64>>(3)?.is_some(),
                created_at: r.get::<_, i64>(4)? as u64,
                devices: r.get(5)?,
                controllers: r.get(6)?,
            })
        }) {
            out.extend(rows.flatten());
        }
        out
    }

    /// Disable or re-enable an account. Disabling also deletes every session
    /// token of that account (forced logout). Returns the resulting disabled
    /// state, or `None` when the user does not exist.
    pub fn set_user_disabled(&self, user_id: &str, disabled: bool) -> Option<bool> {
        let now = (self.clock)() as i64;
        let mut guard = self.conn.lock().unwrap();
        let tx = guard.transaction().ok()?;
        let exists: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM users WHERE user_id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .ok()?;
        if exists == 0 {
            return None;
        }
        if disabled {
            tx.execute(
                "UPDATE users SET disabled_at = COALESCE(disabled_at, ?1) WHERE user_id = ?2",
                params![now, user_id],
            )
            .ok()?;
            tx.execute(
                "DELETE FROM user_sessions WHERE user_id = ?1",
                params![user_id],
            )
            .ok()?;
        } else {
            tx.execute(
                "UPDATE users SET disabled_at = NULL WHERE user_id = ?1",
                params![user_id],
            )
            .ok()?;
        }
        tx.commit().ok()?;
        Some(disabled)
    }

    /// Delete an account together with its sessions, devices, controllers,
    /// pairings and pairing codes. Returns `(device_ids, controller_ids)` that
    /// belonged to the account (so the caller can close live sessions), or
    /// `None` when the user does not exist.
    pub fn delete_user_cascade(&self, user_id: &str) -> Option<(Vec<String>, Vec<String>)> {
        let mut guard = self.conn.lock().unwrap();
        let tx = guard.transaction().ok()?;
        let exists: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM users WHERE user_id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .ok()?;
        if exists == 0 {
            return None;
        }
        let mut devices: Vec<String> = Vec::new();
        {
            let mut stmt = tx
                .prepare("SELECT device_id FROM devices WHERE user_id = ?1")
                .ok()?;
            let rows = stmt
                .query_map(params![user_id], |r| r.get::<_, String>(0))
                .ok()?;
            devices.extend(rows.flatten());
        }
        let mut controllers: Vec<String> = Vec::new();
        {
            let mut stmt = tx
                .prepare("SELECT controller_id FROM controllers WHERE user_id = ?1")
                .ok()?;
            let rows = stmt
                .query_map(params![user_id], |r| r.get::<_, String>(0))
                .ok()?;
            controllers.extend(rows.flatten());
        }
        tx.execute(
            "DELETE FROM pairings WHERE \
               device_id IN (SELECT device_id FROM devices WHERE user_id = ?1) \
               OR controller_id IN (SELECT controller_id FROM controllers WHERE user_id = ?1)",
            params![user_id],
        )
        .ok()?;
        tx.execute(
            "DELETE FROM pair_codes WHERE \
               device_id IN (SELECT device_id FROM devices WHERE user_id = ?1)",
            params![user_id],
        )
        .ok()?;
        tx.execute("DELETE FROM devices WHERE user_id = ?1", params![user_id])
            .ok()?;
        tx.execute("DELETE FROM controllers WHERE user_id = ?1", params![user_id])
            .ok()?;
        tx.execute(
            "DELETE FROM user_sessions WHERE user_id = ?1",
            params![user_id],
        )
        .ok()?;
        tx.execute("DELETE FROM users WHERE user_id = ?1", params![user_id])
            .ok()?;
        tx.commit().ok()?;
        Some((devices, controllers))
    }

    pub fn list_admin_devices(&self) -> Vec<AdminDeviceRow> {
        let conn = self.conn.lock().unwrap();
        let mut out = Vec::new();
        let Ok(mut stmt) = conn.prepare(
            "SELECT d.device_id, d.name, d.platform, d.client_version, d.last_seen_at, d.created_at, \
                    d.user_id, u.username \
             FROM devices d LEFT JOIN users u ON u.user_id = d.user_id \
             WHERE d.revoked_at IS NULL \
             ORDER BY d.created_at DESC, d.device_id ASC",
        ) else {
            return out;
        };
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok(AdminDeviceRow {
                device_id: r.get(0)?,
                name: r.get(1)?,
                platform: r.get(2)?,
                client_version: r.get(3)?,
                last_seen_at: r.get::<_, Option<i64>>(4)?.map(|v| v as u64),
                created_at: r.get::<_, i64>(5)? as u64,
                owner_user_id: r.get(6)?,
                owner_username: r.get(7)?,
            })
        }) {
            out.extend(rows.flatten());
        }
        out
    }

    // ---- audit log -------------------------------------------------------

    /// Append an audit row and emit a structured `tracing` line. NEVER pass tokens,
    /// pairing codes, input text or frame payloads in `detail`.
    pub fn audit(
        &self,
        event: &str,
        actor_type: &str,
        actor_id: Option<&str>,
        peer_id: Option<&str>,
        ip: Option<&str>,
        detail: Value,
    ) {
        let ts = (self.clock)() as i64;
        let detail_str = detail.to_string();
        tracing::info!(
            target: "relay::audit",
            event = event,
            actor_type = actor_type,
            actor_id = actor_id.unwrap_or("-"),
            peer_id = peer_id.unwrap_or("-"),
            ip = ip.unwrap_or("-"),
            detail = %detail_str,
            "audit"
        );
        let conn = self.conn.lock().unwrap();
        if let Err(e) = conn.execute(
            "INSERT INTO audit_log (ts, event, actor_type, actor_id, peer_id, ip, detail) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![ts, event, actor_type, actor_id, peer_id, ip, detail_str],
        ) {
            tracing::error!(error = %e, event = event, "failed to persist audit row");
        }
    }

    pub fn audit_entries(&self, limit: usize) -> Vec<AuditEntry> {
        let conn = self.conn.lock().unwrap();
        let mut out = Vec::new();
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, ts, event, actor_type, actor_id, peer_id, ip, detail \
             FROM audit_log ORDER BY id ASC LIMIT ?1",
        ) else {
            return out;
        };
        if let Ok(rows) = stmt.query_map(params![limit as i64], |r| {
            let detail: String = r.get(7)?;
            Ok(AuditEntry {
                id: r.get(0)?,
                ts: r.get::<_, i64>(1)? as u64,
                event: r.get(2)?,
                actor_type: r.get(3)?,
                actor_id: r.get(4)?,
                peer_id: r.get(5)?,
                ip: r.get(6)?,
                detail: serde_json::from_str(&detail).unwrap_or(Value::Null),
            })
        }) {
            out.extend(rows.flatten());
        }
        out
    }

    /// Startup / periodic cleanup: drop audit rows older than `retention_days`
    /// and pairing-code rows that expired more than one hour ago.
    pub fn purge_old(&self, retention_days: u64) -> usize {
        let now = (self.clock)() as i64;
        let audit_cutoff = now - (retention_days.min(3650) as i64) * 86_400_000;
        let conn = self.conn.lock().unwrap();
        let a = conn
            .execute("DELETE FROM audit_log WHERE ts < ?1", params![audit_cutoff])
            .unwrap_or(0);
        let b = conn
            .execute(
                "DELETE FROM pair_codes WHERE expires_at < ?1",
                params![now - 3_600_000],
            )
            .unwrap_or(0);
        let c = conn
            .execute("DELETE FROM user_sessions WHERE expires_at < ?1", params![now])
            .unwrap_or(0);
        a + b + c
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn migrates_legacy_controllers_check_for_android_tv_and_preserves_rows() {
        let path = std::env::temp_dir().join(format!("relay-mig-{}.db", util::random_id("t")));
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE controllers (
                   controller_id TEXT PRIMARY KEY,
                   name          TEXT NOT NULL,
                   platform      TEXT NOT NULL CHECK (platform IN ('web','ios','windows','android')),
                   token_hash    TEXT NOT NULL UNIQUE,
                   created_at    INTEGER NOT NULL,
                   last_seen_at  INTEGER,
                   revoked_at    INTEGER
                 );
                 INSERT INTO controllers (controller_id, name, platform, token_hash, created_at)
                   VALUES ('ctl_old', 'Old Web', 'web', 'legacy-hash', 1);",
            )
            .unwrap();
        }
        let p = path.to_str().unwrap().to_string();
        let store = Store::open_with_clock(&p, Arc::new(|| 0)).expect("open should migrate");
        let conn = store.conn.lock().unwrap();
        let sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='table' AND name='controllers'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(sql.contains("android_tv"), "migrated schema: {sql}");
        let name: String = conn
            .query_row(
                "SELECT name FROM controllers WHERE controller_id='ctl_old'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(name, "Old Web");
        drop(conn);
        let _ = std::fs::remove_file(path);
    }
}
