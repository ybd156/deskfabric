//! Local persistence and pure validation helpers for the native Windows
//! client (`rd-pc-client`).
//!
//! Everything here is UI-independent so it can be unit-tested without a
//! window or event loop.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::rest::{ControllerClaim, ControllerSession};

/// File name of the controller profile inside `<data-dir>/client/`.
pub const PROFILE_FILE: &str = "controller.json";

/// Controller-side identity persisted after the first successful pairing.
///
/// Stored as a plain JSON file (`<data-dir>/client/controller.json`) because
/// it is only a bearer token the user can revoke from the host at any time;
/// no host secret material ever touches the controller.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClientProfile {
    #[serde(default)]
    pub relay_url: String,
    #[serde(default)]
    pub controller_name: String,
    #[serde(default)]
    pub controller_id: String,
    #[serde(default)]
    pub controller_token: String,
    /// Relay account session token (`rdu_...`). Sent as the bearer on host
    /// registration and pairing claims when the relay requires accounts.
    #[serde(default)]
    pub account_token: String,
    /// Display name of the logged-in relay account.
    #[serde(default)]
    pub account_username: String,
    /// Account-bound controller identity (`POST /api/v1/controller/session`).
    /// Kept separate from the pairing-claim identity above: the account
    /// session lists both paired and same-account hosts and is the credential
    /// used to drive same-account hosts over WebSocket.
    #[serde(default)]
    pub session_controller_id: String,
    #[serde(default)]
    pub session_controller_token: String,
}

impl ClientProfile {
    /// True when the profile holds a controller identity usable for the
    /// pairing list and the WebSocket `hello`.
    pub fn has_controller(&self) -> bool {
        !self.controller_id.is_empty() && !self.controller_token.is_empty()
    }

    /// True when an account-bound controller session is cached.
    pub fn has_session_controller(&self) -> bool {
        !self.session_controller_id.is_empty() && !self.session_controller_token.is_empty()
    }

    /// Store the account-bound controller identity.
    pub fn apply_session_controller(&mut self, session: &ControllerSession) {
        self.session_controller_id = session.controller_id.clone();
        self.session_controller_token = session.controller_token.clone();
    }

    /// Clear the cached account-bound controller identity (e.g. on logout).
    pub fn clear_session_controller(&mut self) {
        self.session_controller_id.clear();
        self.session_controller_token.clear();
    }

    /// True when an account session token is stored.
    pub fn has_account(&self) -> bool {
        !self.account_token.is_empty()
    }

    /// Store the identity returned by `POST /api/v1/pairing/claim`.
    pub fn apply_claim(&mut self, claim: &ControllerClaim) {
        self.controller_id = claim.controller_id.clone();
        self.controller_token = claim.controller_token.clone();
    }
}

/// What to do with the cached account-bound controller identity when
/// refreshing the device list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControllerSessionDecision {
    /// Cached identity exists and the device list call succeeded with it.
    Reuse,
    /// No cached identity, or the relay rejected it (401/403): create a new
    /// session via `POST /api/v1/controller/session`.
    Recreate,
    /// Cached identity exists but the list call failed for a non-auth reason
    /// (network/5xx): report the error and keep the cached identity.
    Fail,
}

/// Decide whether the cached account-bound controller token can be reused.
///
/// `list_error` is `None` when `GET /api/v1/controller/pairings` succeeded,
/// `Some(true)` when it was rejected with 401/403, and `Some(false)` for any
/// other failure. Without a cached identity the list call is never attempted.
pub fn controller_session_decision(
    has_cached: bool,
    list_error: Option<bool>,
) -> ControllerSessionDecision {
    if !has_cached {
        return ControllerSessionDecision::Recreate;
    }
    match list_error {
        None => ControllerSessionDecision::Reuse,
        Some(true) => ControllerSessionDecision::Recreate,
        Some(false) => ControllerSessionDecision::Fail,
    }
}

/// Directory holding the controller profile (mirrors `config::data_dir`).
pub fn client_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("client")
}

/// Default profile path: `<data-dir>/client/controller.json`.
pub fn default_profile_path(data_dir: &Path) -> PathBuf {
    client_dir(data_dir).join(PROFILE_FILE)
}

/// Load a saved profile. A missing file is `Ok(None)`; malformed JSON is an
/// error so the UI can tell the user instead of silently forgetting a pairing.
pub fn load_profile(path: &Path) -> Result<Option<ClientProfile>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| format!("controller profile {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read controller profile {}: {e}", path.display())),
    }
}

/// Persist the profile atomically (write temp + rename) with owner-only
/// permissions on Unix builds; on Windows the file lives inside the user's
/// local app data directory.
pub fn save_profile(path: &Path, profile: &ClientProfile) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(profile)
        .map_err(|e| format!("serialize controller profile: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("rename to {}: {e}", path.display()))
}

/// A 6-digit pairing code, ignoring surrounding whitespace.
///
/// The relay accepts exactly six ASCII digits (`PROTOCOL.md` §4.5); validating
/// locally gives an immediate, specific message instead of a round-trip.
pub fn normalize_pair_code(input: &str) -> Result<String, String> {
    let code = input.trim();
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err("配对码必须是 6 位数字".to_string());
    }
    Ok(code.to_string())
}

