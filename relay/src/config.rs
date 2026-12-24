//! Runtime configuration (environment variables, SECURITY.md §5 / ARCHITECTURE.md §7).

use std::path::PathBuf;

use rd_protocol::{
    HEARTBEAT_INTERVAL_MS, HEARTBEAT_TIMEOUT_MS, HELLO_TIMEOUT_MS, INVITE_TIMEOUT_MS,
    MAX_CONTROL_BYTES, MAX_QUEUED_FRAMES, PAIR_CODE_TTL_MS, WS_MESSAGE_LIMIT_BYTES,
};

/// Hard upper bound for the per-session frame size (512 KiB, protocol constant).
pub const MAX_FRAME_BYTES_HARD: usize = 524_288;

/// Lower bound accepted for `RELAY_MAX_CONTROL_BYTES`: P2P signalling carries
/// SDP/ICE payloads (typically 2–6 KiB, sometimes larger), so the control
/// message limit can never be configured below 32 KiB (docs/PROTOCOL.md §10).
pub const MIN_CONTROL_BYTES: usize = 32_768;

#[derive(Debug, Clone)]
pub struct Config {
    pub bind: String,
    pub port: u16,
    pub db_path: String,
    /// Public base URL of this relay, e.g. `https://relay.example.com` (same-origin check).
    pub public_url: String,
    /// When set, `POST /api/v1/devices/register` requires `X-Enroll-Secret`.
    pub enroll_secret: Option<String>,
    /// Require a logged-in relay account for host registration and pairing claims
    /// (default `true`; `RELAY_REQUIRE_ACCOUNT=0` restores the legacy open mode).
    pub require_account: bool,
    /// Allow new account registrations (`RELAY_ALLOW_REGISTRATION`, default `true`).
    pub allow_registration: bool,
    /// Invite code required by `POST /api/v1/auth/register` when set.
    pub signup_code: Option<String>,
    /// Username (compared after normalisation) that is promoted to `role=admin`
    /// on registration (`RELAY_ADMIN_USERNAME`).
    pub admin_username: Option<String>,
    /// Lifetime of a user session token in days (`RELAY_SESSION_TTL_DAYS`).
    pub session_ttl_days: u64,
    /// Maximum hosts one account may register (`RELAY_MAX_HOSTS_PER_USER`).
    pub max_hosts_per_user: u32,
    /// Account register/login requests allowed per IP per minute (`RELAY_AUTH_PER_MIN`).
    pub auth_per_min: u32,
    /// Extra browser origins allowed for WS upgrades and `pairing/claim`.
    pub allowed_origins: Vec<String>,
    /// Trust `X-Forwarded-For` for client IP (enable only behind a reverse proxy).
    pub trust_proxy: bool,
    pub log_level: String,
    /// Directory with the built PWA (`clients/web`); `None` → no static hosting.
    pub static_dir: Option<PathBuf>,
    pub audit_retention_days: u64,

    // ---- protocol tunables ----
    pub max_control_bytes: usize,
    pub max_frame_bytes: usize,
    pub session_queue_frames: usize,
    pub hello_timeout_ms: u64,
    pub heartbeat_interval_ms: u64,
    pub heartbeat_timeout_ms: u64,
    pub invite_timeout_ms: u64,
    pub pair_code_ttl_ms: u64,

