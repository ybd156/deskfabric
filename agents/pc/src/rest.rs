//! Relay REST client: host registration, token rotation, pairing codes and
//! pairing management (PROTOCOL.md §4).

use std::fmt;
use std::time::Duration;

use serde_json::{json, Value};

/// Structured REST failure: HTTP status (when a response arrived), protocol
/// error code and message from the `{"error":{...}}` body (PROTOCOL.md §2.4).
#[derive(Debug, Clone)]
pub struct RestError {
    pub status: Option<u16>,
    pub code: String,
    pub message: String,
}

impl RestError {
    fn transport(message: String) -> Self {
        RestError {
            status: None,
            code: "TRANSPORT".to_string(),
            message,
        }
    }

    fn from_status(status: u16, body: &str) -> Self {
        let parsed = serde_json::from_str::<Value>(body).ok();
        let err = parsed.as_ref().and_then(|v| v.get("error"));
        let code = err
            .and_then(|e| e.get("code"))
            .and_then(|v| v.as_str())
            .unwrap_or("HTTP_ERROR")
            .to_string();
        let message = err
            .and_then(|e| e.get("message"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                let b = body.trim();
                if b.is_empty() {
                    format!("HTTP {status}")
                } else {
                    b.chars().take(200).collect()
                }
            });
        RestError {
            status: Some(status),
            code,
            message,
        }
    }

    /// True when the relay rejected our credentials.
    pub fn is_auth_error(&self) -> bool {
        matches!(self.status, Some(401 | 403)) && self.code != "FORBIDDEN_ENROLL"
    }
}

impl fmt::Display for RestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(s) => write!(f, "HTTP {s} {}: {}", self.code, self.message),
            None => write!(f, "{}: {}", self.code, self.message),
        }
    }
}

impl std::error::Error for RestError {}

/// Host registration result (`POST /api/v1/devices/register` / token rotate).
#[derive(Debug, Clone, PartialEq)]
pub struct Registration {
    pub device_id: String,
    pub device_token: String,
}

/// A freshly created pairing code (`POST /api/v1/pairing/codes`).
#[derive(Debug, Clone, PartialEq)]
pub struct PairingCode {
    pub code: String,
    pub expires_at: u64,
    pub ttl_s: u64,
}

/// Result of claiming a pairing code as a controller
/// (`POST /api/v1/pairing/claim`, PROTOCOL.md §4.5).
#[derive(Debug, Clone, PartialEq)]
pub struct ControllerClaim {
    pub controller_id: String,
    pub controller_token: String,
    pub host_device_id: String,
    pub host_name: String,
    pub host_platform: String,
    pub proto: u64,
}

/// Relay account session returned by `POST /api/v1/auth/{register,login}`.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountSession {
    pub user_id: String,
    pub username: String,
    pub user_token: String,
    pub expires_at: u64,
}

/// `GET /api/v1/auth/me` result.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountInfo {
    pub user_id: String,
    pub username: String,
}

/// Account-bound controller session returned by `POST /api/v1/controller/session`.
#[derive(Debug, Clone, PartialEq)]
pub struct ControllerSession {
    pub controller_id: String,
    pub controller_token: String,
    pub proto: u64,
}

/// Blocking relay REST client (ureq). Cheap to clone; the inner agent pools
/// nothing and opens one TCP connection per request, which is fine for the
/// low-rate host control plane.
#[derive(Clone)]
pub struct RestClient {
    base: String,
    agent: ureq::Agent,
}