/// One host paired with this controller, as shown in the host list.
#[derive(Debug, Clone, PartialEq)]
pub struct HostEntry {
    pub device_id: String,
    pub name: String,
    pub platform: String,
    pub online: bool,
    /// `0` when the relay reports `paired_at: null` (same-account host).
    pub paired_at: u64,
    /// `"pairing"` (explicitly paired) or `"account"` (same account, not paired).
    pub source: String,
}

impl HostEntry {
    /// True for a host that is reachable only because it belongs to the same
    /// relay account (no explicit pairing record).
    pub fn is_account_source(&self) -> bool {
        self.source == "account"
    }

    /// Chinese label for the list's source badge.
    pub fn source_label(&self) -> &'static str {
        if self.is_account_source() {
            "同账号"
        } else {
            "已配对"
        }
    }
}

/// Parse `GET /api/v1/controller/pairings` (`{"hosts":[...]}`).
///
/// A bare array is also accepted for forward/backward tolerance with early
/// relay builds.
pub fn parse_pairings(v: &Value) -> Result<Vec<HostEntry>, String> {
    let items = match v {
        Value::Array(items) => items,
        Value::Object(map) => map
            .get("hosts")
            .and_then(|h| h.as_array())
            .ok_or_else(|| "pairings response missing `hosts` array".to_string())?,
        _ => return Err("pairings response is not an object or array".to_string()),
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let device_id = item
            .get("device_id")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "pairings entry missing `device_id`".to_string())?
            .to_string();
        let name = item
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let platform = item
            .get("platform")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let online = item
            .get("online")
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        let paired_at = item
            .get("paired_at")
            .and_then(|x| x.as_u64())
            .unwrap_or(0);
        let source = match item.get("source").and_then(|x| x.as_str()) {
            Some("account") => "account".to_string(),
            _ => "pairing".to_string(),
        };
        out.push(HostEntry {
            device_id,
            name,
            platform,
            online,
            paired_at,
            source,
        });
    }
    Ok(out)
}

/// Human-readable host label: name when present, else the device id.
pub fn host_label(host: &HostEntry) -> String {
    if host.name.trim().is_empty() {
        host.device_id.clone()
    } else {
        format!("{} ({})", host.name, host.device_id)
    }
}

