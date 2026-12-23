//! Agent configuration + data-directory layout.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const PLATFORM: &str = "windows";
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PRESETS: [&str; 3] = ["low", "balanced", "high"];
pub const LOG_LEVELS: [&str; 4] = ["error", "warn", "info", "debug"];

fn default_name() -> String {
    "Windows PC".to_string()
}
fn default_platform() -> String {
    PLATFORM.to_string()
}
fn default_version() -> String {
    CLIENT_VERSION.to_string()
}
fn default_preset() -> String {
    "balanced".to_string()
}
fn default_log_level() -> String {
    "info".to_string()
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Config {
    /// Relay HTTP base, e.g. `http://127.0.0.1:27183` (ws:// is derived automatically).
    pub relay_url: String,
    /// Persisted device id (stable across restarts once registered).
    #[serde(default)]
    pub device_id: String,
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(default = "default_platform")]
    pub platform: String,
    #[serde(default = "default_version")]
    pub client_version: String,
    /// Default stream preset for new sessions (low | balanced | high).
    #[serde(default = "default_preset")]
    pub preset: String,
    #[serde(default = "default_log_level")]
    pub log_level: String,
    /// Also write `logs/agent.log` under the data dir.
    #[serde(default = "default_true")]
    pub log_file: bool,
}

impl Config {
    pub fn new(relay_url: &str, name: Option<&str>) -> Config {
        Config {
            relay_url: relay_url.trim().trim_end_matches('/').to_string(),
            device_id: String::new(),
            name: name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(default_name),
            platform: default_platform(),
            client_version: default_version(),
            preset: default_preset(),
            log_level: default_log_level(),
            log_file: true,
        }
    }

    /// Trim/normalise and validate. Errors are user-facing strings.
    pub fn normalize(&mut self) -> Result<(), String> {
        self.relay_url = self.relay_url.trim().trim_end_matches('/').to_string();
        if self.relay_url.is_empty() {
            return Err("relay_url is required (e.g. http://127.0.0.1:27183)".into());
        }
        let rest = self
            .relay_url
            .strip_prefix("http://")
            .or_else(|| self.relay_url.strip_prefix("https://"))
            .ok_or_else(|| format!("relay_url must start with http:// or https://: {}", self.relay_url))?;
        if rest.is_empty() || rest.starts_with('/') {
            return Err(format!("relay_url has no host: {}", self.relay_url));
        }
        self.device_id = self.device_id.trim().to_string();
        self.name = self.name.trim().to_string();
        if self.name.is_empty() {
            self.name = default_name();
        }
        // Keep the wire name within a sane bound (UTF-8 chars).
        if self.name.chars().count() > 64 {
            self.name = self.name.chars().take(64).collect();
        }
        self.platform = PLATFORM.to_string();
        self.client_version = CLIENT_VERSION.to_string();
        self.preset = self.preset.trim().to_ascii_lowercase();
        if !PRESETS.contains(&self.preset.as_str()) {
            self.preset = default_preset();
        }
        self.log_level = self.log_level.trim().to_ascii_lowercase();
        if !LOG_LEVELS.contains(&self.log_level.as_str()) {
            self.log_level = default_log_level();
        }
        Ok(())
    }

    /// WebSocket URL for the device channel.
    pub fn ws_url(&self) -> String {
        let base = if let Some(rest) = self.relay_url.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = self.relay_url.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            self.relay_url.clone()
        };
        format!("{base}/ws")
    }

    /// HTTP base for REST calls (no trailing slash).
    pub fn http_base(&self) -> &str {
        &self.relay_url
    }
}

/// Root directory for config/token/logs. Overridable with `RDPC_AGENT_DATA_DIR`.
pub fn data_dir() -> PathBuf {
    if let Some(v) = std::env::var_os("RDPC_AGENT_DATA_DIR") {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    if let Some(v) = std::env::var_os("LOCALAPPDATA") {
        if !v.is_empty() {
            return PathBuf::from(v).join("rd-pc-agent");
        }
    }
    if let Some(v) = std::env::var_os("USERPROFILE") {
        if !v.is_empty() {
            return PathBuf::from(v).join(".rd-pc-agent");
        }
    }
    std::env::temp_dir().join("rd-pc-agent")
}

pub fn default_config_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn default_token_path() -> PathBuf {
    data_dir().join("token.dpapi")
}

pub fn default_log_path() -> PathBuf {
    data_dir().join("logs").join("agent.log")
}

/// Load a config file. `Ok(None)` when the file does not exist.
pub fn load(path: &Path) -> Result<Option<Config>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let mut cfg: Config = serde_json::from_str(&text)
                .map_err(|e| format!("invalid config {}: {e}", path.display()))?;
            cfg.normalize()?;
            Ok(Some(cfg))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read config {}: {e}", path.display())),
    }
}

/// Save a config file (creating parent directories).
pub fn save(path: &Path, cfg: &Config) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(cfg).map_err(|e| format!("serialize config: {e}"))?;
    std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_and_urls() {
        let mut c = Config::new(" http://127.0.0.1:27183/ ", Some("  My PC "));
        c.normalize().unwrap();
        assert_eq!(c.relay_url, "http://127.0.0.1:27183");
        assert_eq!(c.ws_url(), "ws://127.0.0.1:27183/ws");
        assert_eq!(c.http_base(), "http://127.0.0.1:27183");
        assert_eq!(c.name, "My PC");
        assert_eq!(c.platform, "windows");

        let mut s = Config::new("https://relay.example.com", None);
        s.normalize().unwrap();
        assert_eq!(s.ws_url(), "wss://relay.example.com/ws");

        let mut bad = Config::new("ftp://x", None);
        assert!(bad.normalize().is_err());
        let mut empty = Config::new("  ", None);
        assert!(empty.normalize().is_err());
    }

    #[test]
    fn bad_enums_fall_back_to_defaults() {
        let mut c = Config::new("http://h:1", None);
        c.preset = "ultra".into();
        c.log_level = "verbose".into();
        c.name = "x".repeat(100);
        c.normalize().unwrap();
        assert_eq!(c.preset, "balanced");
        assert_eq!(c.log_level, "info");
        assert_eq!(c.name.chars().count(), 64);
    }

    #[test]
    fn roundtrip_file() {
        let dir = std::env::temp_dir().join(format!("rd-pc-agent-test-cfg-{}", std::process::id()));
        let path = dir.join("config.json");
        let mut c = Config::new("http://127.0.0.1:9000", Some("Box"));
        c.device_id = "dev_abc".into();
        c.normalize().unwrap();
        save(&path, &c).unwrap();
        let loaded = load(&path).unwrap().unwrap();
        assert_eq!(loaded, c);
        assert!(load(&dir.join("missing.json")).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