impl RestClient {
    pub fn new(base: &str) -> Self {
        let base = base.trim().trim_end_matches('/').to_string();
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(10)))
            .http_status_as_error(false)
            .build();
        RestClient {
            base,
            agent: ureq::Agent::new_with_config(config),
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    fn read_response(resp: ureq::http::Response<ureq::Body>) -> Result<(u16, String), RestError> {
        let status = resp.status().as_u16();
        let mut resp = resp;
        let body = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| RestError::transport(format!("reading response body: {e}")))?;
        if !(200..300).contains(&status) {
            return Err(RestError::from_status(status, &body));
        }
        Ok((status, body))
    }

    fn post_json(
        &self,
        path: &str,
        bearer: Option<&str>,
        enroll_secret: Option<&str>,
        body: &Value,
    ) -> Result<(u16, String), RestError> {
        let mut req = self.agent.post(self.url(path));
        if let Some(t) = bearer {
            req = req.header("Authorization", &format!("Bearer {t}"));
        }
        if let Some(s) = enroll_secret {
            req = req.header("X-Enroll-Secret", s);
        }
        let resp = req
            .send_json(body.clone())
            .map_err(|e| RestError::transport(e.to_string()))?;
        Self::read_response(resp)
    }

    fn get(&self, path: &str, bearer: &str) -> Result<(u16, String), RestError> {
        let req = self
            .agent
            .get(self.url(path))
            .header("Authorization", &format!("Bearer {bearer}"));
        let resp = req.call().map_err(|e| RestError::transport(e.to_string()))?;
        Self::read_response(resp)
    }

    fn delete(&self, path: &str, bearer: &str) -> Result<(u16, String), RestError> {
        let req = self
            .agent
            .delete(self.url(path))
            .header("Authorization", &format!("Bearer {bearer}"));
        let resp = req.call().map_err(|e| RestError::transport(e.to_string()))?;
        Self::read_response(resp)
    }

    /// `GET /healthz` — relay liveness and protocol version.
    pub fn healthz(&self) -> Result<Value, RestError> {
        let req = self.agent.get(format!("{}/healthz", self.base));
        let resp = req.call().map_err(|e| RestError::transport(e.to_string()))?;
        let (_, body) = Self::read_response(resp)?;
        serde_json::from_str(&body).map_err(|e| RestError::transport(format!("healthz body: {e}")))
    }

    /// `POST /api/v1/devices/register` — first-run host registration.
    ///
    /// When the relay requires accounts, `account_token` (`rdu_...`) is sent as
    /// the bearer and binds the host to that account.
    pub fn register(
        &self,
        enroll_secret: Option<&str>,
        account_token: Option<&str>,
        name: &str,
        platform: &str,
        client_version: &str,
    ) -> Result<Registration, RestError> {
        let body = json!({
            "name": name,
            "platform": platform,
            "client_version": client_version,
        });
        let (_, text) =
            self.post_json("/api/v1/devices/register", account_token, enroll_secret, &body)?;
        parse_registration(&text, None)
    }

    /// `POST /api/v1/devices/token/rotate` — replaces the device token; the
    /// old token is invalidated by the relay.
    pub fn rotate_token(&self, device_token: &str) -> Result<Registration, RestError> {
        let (_, text) = self.post_json(
            "/api/v1/devices/token/rotate",
            Some(device_token),
            None,
            &json!({}),
        )?;
        parse_registration(&text, None)
    }

    /// `POST /api/v1/pairing/codes` — create a 6-digit pairing code (TTL 300 s).
    pub fn create_pairing_code(&self, device_token: &str) -> Result<PairingCode, RestError> {
        let (_, text) = self.post_json("/api/v1/pairing/codes", Some(device_token), None, &json!({}))?;
        let v: Value = serde_json::from_str(&text)
            .map_err(|e| RestError::transport(format!("pairing code body: {e}")))?;
        let code = v
            .get("code")
            .and_then(|c| c.as_str())
            .ok_or_else(|| RestError::transport("pairing code response missing `code`".into()))?
            .to_string();
        let expires_at = v.get("expires_at").and_then(|x| x.as_u64()).unwrap_or(0);
        let ttl_s = v.get("ttl_s").and_then(|x| x.as_u64()).unwrap_or(300);
        Ok(PairingCode {
            code,
            expires_at,
            ttl_s,
        })
    }

    /// `GET /api/v1/host/pairings` — paired controllers for this host.
    pub fn list_pairings(&self, device_token: &str) -> Result<Value, RestError> {
        let (_, text) = self.get("/api/v1/host/pairings", device_token)?;
        serde_json::from_str(&text)
            .map_err(|e| RestError::transport(format!("host pairings body: {e}")))
    }

    /// `DELETE /api/v1/host/pairings/{controller_id}` — revoke one controller.
    pub fn delete_pairing(&self, device_token: &str, controller_id: &str) -> Result<(), RestError> {
        let path = format!("/api/v1/host/pairings/{controller_id}");
        self.delete(&path, device_token)?;
        Ok(())
    }

    /// `POST /api/v1/pairing/claim` — a controller claims a 6-digit pairing
    /// code and receives its `controller_id` / `controller_token` (§4.5).
    ///
    /// When the relay requires accounts, `account_token` (`rdu_...`) is sent as
    /// the bearer; the relay only accepts claims by the account that owns the
    /// host (or anonymous claims for unowned hosts when accounts are optional).
    pub fn claim_pairing(
        &self,
        account_token: Option<&str>,
        code: &str,
        controller_name: &str,
        platform: &str,
    ) -> Result<ControllerClaim, RestError> {
        let body = json!({
            "code": code,
            "controller": {
                "name": controller_name,
                "platform": platform,
            },
        });
        let (_, text) = self.post_json("/api/v1/pairing/claim", account_token, None, &body)?;
        parse_controller_claim(&text)
    }

    /// `POST /api/v1/auth/register` — create a relay account.
    pub fn account_register(
        &self,
        username: &str,
        password: &str,
        signup_code: Option<&str>,
    ) -> Result<AccountSession, RestError> {
        let mut body = json!({"username": username, "password": password});
        if let Some(code) = signup_code.filter(|c| !c.trim().is_empty()) {
            body["signup_code"] = json!(code.trim());
        }
        let (_, text) = self.post_json("/api/v1/auth/register", None, None, &body)?;
        parse_account_session(&text)
    }

    /// `POST /api/v1/auth/login` — exchange username + password for a session.
    pub fn account_login(&self, username: &str, password: &str) -> Result<AccountSession, RestError> {
        let body = json!({"username": username, "password": password});
        let (_, text) = self.post_json("/api/v1/auth/login", None, None, &body)?;
        parse_account_session(&text)
    }

    /// `GET /api/v1/auth/me` — validate an account session token.
    pub fn account_me(&self, user_token: &str) -> Result<AccountInfo, RestError> {
        let (_, text) = self.get("/api/v1/auth/me", user_token)?;
        let v: Value = serde_json::from_str(&text)
            .map_err(|e| RestError::transport(format!("auth/me body: {e}")))?;
        Ok(AccountInfo {
            user_id: v
                .get("user_id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            username: v
                .get("username")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
        })
    }

    /// `POST /api/v1/auth/logout` — revoke the presented account session.
    pub fn account_logout(&self, user_token: &str) -> Result<(), RestError> {
        self.post_json("/api/v1/auth/logout", Some(user_token), None, &json!({}))?;
        Ok(())
    }

    /// `POST /api/v1/controller/session` — create (or re-issue) the controller
    /// identity bound to the presented relay account (`rdu_...`). The returned
    /// controller token can list all account-bound hosts (`source` =
    /// `"pairing"` | `"account"`) and drive WebSocket sessions.
    ///
    /// `controller_id` is the server-generated `ctl_…` id saved from a previous
    /// call: presenting it rotates *that* controller's token instead of
    /// creating a new row (identity is the id, not the display name).
    pub fn create_controller_session(
        &self,
        account_token: &str,
        name: &str,
        platform: &str,
        controller_id: Option<&str>,
    ) -> Result<ControllerSession, RestError> {
        let mut body = json!({ "name": name, "platform": platform });
        if let Some(cid) = controller_id.filter(|s| s.starts_with("ctl_")) {
            body["controller_id"] = json!(cid);
        }
        let (_, text) = self.post_json("/api/v1/controller/session", Some(account_token), None, &body)?;
        parse_controller_session(&text)
    }

    /// `GET /api/v1/controller/pairings` — hosts paired with this controller.
    pub fn list_controller_pairings(&self, controller_token: &str) -> Result<Value, RestError> {
        let (_, text) = self.get("/api/v1/controller/pairings", controller_token)?;
        serde_json::from_str(&text)
            .map_err(|e| RestError::transport(format!("controller pairings body: {e}")))
    }

    /// `DELETE /api/v1/controller/pairings/{device_id}` — revoke the pairing
    /// with one host.
    pub fn delete_controller_pairing(
        &self,
        controller_token: &str,
        host_device_id: &str,
    ) -> Result<(), RestError> {
        let path = format!("/api/v1/controller/pairings/{host_device_id}");
        self.delete(&path, controller_token)?;
        Ok(())
    }
}