    // ---- rate limits (PROTOCOL.md §12) ----
    pub register_per_min: u32,
    pub claim_per_min: u32,
    pub code_min_interval_ms: u64,
    pub code_hourly: u32,
    pub pair_max_attempts: u32,
    pub input_max_per_sec: u32,
    pub input_burst: u32,
    pub input_over_limit_close_ms: u64,
    pub stream_configure_per_sec: u32,
    pub mode_set_min_interval_ms: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            bind: "127.0.0.1".into(),
            port: 27183,
            db_path: "data/relay.db".into(),
            public_url: "http://localhost:27183".into(),
            enroll_secret: None,
            require_account: true,
            allow_registration: true,
            signup_code: None,
            admin_username: None,
            session_ttl_days: 30,
            max_hosts_per_user: 20,
            auth_per_min: 20,
            allowed_origins: Vec::new(),
            trust_proxy: false,
            log_level: "info".into(),
            static_dir: None,
            audit_retention_days: 30,
            max_control_bytes: MAX_CONTROL_BYTES,
            max_frame_bytes: MAX_FRAME_BYTES_HARD,
            session_queue_frames: MAX_QUEUED_FRAMES,
            hello_timeout_ms: HELLO_TIMEOUT_MS,
            heartbeat_interval_ms: HEARTBEAT_INTERVAL_MS,
            heartbeat_timeout_ms: HEARTBEAT_TIMEOUT_MS,
            invite_timeout_ms: INVITE_TIMEOUT_MS,
            pair_code_ttl_ms: PAIR_CODE_TTL_MS,
            register_per_min: 5,
            claim_per_min: 10,
            code_min_interval_ms: 5_000,
            code_hourly: 10,
            pair_max_attempts: 5,
            input_max_per_sec: 60,
            input_burst: 120,
            input_over_limit_close_ms: 5_000,
            stream_configure_per_sec: 5,
            mode_set_min_interval_ms: 2_000,
        }
    }
}

impl Config {
    /// Config for in-process tests: no static hosting, loopback, trust-proxy on so
    /// tests can address clients by `X-Forwarded-For`.
    pub fn for_tests() -> Self {
        Config {
            trust_proxy: true,
            log_level: "warn".into(),
            // Legacy tests exercise the pre-account protocol; account tests opt in
            // with `Config { require_account: true, ..Config::for_tests() }`.
            require_account: false,
            ..Config::default()
        }
    }

    /// Load from the process environment. Invalid numeric values fall back to the
    /// default and emit a warning (collected in the returned vector).
    pub fn from_env() -> (Config, Vec<String>) {
        let mut cfg = Config::default();
        let mut warnings = Vec::new();
        let get = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());

        if let Some(v) = get("RELAY_BIND") {
            cfg.bind = v.trim().to_string();
        }
        if let Some(v) = get("RELAY_PORT") {
            match v.trim().parse::<u16>() {
                Ok(p) => cfg.port = p,
                Err(_) => warnings.push(format!("RELAY_PORT={v:?} is not a valid u16; using {}", cfg.port)),
            }
        }
        if let Some(v) = get("RELAY_DB_PATH") {
            cfg.db_path = v.trim().to_string();
        }
        if let Some(v) = get("RELAY_PUBLIC_URL") {
            cfg.public_url = v.trim().trim_end_matches('/').to_string();
        }
        cfg.enroll_secret = get("RELAY_ENROLL_SECRET").map(|v| v.trim().to_string());
        cfg.require_account = parse_bool(&get, "RELAY_REQUIRE_ACCOUNT", true, &mut warnings);
        cfg.allow_registration = parse_bool(&get, "RELAY_ALLOW_REGISTRATION", true, &mut warnings);
        cfg.signup_code = get("RELAY_SIGNUP_CODE").map(|v| v.trim().to_string());
        cfg.admin_username = get("RELAY_ADMIN_USERNAME").map(|v| v.trim().to_ascii_lowercase());
        cfg.session_ttl_days = parse_num(&get, "RELAY_SESSION_TTL_DAYS", 30, 1, 365, &mut warnings);
        cfg.max_hosts_per_user = parse_num(&get, "RELAY_MAX_HOSTS_PER_USER", 20, 1, 1000, &mut warnings) as u32;
        cfg.auth_per_min = parse_num(&get, "RELAY_AUTH_PER_MIN", 20, 1, 1000, &mut warnings) as u32;
        if let Some(v) = get("RELAY_ALLOWED_ORIGINS") {
            cfg.allowed_origins = v
                .split(',')
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        if let Some(v) = get("RELAY_TRUST_PROXY") {
            cfg.trust_proxy = matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
        }
        if let Some(v) = get("RELAY_LOG_LEVEL") {
            cfg.log_level = v.trim().to_string();
        }
        if let Some(v) = get("RELAY_STATIC_DIR") {
            let p = PathBuf::from(v.trim());
            if p.join("index.html").is_file() {
                cfg.static_dir = Some(p);
            } else {
                warnings.push(format!(
                    "RELAY_STATIC_DIR={} does not contain index.html; static hosting disabled",
                    p.display()
                ));
            }
        } else {
            cfg.static_dir = resolve_static_dir(None);
        }
        cfg.audit_retention_days = parse_num(&get, "RELAY_AUDIT_RETENTION_DAYS", 30, 1, 3650, &mut warnings);

        let max_control = parse_num(&get, "RELAY_MAX_CONTROL_BYTES", MAX_CONTROL_BYTES as u64, MIN_CONTROL_BYTES as u64, WS_MESSAGE_LIMIT_BYTES as u64, &mut warnings);
        cfg.max_control_bytes = max_control as usize;
        let max_frame = parse_num(&get, "RELAY_MAX_FRAME_BYTES", MAX_FRAME_BYTES_HARD as u64, 4096, WS_MESSAGE_LIMIT_BYTES as u64, &mut warnings);
        cfg.max_frame_bytes = max_frame as usize;
        cfg.session_queue_frames = parse_num(&get, "RELAY_SESSION_QUEUE_FRAMES", MAX_QUEUED_FRAMES as u64, 1, 1024, &mut warnings) as usize;

        cfg.register_per_min = parse_num(&get, "RELAY_REGISTER_PER_MIN", 5, 1, 10_000, &mut warnings) as u32;
        cfg.claim_per_min = parse_num(&get, "RELAY_CLAIM_PER_MIN", 10, 1, 10_000, &mut warnings) as u32;

        (cfg, warnings)
    }
}