/// Normalize a relay URL typed by the user: trim, default scheme `http://`
/// for bare hosts, and strip trailing slashes so both HTTP and WS URLs derive
/// cleanly.
pub fn normalize_relay_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请填写中继地址".to_string());
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let mut url = url::Url::parse(&with_scheme).map_err(|e| format!("中继地址无效: {e}"))?;
    match url.scheme() {
        "http" | "https" | "ws" | "wss" => {}
        other => return Err(format!("不支持的协议 `{other}`，请使用 http/https/ws/wss")),
    }
    if url.host_str().is_none() {
        return Err("中继地址缺少主机名".to_string());
    }
    url.set_fragment(None);
    url.set_query(None);
    let mut s = url.to_string();
    while s.ends_with('/') {
        s.pop();
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "rd-pc-client-test-{tag}-{}-{}",
            std::process::id(),
            crate::timeutil::now_ms()
        ));
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    fn profile_roundtrip_and_claim_update() {
        let dir = temp_dir("profile");
        let path = default_profile_path(&dir);
        assert!(load_profile(&path).unwrap().is_none());
        let mut p = ClientProfile {
            relay_url: "http://127.0.0.1:18080".into(),
            controller_name: "我的 Windows".into(),
            ..Default::default()
        };
        assert!(!p.has_controller());
        p.apply_claim(&ControllerClaim {
            controller_id: "ctl_1".into(),
            controller_token: "rdt_sec".into(),
            host_device_id: "dev_1".into(),
            host_name: "电视".into(),
            host_platform: "android_tv".into(),
            proto: 1,
        });
        assert!(p.has_controller());
        save_profile(&path, &p).unwrap();
        let loaded = load_profile(&path).unwrap().unwrap();
        assert_eq!(loaded, p);
        // partial JSON keeps defaults (hand-edited profile)
        std::fs::write(&path, r#"{"relay_url":"http://x:1","controller_id":"c","controller_token":"t"}"#).unwrap();
        let loaded = load_profile(&path).unwrap().unwrap();
        assert_eq!(loaded.controller_name, "");
        assert!(loaded.has_controller());
        std::fs::write(&path, "{not json").unwrap();
        assert!(load_profile(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pair_code_validation() {
        assert_eq!(normalize_pair_code(" 042917 ").unwrap(), "042917");
        assert!(normalize_pair_code("04291").is_err());
        assert!(normalize_pair_code("04291a").is_err());
        assert!(normalize_pair_code("").is_err());
        assert!(normalize_pair_code("0429177").is_err());
        assert!(normalize_pair_code("٠٤٢٩١٧").is_err());
    }

    #[test]
    fn parses_host_list_and_online_flag() {
        let v: Value = serde_json::from_str(
            r#"{"hosts":[
                {"device_id":"dev_a","name":"Office PC","platform":"windows","paired_at":1700000000000,"online":true},
                {"device_id":"dev_b","platform":"android_tv","online":false},
                {"device_id":"dev_c"}
            ]}"#,
        )
        .unwrap();
        let hosts = parse_pairings(&v).unwrap();
        assert_eq!(hosts.len(), 3);
        assert_eq!(hosts[0].name, "Office PC");
        assert!(hosts[0].online);
        assert_eq!(hosts[0].paired_at, 1700000000000);
        assert!(!hosts[1].online);
        assert_eq!(hosts[1].platform, "android_tv");
        assert!(!hosts[2].online);
        assert_eq!(host_label(&hosts[0]), "Office PC (dev_a)");
        assert_eq!(host_label(&hosts[2]), "dev_c");
        // bare array tolerance
        let arr: Value = serde_json::from_str(r#"[{"device_id":"dev_x","online":true}]"#).unwrap();
        assert_eq!(parse_pairings(&arr).unwrap().len(), 1);
        // malformed shapes are rejected
        assert!(parse_pairings(&serde_json::json!({"nope": []})).is_err());
        assert!(parse_pairings(&serde_json::json!({"hosts": [{"name": "x"}]})).is_err());
        assert!(parse_pairings(&Value::Null).is_err());
    }

    #[test]
    fn parses_same_account_hosts_and_merges_sources() {
        let v: Value = serde_json::from_str(
            r#"{"hosts":[
                {"device_id":"dev_p","name":"Paired PC","platform":"windows","paired_at":1700000000000,"online":true,"source":"pairing"},
                {"device_id":"dev_a","name":"My Phone","platform":"android","paired_at":null,"online":true,"source":"account"},
                {"device_id":"dev_old","name":"Old","platform":"windows","online":false}
            ]}"#,
        )
        .unwrap();
        let hosts = parse_pairings(&v).unwrap();
        assert_eq!(hosts.len(), 3);
        assert_eq!(hosts[0].source, "pairing");
        assert!(!hosts[0].is_account_source());
        assert_eq!(hosts[0].source_label(), "已配对");
        assert_eq!(hosts[1].source, "account");
        assert!(hosts[1].is_account_source());
        assert_eq!(hosts[1].source_label(), "同账号");
        assert_eq!(hosts[1].paired_at, 0);
        assert!(hosts[1].online);
        // Old relay builds omit `source` → treated as an explicit pairing.
        assert_eq!(hosts[2].source, "pairing");
        assert_eq!(hosts[2].paired_at, 0);
        // Unknown source values fall back to "pairing".
        let odd: Value = serde_json::json!({"hosts":[{"device_id":"d","source":"weird"}]});
        assert_eq!(parse_pairings(&odd).unwrap()[0].source, "pairing");
    }

    #[test]
    fn controller_session_reuse_and_recreate_decisions() {
        use ControllerSessionDecision::*;
        // No cached identity → always create a session.
        assert_eq!(controller_session_decision(false, None), Recreate);
        assert_eq!(controller_session_decision(false, Some(true)), Recreate);
        // Cached identity: list 200 → reuse; 401/403 → recreate.
        assert_eq!(controller_session_decision(true, None), Reuse);
        assert_eq!(controller_session_decision(true, Some(true)), Recreate);
        // Non-auth error → report it, keep the cached identity.
        assert_eq!(controller_session_decision(true, Some(false)), Fail);
        // Cached identity helpers on the profile.
        let mut p = ClientProfile::default();
        assert!(!p.has_session_controller());
        p.apply_session_controller(&ControllerSession {
            controller_id: "ctl_a".into(),
            controller_token: "rdt_a".into(),
            proto: 1,
        });
        assert!(p.has_session_controller());
        assert_eq!(p.session_controller_id, "ctl_a");
        assert_eq!(p.session_controller_token, "rdt_a");
        p.clear_session_controller();
        assert!(!p.has_session_controller());
        // Partial profile JSON without the new fields still loads.
        let legacy: ClientProfile = serde_json::from_str(r#"{"relay_url":"http://x"}"#).unwrap();
        assert!(!legacy.has_session_controller());
    }

    #[test]
    fn relay_url_normalization() {
        assert_eq!(normalize_relay_url("127.0.0.1:18080/").unwrap(), "http://127.0.0.1:18080");
        assert_eq!(normalize_relay_url(" https://relay.example.com/// ").unwrap(), "https://relay.example.com");
        assert_eq!(normalize_relay_url("wss://relay.example.com/ws").unwrap(), "wss://relay.example.com/ws");
        assert_eq!(normalize_relay_url("http://host:1/base?x=1#f").unwrap(), "http://host:1/base");
        assert!(normalize_relay_url("").is_err());
        assert!(normalize_relay_url("ftp://host").is_err());
        assert!(normalize_relay_url("http://").is_err());
    }
}