fn parse_registration(text: &str, fallback_id: Option<&str>) -> Result<Registration, RestError> {
    let v: Value = serde_json::from_str(text)
        .map_err(|e| RestError::transport(format!("registration body: {e}")))?;
    let device_token = v
        .get("device_token")
        .and_then(|t| t.as_str())
        .ok_or_else(|| RestError::transport("registration response missing `device_token`".into()))?
        .to_string();
    let device_id = v
        .get("device_id")
        .and_then(|t| t.as_str())
        .map(|s| s.to_string())
        .or_else(|| fallback_id.map(|s| s.to_string()))
        .ok_or_else(|| RestError::transport("registration response missing `device_id`".into()))?;
    Ok(Registration {
        device_id,
        device_token,
    })
}

fn parse_controller_session(text: &str) -> Result<ControllerSession, RestError> {
    let v: Value = serde_json::from_str(text)
        .map_err(|e| RestError::transport(format!("controller session body: {e}")))?;
    let controller_id = v
        .get("controller_id")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RestError::transport("controller session missing `controller_id`".into()))?
        .to_string();
    let controller_token = v
        .get("controller_token")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RestError::transport("controller session missing `controller_token`".into()))?
        .to_string();
    let proto = v.get("proto").and_then(|x| x.as_u64()).unwrap_or(1);
    Ok(ControllerSession {
        controller_id,
        controller_token,
        proto,
    })
}