fn parse_num(
    get: &impl Fn(&str) -> Option<String>,
    key: &str,
    default: u64,
    min: u64,
    max: u64,
    warnings: &mut Vec<String>,
) -> u64 {
    match get(key) {
        None => default,
        Some(raw) => match raw.trim().parse::<u64>() {
            Ok(n) if (min..=max).contains(&n) => n,
            Ok(n) => {
                warnings.push(format!("{key}={n} out of range [{min},{max}]; clamped"));
                n.clamp(min, max)
            }
            Err(_) => {
                warnings.push(format!("{key}={raw:?} is not an integer; using {default}"));
                default
            }
        },
    }
}

fn parse_bool(
    get: &impl Fn(&str) -> Option<String>,
    key: &str,
    default: bool,
    warnings: &mut Vec<String>,
) -> bool {
    match get(key) {
        None => default,
        Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" => false,
            _ => {
                warnings.push(format!("{key}={raw:?} is not a boolean; using {default}"));
                default
            }
        },
    }
}

/// Locate the built PWA directory: explicit path, else `clients/web` relative to the
/// CWD / its parent / the relay crate manifest.
pub fn resolve_static_dir(explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        let p = PathBuf::from(p);
        return if p.join("index.html").is_file() { Some(p) } else { None };
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("clients").join("web"));
        candidates.push(cwd.join("..").join("clients").join("web"));
    }
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("clients").join("web"));
    candidates.into_iter().find(|p| p.join("index.html").is_file())
}

/// Normalise an origin / base URL to `scheme://authority` (lowercase, no trailing slash).
pub fn origin_of(url: &str) -> String {
    let u = url.trim();
    let u = u.strip_suffix('/').unwrap_or(u);
    match u.find("://") {
        Some(i) => {
            let rest = &u[i + 3..];
            let authority = rest.split('/').next().unwrap_or(rest);
            format!("{}://{}", u[..i].to_ascii_lowercase(), authority.to_ascii_lowercase())
        }
        None => u.to_ascii_lowercase(),
    }
}