fn parse_controller_claim(text: &str) -> Result<ControllerClaim, RestError> {
    let v: Value = serde_json::from_str(text)
        .map_err(|e| RestError::transport(format!("pairing claim body: {e}")))?;
    let controller_id = v
        .get("controller_id")
        .and_then(|x| x.as_str())
        .ok_or_else(|| RestError::transport("claim response missing `controller_id`".into()))?
        .to_string();
    let controller_token = v
        .get("controller_token")
        .and_then(|x| x.as_str())
        .ok_or_else(|| RestError::transport("claim response missing `controller_token`".into()))?
        .to_string();
    let host = v.get("host");
    let host_device_id = host
        .and_then(|h| h.get("device_id"))
        .and_then(|x| x.as_str())
        .ok_or_else(|| RestError::transport("claim response missing `host.device_id`".into()))?
        .to_string();
    let host_name = host
        .and_then(|h| h.get("name"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let host_platform = host
        .and_then(|h| h.get("platform"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let proto = v.get("proto").and_then(|x| x.as_u64()).unwrap_or(1);
    Ok(ControllerClaim {
        controller_id,
        controller_token,
        host_device_id,
        host_name,
        host_platform,
        proto,
    })
}

fn parse_account_session(text: &str) -> Result<AccountSession, RestError> {
    let v: Value = serde_json::from_str(text)
        .map_err(|e| RestError::transport(format!("account session body: {e}")))?;
    let field = |name: &str| -> Result<String, RestError> {
        v.get(name)
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .ok_or_else(|| RestError::transport(format!("account session missing `{name}`")))
    };
    Ok(AccountSession {
        user_id: field("user_id")?,
        username: field("username")?,
        user_token: field("user_token")?,
        expires_at: v.get("expires_at").and_then(|x| x.as_u64()).unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Minimal one-shot HTTP stub: records each request, replies from `replies`.
    async fn spawn_stub(
        replies: Vec<(u16, String)>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let mut seen = Vec::new();
            for (status, body) in replies {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                // read headers
                let header_end;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        header_end = buf.len();
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = p + 4;
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let mut content_len = 0usize;
                for line in head.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let head_lower = head.to_ascii_lowercase();
                let chunked = head_lower.contains("transfer-encoding: chunked");
                let mut raw_body = Vec::new();
                if chunked {
                    // read until the terminating zero-size chunk
                    let end;
                    loop {
                        if let Some(p) = buf[header_end..]
                            .windows(5)
                            .position(|w| w == b"0\r\n\r\n")
                        {
                            end = header_end + p + 5;
                            break;
                        }
                        let n = sock.read(&mut tmp).await.unwrap();
                        if n == 0 {
                            end = buf.len();
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    // de-chunk
                    let mut i = header_end;
                    while i + 2 <= end {
                        let Some(crlf) = buf[i..end].windows(2).position(|w| w == b"\r\n") else {
                            break;
                        };
                        let size = usize::from_str_radix(
                            String::from_utf8_lossy(&buf[i..i + crlf]).trim(),
                            16,
                        )
                        .unwrap_or(0);
                        if size == 0 {
                            break;
                        }
                        i += crlf + 2;
                        let stop = (i + size).min(end);
                        raw_body.extend_from_slice(&buf[i..stop]);
                        i = stop + 2;
                    }
                } else {
                    while buf.len() < header_end + content_len {
                        let n = sock.read(&mut tmp).await.unwrap();
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let stop = (header_end + content_len).min(buf.len());
                    raw_body.extend_from_slice(&buf[header_end..stop]);
                }
                let full = format!(
                    "{}{}",
                    String::from_utf8_lossy(&buf[..header_end]),
                    String::from_utf8_lossy(&raw_body)
                );
                seen.push(full);
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
            seen
        });
        (format!("http://127.0.0.1:{}", addr.port()), handle)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn parses_registration_and_sends_enroll_header() {
        let body = r#"{"device_id":"dev_abc","device_token":"rdt_secret","proto":1,"server_time":1798000000000}"#;
        let (base, handle) = spawn_stub(vec![(201, body.to_string())]).await;
        let client = RestClient::new(&base);
        let reg = client
            .register(Some("s3cret"), None, "我的 PC", "windows", "0.1.0")
            .unwrap();
        assert_eq!(reg.device_id, "dev_abc");
        assert_eq!(reg.device_token, "rdt_secret");
        let seen = handle.await.unwrap();
        let req = &seen[0];
        assert!(req.starts_with("POST /api/v1/devices/register HTTP/1.1"), "{req}");
        assert!(req.to_ascii_lowercase().contains("x-enroll-secret: s3cret"), "{req}");
        assert!(req.to_ascii_lowercase().contains("content-type: application/json"));
        // ureq's send_json serializes with serde_json's pretty printer
        assert!(req.contains("\"platform\": \"windows\""), "REQ>>>{req}<<<");
        assert!(req.contains("\"client_version\": \"0.1.0\""), "REQ>>>{req}<<<");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn maps_error_body_to_rest_error() {
        let body = r#"{"error":{"code":"PAIR_CODE_RATE_LIMITED","message":"slow down","retryable":true}}"#;
        let (base, handle) = spawn_stub(vec![(429, body.to_string())]).await;
        let client = RestClient::new(&base);
        let err = client.create_pairing_code("rdt_tok").unwrap_err();
        assert_eq!(err.status, Some(429));
        assert_eq!(err.code, "PAIR_CODE_RATE_LIMITED");
        assert_eq!(err.message, "slow down");
        assert!(!err.is_auth_error());
        handle.await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn auth_errors_are_flagged_and_bearer_is_sent() {
        let body = r#"{"error":{"code":"AUTH_FAILED","message":"bad token","retryable":false}}"#;
        let (base, handle) = spawn_stub(vec![(401, body.to_string())]).await;
        let client = RestClient::new(&format!("{base}/"));
        let err = client.rotate_token("rdt_old").unwrap_err();
        assert!(err.is_auth_error());
        assert_eq!(err.status, Some(401));
        let seen = handle.await.unwrap();
        let low = seen[0].to_ascii_lowercase();
        assert!(low.starts_with("post /api/v1/devices/token/rotate http/1.1"));
        assert!(low.contains("authorization: bearer rdt_old"), "{}", seen[0]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn parses_pairing_code_and_lists_pairings() {
        let (base, handle) = spawn_stub(vec![
            (
                201,
                r#"{"code":"042917","expires_at":1798000300000,"ttl_s":300}"#.to_string(),
            ),
            (
                200,
                r#"{"controllers":[{"controller_id":"ctl_1","name":"iPhone","platform":"ios","paired_at":1,"online":true}]}"#
                    .to_string(),
            ),
            (204, String::new()),
        ])
        .await;
        let client = RestClient::new(&base);
        let code = client.create_pairing_code("rdt_tok").unwrap();
        assert_eq!(code.code, "042917");
        assert_eq!(code.ttl_s, 300);
        let list = client.list_pairings("rdt_tok").unwrap();
        assert_eq!(list["controllers"][0]["controller_id"], "ctl_1");
        client.delete_pairing("rdt_tok", "ctl_1").unwrap();
        let seen = handle.await.unwrap();
        let low: Vec<String> = seen.iter().map(|s| s.to_ascii_lowercase()).collect();
        assert!(low[0].starts_with("post /api/v1/pairing/codes"));
        assert!(low[1].starts_with("get /api/v1/host/pairings"));
        assert!(low[2].starts_with("delete /api/v1/host/pairings/ctl_1"));
        assert!(low[2].contains("authorization: bearer rdt_tok"), "{}", seen[2]);
    }

    #[test]
    fn transport_error_when_relay_is_down() {
        // Bind then drop to obtain a port with nothing listening.
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let client = RestClient::new(&format!("http://127.0.0.1:{port}"));
        let err = client.healthz().unwrap_err();
        assert_eq!(err.status, None);
        assert_eq!(err.code, "TRANSPORT");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn claim_pairing_parses_controller_credentials() {
        let body = r#"{"controller_id":"ctl_8b2d4e6f0a1c3e57","controller_token":"rdt_ctl_secret","host":{"device_id":"dev_3f9a1c02b7d4e615","name":"客厅电视","platform":"android_tv"},"proto":1}"#;
        let (base, handle) = spawn_stub(vec![(200, body.to_string())]).await;
        let client = RestClient::new(&base);
        let claim = client
            .claim_pairing(None, "042917", "我的 Windows", "windows")
            .unwrap();
        assert_eq!(claim.controller_id, "ctl_8b2d4e6f0a1c3e57");
        assert_eq!(claim.controller_token, "rdt_ctl_secret");
        assert_eq!(claim.host_device_id, "dev_3f9a1c02b7d4e615");
        assert_eq!(claim.host_name, "客厅电视");
        assert_eq!(claim.host_platform, "android_tv");
        assert_eq!(claim.proto, 1);
        let seen = handle.await.unwrap();
        let req = &seen[0];
        assert!(req.starts_with("POST /api/v1/pairing/claim HTTP/1.1"), "{req}");
        assert!(!req.to_ascii_lowercase().contains("authorization:"), "{req}");
        assert!(req.contains("\"code\": \"042917\""), "{req}");
        assert!(req.contains("\"platform\": \"windows\""), "{req}");
        assert!(req.contains("\"name\": \"我的 Windows\""), "{req}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn register_and_claim_send_account_bearer_when_logged_in() {
        let reg_body =
            r#"{"device_id":"dev_abc","device_token":"rdt_secret","proto":1,"server_time":1798000000000}"#;
        let claim_body = r#"{"controller_id":"ctl_1","controller_token":"rdt_ctl","host":{"device_id":"dev_abc","name":"PC","platform":"windows"},"proto":1}"#;
        let (base, handle) = spawn_stub(vec![
            (201, reg_body.to_string()),
            (200, claim_body.to_string()),
        ])
        .await;
        let client = RestClient::new(&base);
        client
            .register(None, Some("rdu_account_token"), "我的 PC", "windows", "0.1.0")
            .unwrap();
        client
            .claim_pairing(Some("rdu_account_token"), "042917", "我的 Windows", "windows")
            .unwrap();
        let seen = handle.await.unwrap();
        for (idx, path) in [
            (0, "POST /api/v1/devices/register HTTP/1.1"),
            (1, "POST /api/v1/pairing/claim HTTP/1.1"),
        ] {
            let req = &seen[idx];
            assert!(req.starts_with(path), "{req}");
            assert!(
                req.to_ascii_lowercase()
                    .contains("authorization: bearer rdu_account_token"),
                "{req}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn account_register_login_me_logout_roundtrip() {
        let session = r#"{"user_id":"usr_0123456789abcdef","username":"alice","user_token":"rdu_tok","expires_at":1798000000000,"proto":1}"#;
        let me = r#"{"user_id":"usr_0123456789abcdef","username":"alice","created_at":1,"expires_at":1798000000000,"proto":1}"#;
        let (base, handle) = spawn_stub(vec![
            (201, session.to_string()),
            (200, session.to_string()),
            (200, me.to_string()),
            (204, String::new()),
        ])
        .await;
        let client = RestClient::new(&base);
        let created = client
            .account_register("alice", "correct-horse-9", Some("INVITE42"))
            .unwrap();
        assert_eq!(created.username, "alice");
        assert_eq!(created.user_token, "rdu_tok");
        assert_eq!(created.expires_at, 1798000000000);

        let logged_in = client.account_login("alice", "correct-horse-9").unwrap();
        assert_eq!(logged_in.user_id, created.user_id);

        let info = client.account_me("rdu_tok").unwrap();
        assert_eq!(info.username, "alice");
        assert_eq!(info.user_id, created.user_id);

        client.account_logout("rdu_tok").unwrap();

        let seen = handle.await.unwrap();
        assert!(seen[0].starts_with("POST /api/v1/auth/register HTTP/1.1"));
        assert!(!seen[0].to_ascii_lowercase().contains("authorization:"));
        assert!(seen[0].contains("\"signup_code\": \"INVITE42\""), "{}", seen[0]);
        assert!(seen[1].starts_with("POST /api/v1/auth/login HTTP/1.1"));
        assert!(seen[1].contains("\"password\": \"correct-horse-9\""), "{}", seen[1]);
        assert!(seen[2].starts_with("GET /api/v1/auth/me HTTP/1.1"));
        assert!(seen[2]
            .to_ascii_lowercase()
            .contains("authorization: bearer rdu_tok"));
        assert!(seen[3].starts_with("POST /api/v1/auth/logout HTTP/1.1"));
        assert!(seen[3]
            .to_ascii_lowercase()
            .contains("authorization: bearer rdu_tok"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lists_and_deletes_controller_pairings_with_bearer() {
        let list_body = r#"{"hosts":[{"device_id":"dev_1","name":"Office PC","platform":"windows","paired_at":1,"online":true}]}"#;
        let (base, handle) = spawn_stub(vec![
            (200, list_body.to_string()),
            (204, String::new()),
        ])
        .await;
        let client = RestClient::new(&base);
        let list = client.list_controller_pairings("rdt_ctl").unwrap();
        assert_eq!(list["hosts"][0]["device_id"], "dev_1");
        assert_eq!(list["hosts"][0]["online"], true);
        client.delete_controller_pairing("rdt_ctl", "dev_1").unwrap();
        let seen = handle.await.unwrap();
        let low: Vec<String> = seen.iter().map(|s| s.to_ascii_lowercase()).collect();
        assert!(low[0].starts_with("get /api/v1/controller/pairings"), "{}", seen[0]);
        assert!(low[0].contains("authorization: bearer rdt_ctl"), "{}", seen[0]);
        assert!(low[1].starts_with("delete /api/v1/controller/pairings/dev_1"), "{}", seen[1]);
        assert!(low[1].contains("authorization: bearer rdt_ctl"), "{}", seen[1]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn creates_controller_session_with_account_bearer() {
        let body = r#"{"controller_id":"ctl_acct","controller_token":"rdt_acct","proto":1}"#;
        let (base, handle) = spawn_stub(vec![
            (201, body.to_string()),
            (
                401,
                r#"{"error":{"code":"AUTH_FAILED","message":"bad token"}}"#.to_string(),
            ),
            (
                403,
                r#"{"error":{"code":"FORBIDDEN","message":"account required"}}"#.to_string(),
            ),
        ])
        .await;
        let client = RestClient::new(&base);
        let s = client
            .create_controller_session("rdu_account", "我的 Windows PC", "windows", Some("ctl_prev"))
            .unwrap();
        assert_eq!(s.controller_id, "ctl_acct");
        assert_eq!(s.controller_token, "rdt_acct");
        assert_eq!(s.proto, 1);

        // 401 / 403 are auth errors → the UI rebuilds the session.
        let e401 = client.create_controller_session("bad", "x", "windows", None).unwrap_err();
        assert!(e401.is_auth_error());
        let e403 = client.create_controller_session("bad", "x", "windows", Some("not-a-ctl-id")).unwrap_err();
        assert!(e403.is_auth_error());

        let seen = handle.await.unwrap();
        assert!(seen[0].starts_with("POST /api/v1/controller/session HTTP/1.1"), "{}", seen[0]);
        let low = seen[0].to_ascii_lowercase();
        assert!(low.contains("authorization: bearer rdu_account"), "{}", seen[0]);
        assert!(seen[0].contains("\"name\": \"我的 Windows PC\""), "{}", seen[0]);
        assert!(seen[0].contains("\"platform\": \"windows\""), "{}", seen[0]);
        assert!(
            seen[0].contains("\"controller_id\": \"ctl_prev\""),
            "controller_id is forwarded for token rotation: {}",
            seen[0]
        );
        // A non-ctl_ value must not be forwarded as an identity.
        assert!(
            !seen[2].contains("controller_id"),
            "malformed controller_id must be omitted: {}",
            seen[2]
        );
    }
}
