//! 「远程控制」页：配对、主机列表、WebSocket 会话、画面渲染与输入注入。

use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, CornerRadius, FontId, Layout, PointerButton, Pos2,
    Rect, RichText, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2,
};
use rd_pc_agent::client_actions::{
    key_action, key_press, norm_point, pointer_button, pointer_click, pointer_move,
    pointer_scroll, scroll_notches_from_points, text_actions, CapabilityGate,
};
use rd_pc_agent::client_local::{
    controller_session_decision, default_profile_path, load_profile, normalize_pair_code,
    normalize_relay_url, parse_pairings, save_profile, ClientProfile, ControllerSessionDecision,
    HostEntry,
};
use rd_pc_agent::rest::{ControllerSession, RestClient, RestError};
use rd_pc_agent::ws_client::{WsEvent, WsHandle, WsOptions};
use serde_json::Value;

use crate::account::{clear_account, snapshot, AccountPanel, AccountSlot};
use crate::theme;

const DEFAULT_RELAY: &str = "https://relay.683868.xyz";
const MOVE_INTERVAL: Duration = Duration::from_millis(30);
const REFRESH_INTERVAL: Duration = Duration::from_secs(8);
const FPS_WINDOW: Duration = Duration::from_millis(500);
const FPS_STALE: Duration = Duration::from_millis(1500);

// ---------------------------------------------------------------------------
// 基础类型
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Info,
    Ok,
    Warn,
    Err,
}

#[derive(Clone)]
struct StatusMsg {
    text: String,
    tone: Tone,
}

enum HttpMsg {
    Claimed {
        relay: String,
        controller_name: String,
        result: Result<rd_pc_agent::rest::ControllerClaim, RestError>,
    },
    Hosts {
        result: Result<Vec<HostEntry>, String>,
        /// Newly created account-bound controller session to persist.
        session: Option<ControllerSession>,
        /// True when the relay rejected the account session (401/403) while
        /// creating the controller session.
        auth_expired: bool,
        /// True when the refresh was triggered by the periodic timer.
        auto: bool,
    },
    Unpaired {
        device_id: String,
        name: String,
        result: Result<(), String>,
    },
}

struct FpsCounter {
    window_start: Instant,
    frames: u32,
    fps: f32,
}

impl FpsCounter {
    fn new() -> Self {
        Self {
            window_start: Instant::now(),
            frames: 0,
            fps: 0.0,
        }
    }

    fn reset(&mut self) {
        self.window_start = Instant::now();
        self.frames = 0;
        self.fps = 0.0;
    }

    fn tick(&mut self) -> f32 {
        self.frames += 1;
        let elapsed = self.window_start.elapsed();
        if elapsed >= FPS_WINDOW {
            self.fps = self.frames as f32 / elapsed.as_secs_f32();
            self.frames = 0;
            self.window_start = Instant::now();
        }
        self.fps
    }
}

// ---------------------------------------------------------------------------
// 纯辅助函数
// ---------------------------------------------------------------------------

/// Derive the relay WebSocket URL from the HTTP base URL.
///
/// `http://host:port[/prefix]` → `ws://host:port[/prefix]/ws`.
pub fn ws_url_from_base(base: &str) -> Result<String, String> {
    let base = base.trim().trim_end_matches('/');
    let (scheme, rest) = base
        .split_once("://")
        .ok_or_else(|| "中继地址缺少协议前缀（应形如 http://127.0.0.1:27183）".to_string())?;
    let ws_scheme = match scheme.to_ascii_lowercase().as_str() {
        "http" | "ws" => "ws",
        "https" | "wss" => "wss",
        other => return Err(format!("不支持的协议：{other}（请使用 http/https）")),
    };
    if rest.is_empty() {
        return Err("中继地址缺少主机名".to_string());
    }
    let rest = rest.trim_end_matches('/');
    let path = if rest.ends_with("/ws") {
        rest.to_string()
    } else {
        format!("{rest}/ws")
    };
    Ok(format!("{ws_scheme}://{path}"))
}

/// Fit an image of `img_w × img_h` into `container`, preserving aspect ratio.
fn fit_rect(container: Rect, img_w: f32, img_h: f32) -> Rect {
    if img_w <= 0.0 || img_h <= 0.0 || container.width() <= 1.0 || container.height() <= 1.0 {
        return container;
    }
    let aspect = img_w / img_h;
    let cw = container.width();
    let ch = container.height();
    let (w, h) = if cw / ch > aspect {
        (ch * aspect, ch)
    } else {
        (cw, cw / aspect)
    };
    Rect::from_center_size(container.center(), Vec2::new(w.max(1.0), h.max(1.0)))
}

fn short_id(id: &str) -> String {
    if id.len() <= 12 {
        id.to_string()
    } else {
        format!("{}…", &id[..12])
    }
}

fn empty_gate() -> CapabilityGate {
    CapabilityGate::from_parts(Vec::new(), Vec::new(), false, false)
}

fn key_supported(gate: &CapabilityGate, code: &str) -> bool {
    key_press(code).map(|a| gate.allows(&a)).unwrap_or(false)
}

fn friendly_pair_error(e: &RestError) -> String {
    let hint = match e.code.as_str() {
        "PAIR_CODE_INVALID" => "配对码不正确或已被使用，请在主机上重新生成",
        "PAIR_CODE_EXPIRED" => "配对码已过期，请在主机上重新生成",
        "PAIR_CODE_USED" => "配对码已被使用，请在主机上重新生成",
        "PAIRING_CODE_INVALID" | "INVALID_PAIR_CODE" => "配对码不正确，请检查后重试",
        "RATE_LIMITED" | "TOO_MANY_REQUESTS" => "尝试过于频繁，请稍后再试",
        "INVALID_REQUEST" | "BAD_REQUEST" => "配对信息格式不正确",
        "CONTROLLER_LIMIT" | "TOO_MANY_PAIRINGS" => "该主机的配对数量已达上限",
        _ => "",
    };
    if hint.is_empty() {
        e.to_string()
    } else {
        format!("{hint}（{}）", e)
    }
}

fn friendly_hosts_error(e: &RestError) -> String {
    match e.status {
        Some(401) | Some(403) => {
            format!("控制端身份无效或已过期（{}），请重新使用配对码配对", e.code)
        }
        _ => e.to_string(),
    }
}

fn preset_label(id: &str) -> &'static str {
    match id {
        "low" => "流畅 640",
        "high" => "高清 1280",
        "custom" => "自定义",
        _ => "均衡 960",
    }
}

/// Protocol v1.5 preset table (mirrors `rd_protocol::presets`):
/// `(id, label, long_edge, fps, quality, max_bitrate_kbps)`.
const PRESET_TABLE: [(&str, &str, u32, u32, u32, u32); 3] = [
    ("low", "流畅 640", 640, 30, 50, 4000),
    ("balanced", "均衡 960", 960, 60, 60, 12000),
    ("high", "高清 1280", 1280, 60, 70, 25000),
];

/// Frame-rate choices offered by the controller (beyond the host's ceiling
/// they are shown disabled).
const FPS_CHOICES: [u32; 5] = [30, 60, 120, 144, 165];

/// JPEG quality choices (`(quality, label)`).
const QUALITY_CHOICES: [(u32, &str); 5] = [
    (45, "流畅 45"),
    (55, "标准 55"),
    (65, "高清 65"),
    (75, "超清 75"),
    (85, "原画 85"),
];

/// Bitrate choices in kbps (`(kbps, label)`).
const BITRATE_CHOICES: [(u32, &str); 7] = [
    (2000, "2 Mbps"),
    (4000, "4 Mbps"),
    (8000, "8 Mbps"),
    (12000, "12 Mbps"),
    (20000, "20 Mbps"),
    (30000, "30 Mbps"),
    (50000, "50 Mbps"),
];

fn kbps_text(kbps: u32) -> String {
    if kbps == 0 {
        "不限".to_string()
    } else if kbps % 1000 == 0 {
        format!("{} Mbps", kbps / 1000)
    } else {
        format!("{:.1} Mbps", kbps as f32 / 1000.0)
    }
}

/// FPS ceiling from the relay limit and the host's capture ceiling
/// (0 = unknown, treated as the protocol maximum of 240).
fn fps_cap_of(max_stream_fps: u32, capture_max_fps: u32) -> u32 {
    let mut cap = 240u32;
    if max_stream_fps > 0 {
        cap = cap.min(max_stream_fps);
    }
    if capture_max_fps > 0 {
        cap = cap.min(capture_max_fps);
    }
    cap
}

/// Resolve the full spec for a preset + explicit UI overrides:
/// `(fps, long_edge, quality, max_bitrate_kbps)`.
fn resolve_spec(
    preset: &str,
    fps_override: Option<u32>,
    quality_override: Option<u32>,
    bitrate_override: Option<u32>,
    fps_cap: u32,
) -> (u32, u32, u32, u32) {
    let row = Controller::preset_row(preset);
    let fps = fps_override.unwrap_or(row.3).min(fps_cap).max(1);
    let quality = quality_override.unwrap_or(row.4);
    let kbps = bitrate_override.unwrap_or(row.5);
    (fps, row.2, quality, kbps)
}

/// Convert Unix seconds/milliseconds to a short UTC date-time label.
fn format_timestamp(raw: u64) -> String {
    if raw == 0 {
        return "—".to_string();
    }
    let secs = if raw > 100_000_000_000 { raw / 1000 } else { raw } as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (hour, minute) = (rem / 3600, (rem % 3600) / 60);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {hour:02}:{minute:02} UTC")
}

fn egui_key_to_code(key: egui::Key) -> Option<&'static str> {
    use egui::Key;
    Some(match key {
        Key::Enter => "Enter",
        Key::Escape => "Escape",
        Key::Tab => "Tab",
        Key::Backspace => "Backspace",
        Key::Delete => "Delete",
        Key::Insert => "Insert",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "PageUp",
        Key::PageDown => "PageDown",
        Key::ArrowUp => "ArrowUp",
        Key::ArrowDown => "ArrowDown",
        Key::ArrowLeft => "ArrowLeft",
        Key::ArrowRight => "ArrowRight",
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        _ => return None,
    })
}

fn egui_modifiers(mods: &egui::Modifiers) -> Vec<String> {
    let mut out = Vec::new();
    if mods.shift {
        out.push("ShiftLeft".to_string());
    }
    if mods.ctrl || mods.command {
        out.push("ControlLeft".to_string());
    }
    if mods.alt {
        out.push("AltLeft".to_string());
    }
    out
}

/// Choose the controller identity (`controller_id`, `controller_token`) used
/// for a WebSocket session or pairing-management call.
///
/// Account-source hosts are driven with the account-bound controller session;
/// explicitly paired hosts prefer the pairing-claim identity, falling back to
/// the account session (and vice versa) when one is missing.
fn pick_connection_identity(
    profile: &ClientProfile,
    host: Option<&HostEntry>,
) -> Option<(String, String)> {
    let session = if profile.has_session_controller() {
        Some((
            profile.session_controller_id.clone(),
            profile.session_controller_token.clone(),
        ))
    } else {
        None
    };
    let paired = if profile.has_controller() {
        Some((profile.controller_id.clone(), profile.controller_token.clone()))
    } else {
        None
    };
    let prefer_account = host.map(|h| h.is_account_source()).unwrap_or(false);
    if prefer_account {
        session.or(paired)
    } else {
        paired.or(session)
    }
}

// ---------------------------------------------------------------------------
// 控制器状态
// ---------------------------------------------------------------------------

pub struct Controller {
    data_dir: std::path::PathBuf,
    profile_path: std::path::PathBuf,
    profile: ClientProfile,
    account: AccountSlot,
    account_panel: AccountPanel,
    was_logged_in: bool,

    relay_input: String,
    controller_name: String,
    code_input: String,
    pairing_busy: bool,
    status: Option<StatusMsg>,

    hosts: Vec<HostEntry>,
    hosts_busy: bool,
    hosts_loaded: bool,
    last_refresh: Option<Instant>,
    selected_host: Option<String>,
    unpair_confirm: Option<(String, String)>,

    http_tx: Sender<HttpMsg>,
    http_rx: Receiver<HttpMsg>,

    ws: Option<WsHandle>,
    session: Option<rd_pc_agent::ws_client::SessionInfo>,
    gate: CapabilityGate,

    texture: Option<TextureHandle>,
    frame_size: (u16, u16),
    last_frame_seq: Option<u32>,
    last_frame_at: Option<Instant>,
    fps: FpsCounter,
    display_fps: f32,
    host_fps: u32,
    rtt_ms: Option<u64>,
    frames_received: u64,
    frames_decode_failed: u64,

    preset: String,
    /// Explicit overrides sent on top of the preset base (`None` = follow the
    /// preset). Kept in sync with the host's `stream.state`.
    fps_override: Option<u32>,
    quality_override: Option<u32>,
    bitrate_override: Option<u32>,
    text_input: String,
    keyboard_captured: bool,

    drag_active: bool,
    drag_last_sent: Option<Instant>,
    last_move_sent: Option<Instant>,
    drag_last_norm: Option<(f64, f64)>,
}

impl Controller {
    pub fn new(data_dir: std::path::PathBuf, account: AccountSlot) -> Self {
        let profile_path = default_profile_path(&data_dir);
        let (profile, load_err) = match load_profile(&profile_path) {
            Ok(Some(p)) => (p, None),
            Ok(None) => (ClientProfile::default(), None),
            Err(e) => (ClientProfile::default(), Some(e)),
        };
        let relay_input = if profile.relay_url.trim().is_empty() {
            std::env::var("RDPC_RELAY_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_RELAY.to_string())
        } else {
            profile.relay_url.clone()
        };
        let controller_name = if profile.controller_name.trim().is_empty() {
            "Windows 控制端".to_string()
        } else {
            profile.controller_name.clone()
        };
        let (http_tx, http_rx) = mpsc::channel();
        let account_panel = AccountPanel::new(data_dir.clone());
        let was_logged_in = snapshot(&account).is_logged_in();
        let mut st = Self {
            data_dir,
            profile_path,
            profile,
            account,
            account_panel,
            was_logged_in,
            relay_input,
            controller_name,
            code_input: String::new(),
            pairing_busy: false,
            status: None,
            hosts: Vec::new(),
            hosts_busy: false,
            hosts_loaded: false,
            last_refresh: None,
            selected_host: None,
            unpair_confirm: None,
            http_tx,
            http_rx,
            ws: None,
            session: None,
            gate: empty_gate(),
            texture: None,
            frame_size: (0, 0),
            last_frame_seq: None,
            last_frame_at: None,
            fps: FpsCounter::new(),
            display_fps: 0.0,
            host_fps: 0,
            rtt_ms: None,
            frames_received: 0,
            frames_decode_failed: 0,
            preset: "balanced".to_string(),
            fps_override: None,
            quality_override: None,
            bitrate_override: None,
            text_input: String::new(),
            keyboard_captured: false,
            drag_active: false,
            drag_last_sent: None,
            last_move_sent: None,
            drag_last_norm: None,
        };
        if let Some(err) = load_err {
            st.set_status(format!("读取本地控制端配置失败：{err}"), Tone::Err);
        }
        st
    }

    /// Kick off the first device-list refresh if the account is logged in.
    pub fn bootstrap(&mut self, ctx: &egui::Context) {
        if snapshot(&self.account).is_logged_in()
            && (self.profile.has_controller() || self.profile.has_session_controller())
        {
            self.refresh_hosts(ctx);
        }
    }

    /// Normalised relay base currently configured (for the login screen).
    pub fn current_relay(&self) -> String {
        normalize_relay_url(&self.relay_input).unwrap_or_else(|_| DEFAULT_RELAY.to_string())
    }

    fn set_status(&mut self, text: impl Into<String>, tone: Tone) {
        self.status = Some(StatusMsg {
            text: text.into(),
            tone,
        });
    }

    // ---------------------------- REST 操作 ----------------------------

    fn paired_relay(&self) -> Result<String, String> {
        let raw = if self.profile.relay_url.trim().is_empty() {
            self.relay_input.as_str()
        } else {
            self.profile.relay_url.as_str()
        };
        normalize_relay_url(raw)
    }

    fn relay_edited(&self) -> bool {
        if self.profile.relay_url.trim().is_empty() {
            return false;
        }
        match (
            normalize_relay_url(&self.relay_input),
            normalize_relay_url(&self.profile.relay_url),
        ) {
            (Ok(a), Ok(b)) => a != b,
            _ => true,
        }
    }

    fn start_pair(&mut self, ctx: &egui::Context) {
        if self.pairing_busy {
            return;
        }
        let code = match normalize_pair_code(&self.code_input) {
            Ok(c) => c,
            Err(e) => {
                self.set_status(format!("配对失败：{e}"), Tone::Err);
                return;
            }
        };
        let relay = match normalize_relay_url(&self.relay_input) {
            Ok(r) => r,
            Err(e) => {
                self.set_status(format!("配对失败：{e}"), Tone::Err);
                return;
            }
        };
        let name = {
            let n = self.controller_name.trim();
            if n.is_empty() {
                "Windows 控制端".to_string()
            } else {
                n.to_string()
            }
        };
        self.pairing_busy = true;
        self.set_status("正在配对…", Tone::Info);
        let account_token = snapshot(&self.account).token_opt().map(str::to_string);
        let tx = self.http_tx.clone();
        thread::spawn(move || {
            let client = RestClient::new(&relay);
            let result = client
                .claim_pairing(account_token.as_deref(), &code, &name, "windows");
            let _ = tx.send(HttpMsg::Claimed {
                relay,
                controller_name: name,
                result,
            });
        });
        ctx.request_repaint();
    }

    fn refresh_hosts(&mut self, ctx: &egui::Context) {
        self.refresh_hosts_inner(ctx, false);
    }

    fn refresh_hosts_inner(&mut self, ctx: &egui::Context, auto: bool) {
        if self.hosts_busy {
            return;
        }
        let acct = snapshot(&self.account);
        let Some(account_token) = acct.token_opt().map(str::to_string) else {
            if !auto {
                self.set_status("请先登录账号，再刷新设备列表", Tone::Warn);
            }
            return;
        };
        if self.relay_edited() {
            if !auto {
                self.set_status(
                    "中继地址与已保存记录不一致：请重新配对或改回原中继地址",
                    Tone::Warn,
                );
            }
            return;
        }
        let relay = match self.paired_relay().or_else(|_| normalize_relay_url(&self.relay_input)) {
            Ok(r) => r,
            Err(e) => {
                if !auto {
                    self.set_status(format!("获取设备列表失败：{e}"), Tone::Err);
                }
                return;
            }
        };
        let name = {
            let n = self.controller_name.trim();
            if n.is_empty() {
                "PC 控制端".to_string()
            } else {
                n.to_string()
            }
        };
        let cached_token = self.profile.session_controller_token.clone();
        let cached_id = self.profile.session_controller_id.clone();
        let has_cached = self.profile.has_session_controller();
        self.hosts_busy = true;
        let tx = self.http_tx.clone();
        thread::spawn(move || {
            let client = RestClient::new(&relay);
            let mut created: Option<ControllerSession> = None;
            let mut auth_expired = false;

            let mut token: Option<String> = if has_cached {
                Some(cached_token)
            } else {
                None
            };

            // Decide whether the cached account-bound controller identity can
            // be reused, or a fresh session must be created.
            let mut decision = controller_session_decision(has_cached, None);
            if has_cached {
                match client.list_controller_pairings(token.as_deref().unwrap_or("")) {
                    Ok(v) => {
                        let _ = tx.send(HttpMsg::Hosts {
                            result: parse_pairings(&v),
                            session: None,
                            auth_expired: false,
                            auto,
                        });
                        return;
                    }
                    Err(e) => {
                        decision = controller_session_decision(has_cached, Some(e.is_auth_error()));
                        if decision == ControllerSessionDecision::Fail {
                            let _ = tx.send(HttpMsg::Hosts {
                                result: Err(friendly_hosts_error(&e)),
                                session: None,
                                auth_expired: false,
                                auto,
                            });
                            return;
                        }
                    }
                }
            }

            if decision == ControllerSessionDecision::Recreate {
                match client.create_controller_session(&account_token, &name, "windows", Some(cached_id.as_str())) {
                    Ok(s) => {
                        token = Some(s.controller_token.clone());
                        created = Some(s);
                    }
                    Err(e) => {
                        auth_expired = e.is_auth_error();
                        let msg = if auth_expired {
                            "账号登录已失效，请重新登录".to_string()
                        } else {
                            format!("创建控制端会话失败: {e}")
                        };
                        let _ = tx.send(HttpMsg::Hosts {
                            result: Err(msg),
                            session: None,
                            auth_expired,
                            auto,
                        });
                        return;
                    }
                }
            }

            let result = match token.as_deref() {
                Some(t) => match client.list_controller_pairings(t) {
                    Ok(v) => parse_pairings(&v),
                    Err(e) => {
                        if e.is_auth_error() {
                            auth_expired = true;
                        }
                        Err(friendly_hosts_error(&e))
                    }
                },
                None => Err("缺少控制端令牌".to_string()),
            };
            let _ = tx.send(HttpMsg::Hosts {
                result,
                session: created,
                auth_expired,
                auto,
            });
        });
        ctx.request_repaint();
    }

    fn host_identity(&self, device_id: &str) -> Option<(String, String)> {
        let host = self.hosts.iter().find(|h| h.device_id == device_id);
        pick_connection_identity(&self.profile, host)
    }

    fn start_unpair(&mut self, device_id: String, name: String) {
        let Some((_, token)) = self.host_identity(&device_id) else {
            self.set_status("缺少控制端身份，请刷新设备列表后重试", Tone::Warn);
            return;
        };
        let relay = match self.paired_relay().or_else(|_| normalize_relay_url(&self.relay_input)) {
            Ok(r) => r,
            Err(e) => {
                self.set_status(format!("解除配对失败：{e}"), Tone::Err);
                return;
            }
        };
        let tx = self.http_tx.clone();
        thread::spawn(move || {
            let client = RestClient::new(&relay);
            let result = client
                .delete_controller_pairing(&token, &device_id)
                .map_err(|e| friendly_hosts_error(&e));
            let _ = tx.send(HttpMsg::Unpaired {
                device_id,
                name,
                result,
            });
        });
    }

    fn poll_http(&mut self, ctx: &egui::Context) {
        let mut got_any = false;
        while let Ok(msg) = self.http_rx.try_recv() {
            got_any = true;
            match msg {
                HttpMsg::Claimed {
                    relay,
                    controller_name,
                    result,
                } => {
                    self.pairing_busy = false;
                    match result {
                        Ok(claim) => {
                            let host_label = format!("{}（{}）", claim.host_name, claim.host_device_id);
                            self.profile.relay_url = relay.clone();
                            self.profile.controller_name = controller_name.clone();
                            self.profile.apply_claim(&claim);
                            // Keep the account session fields in the profile we are about to
                            // write, otherwise saving the pairing identity would wipe them.
                            let acct = snapshot(&self.account);
                            self.profile.account_token = acct.token;
                            self.profile.account_username = acct.username;
                            match save_profile(&self.profile_path, &self.profile) {
                                Ok(()) => {
                                    self.relay_input = relay;
                                    self.controller_name = controller_name;
                                    self.code_input.clear();
                                    self.hosts.clear();
                                    self.hosts_loaded = false;
                                    self.selected_host = None;
                                    self.unpair_confirm = None;
                                    self.set_status(
                                        format!("配对成功：已绑定主机 {host_label}"),
                                        Tone::Ok,
                                    );
                                    self.refresh_hosts(ctx);
                                }
                                Err(e) => {
                                    self.set_status(
                                        format!("配对成功但保存控制端身份失败：{e}"),
                                        Tone::Err,
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            let code = e.code.as_str();
                            if matches!(code, "AUTH_REQUIRED" | "AUTH_FAILED") {
                                clear_account(&self.account, &self.data_dir);
                                self.hosts.clear();
                                self.hosts_loaded = false;
                                self.selected_host = None;
                                self.set_status(
                                    "账号登录已失效，请在「中继账号」重新登录后再配对",
                                    Tone::Err,
                                );
                            } else {
                                self.set_status(format!("配对失败：{}", friendly_pair_error(&e)), Tone::Err);
                            }
                        }
                    }
                }
                HttpMsg::Hosts {
                    result,
                    session,
                    auth_expired,
                    auto,
                } => {
                    self.hosts_busy = false;
                    self.last_refresh = Some(Instant::now());
                    if let Some(mut s) = session {
                        // Persist the new account-bound controller identity,
                        // keeping the logged-in account fields in sync.
                        self.profile.apply_session_controller(&s);
                        self.profile.relay_url = self.paired_relay().unwrap_or_else(|_| self.current_relay());
                        let acct = snapshot(&self.account);
                        self.profile.account_token = acct.token;
                        self.profile.account_username = acct.username;
                        // Keep the package's relay field in sync too.
                        s.proto = s.proto.max(1);
                        match save_profile(&self.profile_path, &self.profile) {
                            Ok(()) => {}
                            Err(e) => {
                                self.set_status(
                                    format!("保存控制端会话失败：{e}"),
                                    Tone::Err,
                                );
                            }
                        }
                    }
                    if auth_expired {
                        clear_account(&self.account, &self.data_dir);
                        self.hosts.clear();
                        self.hosts_loaded = false;
                        self.selected_host = None;
                        self.set_status("账号登录已失效，请重新登录", Tone::Err);
                    } else {
                        let was_loaded = self.hosts_loaded;
                        let old_summary = (
                            self.hosts.len(),
                            self.hosts.iter().filter(|h| h.online).count(),
                        );
                        self.hosts_loaded = true;
                        match result {
                            Ok(list) => {
                                let online = list.iter().filter(|h| h.online).count();
                                let prev_selected = self.selected_host.clone();
                                self.hosts = list;
                                let still_there = prev_selected
                                    .as_deref()
                                    .map(|id| self.hosts.iter().any(|h| h.device_id == id))
                                    .unwrap_or(false);
                                if !still_there {
                                    self.selected_host = self
                                        .hosts
                                        .iter()
                                        .find(|h| h.online)
                                        .or_else(|| self.hosts.first())
                                        .map(|h| h.device_id.clone());
                                }
                                let summary_changed = old_summary
                                    != (self.hosts.len(), online);
                                if !auto || !was_loaded || summary_changed {
                                    self.set_status(
                                        format!(
                                            "设备列表已刷新：{} 台设备，{} 台在线",
                                            self.hosts.len(),
                                            online
                                        ),
                                        Tone::Info,
                                    );
                                }
                            }
                            Err(e) => {
                                self.hosts_loaded = true;
                                if !auto || !was_loaded {
                                    self.set_status(format!("获取设备列表失败：{e}"), Tone::Err);
                                }
                            }
                        }
                    }
                }
                HttpMsg::Unpaired {
                    device_id,
                    name,
                    result,
                } => {
                    match result {
                        Ok(()) => {
                            self.hosts.retain(|h| h.device_id != device_id);
                            if self.selected_host.as_deref() == Some(device_id.as_str()) {
                                self.selected_host = self
                                    .hosts
                                    .iter()
                                    .find(|h| h.online)
                                    .or_else(|| self.hosts.first())
                                    .map(|h| h.device_id.clone());
                            }
                            let active_this_host = self
                                .session
                                .as_ref()
                                .map(|s| s.host_device_id == device_id)
                                .unwrap_or(false);
                            if active_this_host {
                                self.disconnect();
                            }
                            let label = if name.trim().is_empty() {
                                short_id(&device_id)
                            } else {
                                name
                            };
                            self.set_status(format!("已解除与「{label}」的配对"), Tone::Ok);
                        }
                        Err(e) => {
                            self.set_status(format!("解除配对失败：{e}"), Tone::Err);
                        }
                    }
                }
            }
        }
        if got_any || self.pairing_busy || self.hosts_busy {
            ctx.request_repaint();
        }
    }

    // ---------------------------- WS 会话 ----------------------------

    fn reset_media(&mut self) {
        self.session = None;
        self.gate = empty_gate();
        self.texture = None;
        self.frame_size = (0, 0);
        self.last_frame_seq = None;
        self.last_frame_at = None;
        self.fps.reset();
        self.display_fps = 0.0;
        self.host_fps = 0;
        self.rtt_ms = None;
        self.keyboard_captured = false;
        self.drag_active = false;
        self.drag_last_sent = None;
        self.last_move_sent = None;
        self.drag_last_norm = None;
    }

    fn disconnect(&mut self) {
        if let Some(mut ws) = self.ws.take() {
            ws.shutdown();
        }
        self.reset_media();
        self.frames_received = 0;
        self.frames_decode_failed = 0;
        self.set_status("已断开连接", Tone::Info);
    }

    fn connect(&mut self, ctx: &egui::Context) {
        let Some(host_device_id) = self.selected_host.clone() else {
            self.set_status("请先在左侧选择一台已配对的主机", Tone::Warn);
            return;
        };
        if !self.profile.has_controller() {
            self.set_status("尚未配对：请先输入 6 位配对码完成配对", Tone::Warn);
            return;
        }
        if self.relay_edited() {
            self.set_status(
                "中继地址与已配对记录不一致：请先使用新地址重新配对，或把地址改回已配对的中继",
                Tone::Warn,
            );
            return;
        }
        let relay = match self.paired_relay() {
            Ok(r) => r,
            Err(e) => {
                self.set_status(format!("连接失败：{e}"), Tone::Err);
                return;
            }
        };
        let ws_url = match ws_url_from_base(&relay) {
            Ok(u) => u,
            Err(e) => {
                self.set_status(format!("连接失败：{e}"), Tone::Err);
                return;
            }
        };
        let host_name = self
            .hosts
            .iter()
            .find(|h| h.device_id == host_device_id)
            .map(|h| {
                if h.name.trim().is_empty() {
                    h.device_id.clone()
                } else {
                    h.name.clone()
                }
            })
            .unwrap_or_else(|| short_id(&host_device_id));
        if let Some(mut ws) = self.ws.take() {
            ws.shutdown();
        }
        self.reset_media();
        self.frames_received = 0;
        self.frames_decode_failed = 0;
        self.text_input.clear();
        let client_name = {
            let n = self.controller_name.trim();
            if n.is_empty() {
                "Windows 控制端".to_string()
            } else {
                n.to_string()
            }
        };
        let opts = WsOptions {
            ws_url,
            token: self.profile.controller_token.clone(),
            controller_id: self.profile.controller_id.clone(),
            client_name,
            host_device_id,
            preset: self.preset.clone(),
        };
        self.ws = Some(WsHandle::start(opts));
        self.set_status(format!("正在连接主机「{host_name}」…"), Tone::Info);
        ctx.request_repaint();
    }

    fn set_preset(&mut self, preset: &str) {
        if self.preset == preset {
            return;
        }
        self.preset = preset.to_string();
        self.push_configure();
    }

    // ------------------------- 画面参数（帧率/画质/码率） -------------------------

    /// Mirror of protocol v1.5 preset table:
    /// `(id, label, long_edge, fps, quality, max_bitrate_kbps)`.
    fn preset_row(preset: &str) -> (&'static str, &'static str, u32, u32, u32, u32) {
        PRESET_TABLE
            .iter()
            .copied()
            .find(|r| r.0 == preset)
            .unwrap_or(PRESET_TABLE[1])
    }

    /// Upper bound for the fps dropdown:
    /// `min(relay limits.max_stream_fps, host capture max_fps)`, 240 if unknown.
    fn fps_cap(&self) -> u32 {
        fps_cap_of(
            self.session.as_ref().map(|s| s.max_stream_fps).unwrap_or(0),
            self.session
                .as_ref()
                .map(|s| s.capabilities.max_fps)
                .unwrap_or(0),
        )
    }

    /// Effective spec sent to the host: preset base + UI overrides.
    /// Returns `(fps, long_edge, quality, max_bitrate_kbps)`.
    fn effective_spec(&self) -> (u32, u32, u32, u32) {
        resolve_spec(
            &self.preset,
            self.fps_override,
            self.quality_override,
            self.bitrate_override,
            self.fps_cap(),
        )
    }

    /// Send the **complete** spec: the protocol treats the payload's `preset`
    /// as the base and resets omitted fields, so every field is always sent.
    fn push_configure(&mut self) {
        let (fps, long_edge, quality, kbps) = self.effective_spec();
        let label = preset_label(&self.preset);
        if self.session.is_none() {
            self.set_status(
                format!(
                    "已选择画面参数：{} · {fps} fps · q{quality} · {}（连接后生效）",
                    label,
                    kbps_text(kbps)
                ),
                Tone::Info,
            );
            return;
        }
        let sent = match self.ws.as_ref() {
            Some(ws) => ws.configure(
                &self.preset,
                Some(fps),
                Some(long_edge),
                Some(quality),
                Some(kbps),
            ),
            None => false,
        };
        if sent {
            self.set_status(
                format!(
                    "已请求主机应用画面参数：{} · {fps} fps · q{quality} · {}",
                    label,
                    kbps_text(kbps)
                ),
                Tone::Info,
            );
        } else {
            self.set_status("切换画面参数失败：连接已断开", Tone::Err);
        }
    }

    /// Adopt the host's stream spec after `session.opened`: a named preset means
    /// "follow preset"; a `custom` spec (host clamped an override) becomes an
    /// explicit override so the UI matches what the host is actually doing.
    fn adopt_stream_spec(&mut self, spec: &rd_pc_agent::ws_client::StreamSpec) {
        match spec.preset.as_str() {
            "low" | "balanced" | "high" => {
                self.preset = spec.preset.clone();
                self.fps_override = None;
                self.quality_override = None;
                self.bitrate_override = None;
            }
            "custom" => {
                self.fps_override = Some(spec.fps);
                self.quality_override = Some(spec.quality);
                self.bitrate_override = Some(spec.max_bitrate_kbps);
            }
            _ => {}
        }
    }

    fn poll_ws(&mut self, ctx: &egui::Context) {
        let mut events = Vec::new();
        let mut latest = None;
        if let Some(ws) = self.ws.as_mut() {
            events = ws.poll_events();
            latest = ws.take_latest_frame();
        }
        for ev in events {
            self.handle_ws_event(ev);
        }
        if let Some(frame) = latest {
            self.apply_frame(ctx, frame);
        }
        if self.ws.is_some() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    fn handle_ws_event(&mut self, ev: WsEvent) {
        match ev {
            WsEvent::Connecting { attempt } => {
                if attempt > 1 {
                    self.set_status(format!("正在重连中继（第 {attempt} 次）…"), Tone::Info);
                } else {
                    self.set_status("正在连接中继…", Tone::Info);
                }
            }
            WsEvent::Connected => {
                self.set_status("已连接中继，正在认证控制端…", Tone::Info);
            }
            WsEvent::HelloOk { .. } => {
                self.set_status("控制端已认证，正在请求远程会话…", Tone::Info);
            }
            WsEvent::SessionOpened(info) => {
                self.gate = CapabilityGate::from_parts(
                    info.capabilities.pointer.clone(),
                    info.capabilities.keys.clone(),
                    info.capabilities.key_injection,
                    info.capabilities.text,
                );
                self.host_fps = info.stream.actual_fps;
                self.adopt_stream_spec(&info.stream);
                self.last_frame_seq = None;
                self.last_frame_at = None;
                self.fps.reset();
                self.display_fps = 0.0;
                let caps = &info.capabilities;
                self.set_status(
                    format!(
                        "会话已建立：{}（{}）· 输入能力：指针[{}] 键盘[{}] 文字[{}]",
                        info.host_name,
                        info.host_platform,
                        if caps.pointer.is_empty() {
                            "旧版默认".to_string()
                        } else {
                            caps.pointer.join("/")
                        },
                        if caps.keys.is_empty() {
                            "旧版默认".to_string()
                        } else {
                            format!("{} 键", caps.keys.len())
                        },
                        if caps.text { "支持" } else { "不支持" }
                    ),
                    Tone::Ok,
                );
                self.session = Some(info);
            }
            WsEvent::StreamState(spec) => {
                if let Some(s) = self.session.as_mut() {
                    s.stream = spec;
                }
                if let Some(s) = self.session.as_ref() {
                    self.host_fps = s.stream.actual_fps;
                }
            }
            WsEvent::Frame(_) => {}
            WsEvent::Pong { rtt_ms } => {
                self.rtt_ms = Some(rtt_ms);
            }
            WsEvent::SessionError {
                code,
                message,
                retryable,
            } => {
                let suffix = if retryable { "（将自动重试）" } else { "" };
                self.set_status(format!("会话错误 {code}：{message}{suffix}"), Tone::Err);
            }
            WsEvent::SessionClosed {
                reason,
                detail,
                remote,
            } => {
                self.reset_media();
                let suffix = detail
                    .filter(|d| !d.trim().is_empty())
                    .map(|d| format!("（{d}）"))
                    .unwrap_or_default();
                let who = if remote { "主机/对端结束" } else { "本地结束" };
                self.set_status(
                    format!("会话已关闭：{reason}{suffix} · {who}"),
                    Tone::Warn,
                );
            }
            WsEvent::Reconnecting {
                attempt,
                delay_ms,
                reason,
            } => {
                self.reset_media();
                self.set_status(
                    format!(
                        "连接中断：{reason} · {:.1} 秒后进行第 {attempt} 次重连…",
                        delay_ms as f64 / 1000.0
                    ),
                    Tone::Warn,
                );
            }
            WsEvent::Fatal { message } => {
                self.ws = None;
                self.reset_media();
                self.set_status(format!("连接失败：{message}"), Tone::Err);
            }
            WsEvent::Closed { reason } => {
                if self.ws.take().is_some() {
                    self.reset_media();
                    let keep_err = matches!(
                        self.status.as_ref().map(|s| s.tone),
                        Some(Tone::Err) | Some(Tone::Warn)
                    );
                    if !keep_err {
                        self.set_status(format!("连接已断开：{reason}"), Tone::Warn);
                    }
                }
            }
            WsEvent::Warning(msg) => {
                self.set_status(format!("提示：{msg}"), Tone::Warn);
            }
        }
    }

    fn apply_frame(&mut self, ctx: &egui::Context, frame: rd_pc_agent::ws_client::FrameData) {
        if self.last_frame_seq == Some(frame.seq) {
            return;
        }
        self.frames_received += 1;
        let decoded = match image::load_from_memory(&frame.jpeg) {
            Ok(img) => img.to_rgba8(),
            Err(e) => {
                self.frames_decode_failed += 1;
                if self.frames_decode_failed <= 3 {
                    self.set_status(format!("画面解码失败：{e}"), Tone::Warn);
                }
                return;
            }
        };
        let (w, h) = (decoded.width(), decoded.height());
        if w == 0 || h == 0 {
            return;
        }
        let color_image = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], decoded.as_raw());
        match self.texture.as_mut() {
            Some(tex) => tex.set(color_image, TextureOptions::LINEAR),
            None => {
                self.texture =
                    Some(ctx.load_texture("rd-remote-frame", color_image, TextureOptions::LINEAR));
            }
        }
        self.frame_size = (frame.width, frame.height);
        self.last_frame_seq = Some(frame.seq);
        self.last_frame_at = Some(Instant::now());
        self.display_fps = self.fps.tick();
    }

    fn effective_fps(&self) -> f32 {
        match self.last_frame_at {
            Some(t) if t.elapsed() <= FPS_STALE => self.display_fps,
            _ => 0.0,
        }
    }

    // ---------------------------- 输入分发 ----------------------------

    fn enqueue(&self, action: Value) -> Result<(), String> {
        match self.ws.as_ref() {
            Some(ws) => ws.send_action(action),
            None => Err("会话未连接".to_string()),
        }
    }

    /// Gate against host capabilities, then queue the input action.
    /// Returns true when the action was queued successfully.
    fn dispatch(&mut self, action: Value, quiet: bool) -> bool {
        if self.session.is_none() || self.ws.is_none() {
            return false;
        }
        if !self.gate.allows(&action) {
            if !quiet {
                let kind = action
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown");
                self.set_status(
                    format!("当前会话的主机能力不支持该操作（{kind}）"),
                    Tone::Warn,
                );
            }
            return false;
        }
        match self.enqueue(action) {
            Ok(()) => true,
            Err(e) => {
                if !quiet {
                    self.set_status(format!("发送输入失败：{e}"), Tone::Err);
                }
                false
            }
        }
    }

    fn send_key(&mut self, code: &str) {
        match key_press(code) {
            Ok(action) => {
                let _ = self.dispatch(action, false);
            }
            Err(e) => self.set_status(format!("按键无效：{e}"), Tone::Err),
        }
    }

    fn send_text(&mut self) {
        if self.session.is_none() {
            self.set_status("会话未连接，无法发送文字", Tone::Warn);
            return;
        }
        if self.text_input.trim().is_empty() {
            self.set_status("请输入要发送的文字", Tone::Warn);
            return;
        }
        let actions = text_actions(&self.text_input);
        if actions.is_empty() {
            self.set_status("文字为空或包含不支持的字符", Tone::Warn);
            return;
        }
        let mut sent = 0usize;
        let mut blocked = false;
        for action in actions {
            if !self.gate.allows(&action) {
                blocked = true;
                continue;
            }
            match self.enqueue(action) {
                Ok(()) => sent += 1,
                Err(e) => {
                    self.set_status(format!("发送文字失败：{e}"), Tone::Err);
                    return;
                }
            }
        }
        if sent > 0 {
            self.text_input.clear();
            self.set_status(format!("已发送文字输入（{sent} 段）"), Tone::Info);
        } else if blocked {
            self.set_status("主机不支持文字注入（text）", Tone::Warn);
        }
    }

    fn handle_keyboard(&mut self, ui: &egui::Ui) {
        let (events, current_mods) = ui.input(|i| (i.events.clone(), i.modifiers));
        for ev in events {
            match ev {
                egui::Event::Key {
                    key, pressed: true, modifiers, ..
                } => {
                    if let Some(code) = egui_key_to_code(key) {
                        let mods = egui_modifiers(&modifiers);
                        let built = if mods.is_empty() {
                            key_press(code)
                        } else {
                            key_action(code, "press", &mods)
                        };
                        match built {
                            Ok(action) => {
                                let _ = self.dispatch(action, false);
                            }
                            Err(e) => self.set_status(format!("按键无效：{e}"), Tone::Err),
                        }
                    }
                }
                egui::Event::Text(text) => {
                    // command 在 Windows 上等价于 Ctrl（macOS 为 Cmd），已覆盖组合键场景。
                    if current_mods.ctrl || current_mods.alt || current_mods.command {
                        continue;
                    }
                    if text.is_empty() {
                        continue;
                    }
                    for action in text_actions(&text) {
                        let _ = self.dispatch(action, false);
                    }
                }
                _ => {}
            }
        }
    }

    // ---------------------------- 界面绘制 ----------------------------

    pub fn ui(&mut self, ctx: &egui::Context) {
        self.account_panel.poll(ctx, &self.account);
        let logged = snapshot(&self.account).is_logged_in();
        if logged && !self.was_logged_in && self.profile.has_controller() {
            self.refresh_hosts(ctx);
        }
        self.was_logged_in = logged;
        self.poll_http(ctx);
        self.poll_ws(ctx);
        self.render_side_panel(ctx);
        self.render_bottom_controls(ctx);
        self.render_central(ctx);
    }

    fn render_side_panel(&mut self, ctx: &egui::Context) {
        let panel = egui::SidePanel::left("controller_side_panel")
            .resizable(false)
            .exact_width(380.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .inner_margin(egui::Margin::same(14)),
            );
        panel.show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    theme::heading(ui, "远程控制");
                    ui.label(
                        RichText::new("输入主机上生成的 6 位配对码，即可远程控制已配对的 Windows 电脑。")
                            .color(theme::MUTED)
                            .size(13.0),
                    );
                    ui.add_space(4.0);

                    self.render_account_card(ui, ctx);
                    ui.add_space(10.0);
                    if snapshot(&self.account).is_logged_in() {
                        self.render_pairing_card(ui, ctx);
                        ui.add_space(10.0);
                        self.render_hosts_card(ui, ctx);
                        ui.add_space(8.0);
                    } else {
                        ui.label(
                            RichText::new(
                                "登录账号后即可输入 6 位配对码，并查看属于自己的已配对主机。",
                            )
                            .color(theme::MUTED)
                            .size(12.5),
                        );
                        ui.add_space(8.0);
                    }

                    ui.label(
                        RichText::new(format!(
                            "控制端身份与令牌保存在：{}（明文 JSON，请勿分享）",
                            self.profile_path.display()
                        ))
                        .color(theme::MUTED)
                        .size(11.5),
                    );
                });
        });
    }

    fn render_account_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let relay = normalize_relay_url(&self.relay_input)
            .unwrap_or_else(|_| DEFAULT_RELAY.to_string());
        self.account_panel.show(ui, ctx, &relay, &self.account);
    }

    fn render_pairing_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::heading(ui, "配对");
            ui.add_space(2.0);
            theme::caption(ui, "中继地址");
            ui.add(
                egui::TextEdit::singleline(&mut self.relay_input)
                    .hint_text(DEFAULT_RELAY)
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(4.0);
            theme::caption(ui, "控制端名称（显示在主机配对列表中）");
            ui.add(
                egui::TextEdit::singleline(&mut self.controller_name)
                    .hint_text("Windows 控制端")
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(4.0);
            theme::caption(ui, "6 位配对码（在主机「本机被控」页点击「生成配对码」）");
            let mut do_pair = false;
            ui.horizontal(|ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.code_input)
                        .hint_text("000000")
                        .desired_width(160.0)
                        .font(egui::TextStyle::Monospace)
                        .char_limit(6),
                );
                let submitted =
                    resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let can_pair =
                    !self.pairing_busy && normalize_pair_code(&self.code_input).is_ok();
                if ui
                    .add_enabled(can_pair, theme::primary_button("配对"))
                    .clicked()
                    || (submitted && !self.pairing_busy)
                {
                    do_pair = true;
                }
                if self.pairing_busy {
                    ui.spinner();
                    ui.label(RichText::new("配对中…").color(theme::MUTED).size(13.0));
                }
            });
            if do_pair {
                self.start_pair(ctx);
            }
            if self.profile.has_controller() {
                theme::separator(ui);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("控制端身份").color(theme::MUTED).size(12.5));
                    ui.label(
                        RichText::new(short_id(&self.profile.controller_id))
                            .color(theme::TEXT)
                            .size(12.5)
                            .monospace(),
                    )
                    .on_hover_text(format!("控制端 ID：{}", self.profile.controller_id));
                    theme::badge(ui, "已保存令牌", theme::SUCCESS, theme::OK_BG);
                });
                if self.relay_edited() {
                    ui.label(
                        RichText::new(
                            "提示：中继地址已修改但尚未重新配对；主机列表与连接仍使用已配对记录里的中继。",
                        )
                        .color(theme::WARNING)
                        .size(12.0),
                    );
                }
                ui.label(
                    RichText::new("重新配对会替换当前控制端身份，原有主机列表不再属于新身份。")
                        .color(theme::MUTED)
                        .size(11.5),
                );
            }
            if let Some(st) = self.status.clone() {
                ui.add_space(2.0);
                render_status_box(ui, &st);
            }
        });
    }

    fn render_hosts_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut do_refresh = false;
            ui.horizontal(|ui| {
                theme::heading(ui, "已配对主机");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let can_refresh = self.profile.has_controller() && !self.hosts_busy;
                    if ui
                        .add_enabled(can_refresh, egui::Button::new("刷新"))
                        .clicked()
                    {
                        do_refresh = true;
                    }
                    if self.hosts_busy {
                        ui.spinner();
                    }
                });
            });
            if do_refresh {
                self.refresh_hosts(ctx);
            }

            if !self.profile.has_controller() {
                ui.label(
                    RichText::new(
                        "尚未配对。请先在上方输入中继地址与 6 位配对码，完成后这里会列出可控制的主机。",
                    )
                    .color(theme::MUTED)
                    .size(12.5),
                );
                return;
            }
            if self.hosts.is_empty() {
                let msg = if self.hosts_busy {
                    "正在获取主机列表…"
                } else if self.hosts_loaded {
                    "还没有已配对的主机。请在主机「本机被控」页生成配对码，然后在上方完成配对。"
                } else {
                    "点击「刷新」获取主机列表。"
                };
                ui.label(RichText::new(msg).color(theme::MUTED).size(12.5));
                return;
            }

            let hosts = self.hosts.clone();
            let mut clicked_select: Option<String> = None;
            let mut clicked_unpair: Option<(String, String)> = None;
            for h in &hosts {
                let selected = self.selected_host.as_deref() == Some(h.device_id.as_str());
                let card_bg = if selected { theme::CARD_HI } else { theme::CARD };
                let stroke = Stroke::new(
                    1.0_f32,
                    if selected { theme::ACCENT } else { theme::BORDER },
                );
                egui::Frame::new()
                    .fill(card_bg)
                    .stroke(stroke)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let full_title = if h.name.trim().is_empty() {
                            h.device_id.clone()
                        } else {
                            h.name.clone()
                        };
                        let title = truncate_chars(&full_title, 20);
                        ui.horizontal(|ui| {
                            let (dot_rect, _) = ui.allocate_exact_size(
                                Vec2::new(10.0, 10.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().circle_filled(
                                dot_rect.center(),
                                4.5,
                                if h.online { theme::SUCCESS } else { theme::MUTED },
                            );
                            if ui
                                .selectable_label(
                                    selected,
                                    RichText::new(&title)
                                        .color(theme::TEXT)
                                        .size(14.5)
                                        .strong(),
                                )
                                .on_hover_text(format!("{}\n设备 ID：{}", full_title, h.device_id))
                                .clicked()
                            {
                                clicked_select = Some(h.device_id.clone());
                            }
                            if h.online {
                                theme::badge(ui, "在线", theme::SUCCESS, theme::OK_BG);
                            } else {
                                theme::badge(ui, "离线", theme::MUTED, theme::CARD_HI);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(
                                        egui::Button::new(RichText::new("解除").size(12.0))
                                            .min_size(Vec2::new(44.0, 24.0)),
                                    )
                                    .clicked()
                                {
                                    clicked_unpair =
                                        Some((h.device_id.clone(), full_title.clone()));
                                }
                            });
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.add_space(18.0);
                            let plat = if h.platform.is_empty() {
                                "未知平台"
                            } else {
                                h.platform.as_str()
                            };
                            ui.label(
                                RichText::new(format!(
                                    "{} · {} · 配对于 {}",
                                    h.device_id,
                                    plat,
                                    format_timestamp(h.paired_at)
                                ))
                                .color(theme::MUTED)
                                .size(11.5),
                            );
                        });
                    });
                ui.add_space(6.0);
            }

            if let Some((id, name)) = clicked_unpair {
                self.unpair_confirm = Some((id, name));
            }

            let mut confirm_action: Option<(String, String)> = None;
            let mut cancel = false;
            if let Some((uid, uname)) = self.unpair_confirm.clone() {
                let mut do_confirm = false;
                egui::Frame::new()
                    .fill(theme::ERR_BG)
                    .stroke(Stroke::new(1.0_f32, theme::DANGER.gamma_multiply(0.6)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(format!(
                                "确认解除与「{uname}」的配对？解除后需重新输入配对码才能控制该主机。"
                            ))
                            .color(theme::TEXT)
                            .size(12.5),
                        );
                        ui.horizontal(|ui| {
                            if ui.add(theme::danger_button("确认解除")).clicked() {
                                do_confirm = true;
                            }
                            if ui.button("取消").clicked() {
                                cancel = true;
                            }
                        });
                    });
                if do_confirm {
                    confirm_action = Some((uid, uname));
                }
            }
            if cancel {
                self.unpair_confirm = None;
            }
            if let Some((uid, uname)) = confirm_action {
                self.unpair_confirm = None;
                self.start_unpair(uid, uname);
            }

            if let Some(id) = clicked_select {
                if self.selected_host.as_deref() != Some(id.as_str()) {
                    let label = hosts
                        .iter()
                        .find(|h| h.device_id == id)
                        .map(|h| {
                            if h.name.trim().is_empty() {
                                short_id(&h.device_id)
                            } else {
                                h.name.clone()
                            }
                        })
                        .unwrap_or_else(|| short_id(&id));
                    self.selected_host = Some(id);
                    self.set_status(
                        format!("已选择主机「{label}」，点击上方「连接」开始远程控制"),
                        Tone::Info,
                    );
                }
            }
        });
    }

    fn render_bottom_controls(&mut self, ctx: &egui::Context) {
        let panel = egui::TopBottomPanel::bottom("remote_controls_panel")
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .inner_margin(egui::Margin::symmetric(16, 10)),
            );
        panel.show(ctx, |ui| {
            let streaming = self.session.is_some();
            ui.horizontal(|ui| {
                // D-pad
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.add_space(52.0);
                        self.key_button(ui, "▲", "DpadUp", streaming, 46.0, 30.0);
                    });
                    ui.horizontal(|ui| {
                        self.key_button(ui, "◀", "DpadLeft", streaming, 46.0, 30.0);
                        self.key_button(ui, "●", "DpadCenter", streaming, 46.0, 30.0);
                        self.key_button(ui, "▶", "DpadRight", streaming, 46.0, 30.0);
                    });
                    ui.horizontal(|ui| {
                        ui.add_space(52.0);
                        self.key_button(ui, "▼", "DpadDown", streaming, 46.0, 30.0);
                    });
                });
                ui.separator();
                ui.vertical(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        self.key_button(ui, "返回", "Back", streaming, 56.0, 30.0);
                        self.key_button(ui, "主页", "Home", streaming, 56.0, 30.0);
                        self.key_button(ui, "Esc", "Escape", streaming, 50.0, 30.0);
                        self.key_button(ui, "回车", "Enter", streaming, 56.0, 30.0);
                        self.key_button(ui, "退格", "Backspace", streaming, 56.0, 30.0);
                        self.key_button(ui, "Tab", "Tab", streaming, 50.0, 30.0);
                    });
                    ui.add_space(2.0);
                    let probe = text_actions("x").into_iter().next();
                    let text_ok =
                        streaming && probe.map(|p| self.gate.allows(&p)).unwrap_or(false);
                    let mut send_text = false;
                    ui.horizontal(|ui| {
                        let resp = ui.add_enabled(
                            text_ok,
                            egui::TextEdit::singleline(&mut self.text_input)
                                .hint_text("文字输入（支持粘贴），回车或点击发送到远程")
                                .desired_width(380.0),
                        );
                        let enter = (resp.has_focus() || resp.lost_focus())
                            && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if enter && text_ok {
                            send_text = true;
                        }
                        let can_send = text_ok && !self.text_input.trim().is_empty();
                        if ui
                            .add_enabled(can_send, theme::primary_button("发送文字"))
                            .clicked()
                        {
                            send_text = true;
                        }
                    });
                    if send_text {
                        self.send_text();
                    }
                    let hint = if !streaming {
                        "连接主机后，可在此使用屏幕按键、方向键与文字输入".to_string()
                    } else if self.keyboard_captured {
                        "键盘已捕获：直接输入即可发送到远程（文字及 Enter/Esc/Tab/方向键/功能键）；点击其他输入框可切换焦点"
                            .to_string()
                    } else {
                        "点击右侧画面即可捕获键盘与鼠标：左键单击/双击/右键、拖动、滚轮；也可用上方文字框发送整段文字"
                            .to_string()
                    };
                    ui.label(
                        RichText::new(hint)
                            .color(if self.keyboard_captured {
                                theme::ACCENT_HOVER
                            } else {
                                theme::MUTED
                            })
                            .size(12.0),
                    );
                });
            });
        });
    }

    fn key_button(
        &mut self,
        ui: &mut egui::Ui,
        label: &str,
        code: &str,
        streaming: bool,
        width: f32,
        height: f32,
    ) {
        let can = streaming && key_supported(&self.gate, code);
        if ui
            .add_enabled(
                can,
                egui::Button::new(label).min_size(Vec2::new(width, height)),
            )
            .clicked()
        {
            self.send_key(code);
        }
    }

    fn connection_badge(&self) -> (&'static str, Color32, Color32) {
        if self.ws.is_none() {
            ("未连接", theme::MUTED, theme::CARD_HI)
        } else if self.session.is_some() {
            ("已连接 · 会话中", theme::SUCCESS, theme::OK_BG)
        } else {
            ("连接中…", theme::WARNING, theme::WARN_BG)
        }
    }

    fn render_central(&mut self, ctx: &egui::Context) {
        let panel = egui::CentralPanel::default().frame(
            egui::Frame::new()
                .fill(theme::BG)
                .inner_margin(egui::Margin::same(14)),
        );
        panel.show(ctx, |ui| {
            self.render_status_strip(ui, ctx);
            ui.add_space(8.0);
            self.render_video(ui);
        });
    }

    fn render_status_strip(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                let (label, fg, bg) = self.connection_badge();
                theme::badge(ui, label, fg, bg);
                let host_name = self
                    .session
                    .as_ref()
                    .map(|s| {
                        if s.host_name.trim().is_empty() {
                            short_id(&s.host_device_id)
                        } else {
                            s.host_name.clone()
                        }
                    })
                    .or_else(|| {
                        self.selected_host.as_ref().and_then(|id| {
                            self.hosts.iter().find(|h| &h.device_id == id).map(|h| {
                                if h.name.trim().is_empty() {
                                    short_id(&h.device_id)
                                } else {
                                    h.name.clone()
                                }
                            })
                        })
                    });
                if let Some(name) = host_name {
                    ui.label(RichText::new(name).color(theme::TEXT).size(15.0).strong());
                }
                if self
                    .session
                    .as_ref()
                    .map(|s| !s.stream.screen_available)
                    .unwrap_or(false)
                {
                    ui.label(
                        RichText::new("主机屏幕暂不可用（可能已锁屏或显示器休眠，解锁后会自动恢复）")
                            .color(theme::WARNING)
                            .size(13.0),
                    );
                }
                if self.session.is_some() {
                    metric_chip(ui, "显示", &format!("{:.0} fps", self.effective_fps()));
                    metric_chip(ui, "主机", &format!("{} fps", self.host_fps));
                    let (actual_kbps, cap_kbps) = self
                        .session
                        .as_ref()
                        .map(|s| (s.stream.actual_kbps, s.stream.max_bitrate_kbps))
                        .unwrap_or((0, 0));
                    let bitrate_chip = if cap_kbps > 0 {
                        format!(
                            "{:.1} / {} Mbps",
                            actual_kbps as f32 / 1000.0,
                            kbps_text(cap_kbps)
                        )
                    } else {
                        format!("{:.1} Mbps", actual_kbps as f32 / 1000.0)
                    };
                    metric_chip(ui, "码率", &bitrate_chip);
                    metric_chip(
                        ui,
                        "延迟",
                        &self
                            .rtt_ms
                            .map(|r| format!("{r} ms"))
                            .unwrap_or_else(|| "—".to_string()),
                    );
                    if self.frame_size.0 > 0 {
                        metric_chip(
                            ui,
                            "画面",
                            &format!("{}×{}", self.frame_size.0, self.frame_size.1),
                        );
                    }
                }
                let mut do_connect = false;
                let mut do_disconnect = false;
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.ws.is_some() {
                        if ui.add(theme::danger_button("断开")).clicked() {
                            do_disconnect = true;
                        }
                    } else {
                        let can = self.selected_host.is_some()
                            && self.profile.has_controller()
                            && !self.relay_edited();
                        if ui.add_enabled(can, theme::primary_button("连接")).clicked() {
                            do_connect = true;
                        }
                    }
                });
                if do_disconnect {
                    self.disconnect();
                }
                if do_connect {
                    self.connect(ctx);
                }
            });
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                theme::caption(ui, "画质");
                let mut chosen: Option<&'static str> = None;
                for row in PRESET_TABLE {
                    let (id, label) = (row.0, row.1);
                    let selected = self.preset == id;
                    if ui
                        .add(
                            egui::Button::new(label)
                                .selected(selected)
                                .min_size(Vec2::new(86.0, 28.0)),
                        )
                        .clicked()
                        && !selected
                    {
                        chosen = Some(id);
                    }
                }
                if let Some(id) = chosen {
                    self.set_preset(id);
                }
                if let Some(info) = &self.session {
                    ui.label(
                            RichText::new(format!(
                            "会话 {} · 协议 v{} · 后端 {}/{}",
                            short_id(&info.session_id),
                            info.proto,
                            if info.capabilities.backend.is_empty() {
                                "—"
                            } else {
                                info.capabilities.backend.as_str()
                            },
                            if info.capabilities.capture_backend.is_empty() {
                                "—"
                            } else {
                                info.capabilities.capture_backend.as_str()
                            }
                        ))
                        .color(theme::MUTED)
                        .size(12.0),
                    );
                } else if self.profile.has_controller()
                    && self.selected_host.is_some()
                    && self.ws.is_none()
                {
                    if self.relay_edited() {
                        ui.label(
                            RichText::new("中继地址已修改：请先重新配对")
                                .color(theme::WARNING)
                                .size(12.0),
                        );
                    } else {
                        ui.label(
                            RichText::new("已选择主机，点击右侧「连接」开始远程控制")
                                .color(theme::MUTED)
                                .size(12.0),
                        );
                    }
                }
            });
            ui.add_space(2.0);
            // 帧率 / 画质 / 码率 — explicit overrides on top of the preset base.
            ui.horizontal_wrapped(|ui| {
                let row = Self::preset_row(&self.preset);
                let (base_fps, base_quality, base_kbps) = (row.3, row.4, row.5);
                let fps_cap = self.fps_cap();
                let fps_override = self.fps_override;
                let quality_override = self.quality_override;
                let bitrate_override = self.bitrate_override;
                let mut pick_fps: Option<Option<u32>> = None;
                let mut pick_quality: Option<Option<u32>> = None;
                let mut pick_bitrate: Option<Option<u32>> = None;

                theme::caption(ui, "帧率");
                egui::ComboBox::from_id_salt("ctl_fps")
                    .selected_text(match fps_override {
                        Some(v) => format!("{v} fps"),
                        None => format!("跟随预设 ({base_fps} fps)"),
                    })
                    .width(168.0)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(
                                fps_override.is_none(),
                                format!("跟随预设 ({base_fps} fps)"),
                            )
                            .clicked()
                        {
                            pick_fps = Some(None);
                            ui.close_menu();
                        }
                        for f in FPS_CHOICES {
                            let enabled = f <= fps_cap;
                            let text = if enabled {
                                format!("{f} fps")
                            } else {
                                format!("{f} fps（超出上限 {fps_cap}）")
                            };
                            let selected = fps_override == Some(f);
                            if ui
                                .add_enabled(enabled, egui::Button::new(text).selected(selected))
                                .clicked()
                            {
                                pick_fps = Some(Some(f));
                                ui.close_menu();
                            }
                        }
                    });
                ui.add_space(8.0);
                theme::caption(ui, "画质");
                egui::ComboBox::from_id_salt("ctl_quality")
                    .selected_text(match quality_override {
                        Some(v) => format!("q{v}"),
                        None => format!("跟随预设 (q{base_quality})"),
                    })
                    .width(150.0)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(
                                quality_override.is_none(),
                                format!("跟随预设 (q{base_quality})"),
                            )
                            .clicked()
                        {
                            pick_quality = Some(None);
                            ui.close_menu();
                        }
                        for (q, label) in QUALITY_CHOICES {
                            let selected = quality_override == Some(q);
                            if ui
                                .add(egui::Button::new(label).selected(selected))
                                .clicked()
                            {
                                pick_quality = Some(Some(q));
                                ui.close_menu();
                            }
                        }
                    });
                ui.add_space(8.0);
                theme::caption(ui, "码率");
                egui::ComboBox::from_id_salt("ctl_bitrate")
                    .selected_text(match bitrate_override {
                        Some(v) => kbps_text(v),
                        None => format!("跟随预设 ({})", kbps_text(base_kbps)),
                    })
                    .width(168.0)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(
                                bitrate_override.is_none(),
                                format!("跟随预设 ({})", kbps_text(base_kbps)),
                            )
                            .clicked()
                        {
                            pick_bitrate = Some(None);
                            ui.close_menu();
                        }
                        for (kbps, label) in BITRATE_CHOICES {
                            let selected = bitrate_override == Some(kbps);
                            if ui
                                .add(egui::Button::new(label).selected(selected))
                                .clicked()
                            {
                                pick_bitrate = Some(Some(kbps));
                                ui.close_menu();
                            }
                        }
                    });
                if let Some(v) = pick_fps {
                    self.fps_override = v;
                    self.push_configure();
                }
                if let Some(v) = pick_quality {
                    self.quality_override = v;
                    self.push_configure();
                }
                if let Some(v) = pick_bitrate {
                    self.bitrate_override = v;
                    self.push_configure();
                }
            });
        });
    }

    fn render_video(&mut self, ui: &mut egui::Ui) {
        let avail = ui.available_size();
        if avail.x < 16.0 || avail.y < 16.0 {
            return;
        }
        let (rect, response) = ui.allocate_exact_size(avail, egui::Sense::click_and_drag());
        if response.clicked()
            || response.secondary_clicked()
            || response.middle_clicked()
            || response.drag_started()
        {
            response.request_focus();
        }

        let painter = ui.painter_at(rect);
        painter.rect_filled(
            rect,
            CornerRadius::same(10),
            Color32::from_rgb(0x05, 0x08, 0x0C),
        );

        let has_frame =
            self.texture.is_some() && self.frame_size.0 > 0 && self.frame_size.1 > 0;
        let streaming = self.session.is_some();
        let mut image_rect = Rect::NOTHING;

        if has_frame {
            let tex_id = self.texture.as_ref().expect("checked above").id();
            image_rect = fit_rect(
                rect.shrink(2.0),
                self.frame_size.0 as f32,
                self.frame_size.1 as f32,
            );
            painter.image(
                tex_id,
                image_rect,
                Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
            if response.has_focus() {
                painter.rect_stroke(
                    image_rect.expand(1.5),
                    CornerRadius::same(3),
                    Stroke::new(1.5_f32, theme::ACCENT),
                    StrokeKind::Outside,
                );
            } else if response.hovered() {
                painter.rect_stroke(
                    image_rect.expand(1.5),
                    CornerRadius::same(3),
                    Stroke::new(1.0_f32, theme::BORDER),
                    StrokeKind::Outside,
                );
            }
            let (hint, hint_color) = if response.has_focus() {
                (
                    "键盘已捕获 · Esc/Tab/Enter 直接发送到远程",
                    theme::ACCENT_HOVER,
                )
            } else {
                ("点击画面以捕获键盘与鼠标", theme::MUTED)
            };
            let galley =
                painter.layout_no_wrap(hint.to_string(), FontId::proportional(12.0), hint_color);
            let pill_w = galley.size().x + 16.0;
            if image_rect.width() > pill_w + 24.0 && image_rect.height() > 36.0 {
                let pill_min = Pos2::new(
                    image_rect.right() - 8.0 - pill_w,
                    image_rect.top() + 8.0,
                );
                let pill = Rect::from_min_size(
                    pill_min,
                    Vec2::new(pill_w, galley.size().y + 7.0),
                );
                painter.rect_filled(pill, CornerRadius::same(11), Color32::from_black_alpha(175));
                painter.galley(
                    pill_min + Vec2::new(8.0, 3.5),
                    galley,
                    hint_color,
                );
            }
        } else {
            let (title, subtitle) = if self.ws.is_none() {
                if !self.profile.has_controller() {
                    (
                        "尚未配对",
                        "在左侧输入中继地址和 6 位配对码，配对后选择主机并连接",
                    )
                } else if self.selected_host.is_none() {
                    ("尚未选择主机", "在左侧选择一台已配对主机，然后点击「连接」")
                } else {
                    ("未连接", "在左侧或上方点击「连接」开始远程控制")
                }
            } else if !streaming {
                ("正在建立会话…", "连接中继并等待主机打开远程会话")
            } else {
                ("等待主机首帧画面…", "会话已建立，正在等待主机推送屏幕画面")
            };
            painter.text(
                rect.center() - Vec2::new(0.0, 14.0),
                Align2::CENTER_CENTER,
                title,
                FontId::new(21.0, egui::FontFamily::Proportional),
                theme::TEXT,
            );
            painter.text(
                rect.center() + Vec2::new(0.0, 18.0),
                Align2::CENTER_CENTER,
                subtitle,
                FontId::proportional(13.5),
                theme::MUTED,
            );
            painter.text(
                rect.center() + Vec2::new(0.0, 44.0),
                Align2::CENTER_CENTER,
                "连接后：点击画面捕获键盘；滚轮 = 远程滚动；左键拖动 = 持续按下/移动/抬起",
                FontId::proportional(12.0),
                Color32::from_rgb(0x6B, 0x7C, 0x8E),
            );
        }

        // -------- pointer & keyboard input --------
        let active = has_frame && streaming;
        if active {
            let to_norm = |p: Pos2| -> (f64, f64) {
                norm_point(
                    p.x - image_rect.left(),
                    p.y - image_rect.top(),
                    image_rect.width(),
                    image_rect.height(),
                )
            };

            // Primary drag: pointer.down → pointer.move (throttled) → pointer.up.
            if response.drag_started_by(PointerButton::Primary) {
                if let Some(p) = response.interact_pointer_pos() {
                    if image_rect.contains(p) {
                        let (nx, ny) = to_norm(p);
                        if self.dispatch(pointer_button(nx, ny, "left", true), false) {
                            let now = Instant::now();
                            self.drag_active = true;
                            self.drag_last_norm = Some((nx, ny));
                            self.drag_last_sent = Some(now);
                            self.last_move_sent = Some(now);
                        }
                    }
                }
            }
            if self.drag_active && response.dragged_by(PointerButton::Primary) {
                if let Some(p) = response.interact_pointer_pos() {
                    let (nx, ny) = to_norm(p);
                    self.drag_last_norm = Some((nx, ny));
                    let now = Instant::now();
                    let due = self
                        .drag_last_sent
                        .map(|t| now.duration_since(t) >= MOVE_INTERVAL)
                        .unwrap_or(true);
                    if due {
                        let _ = self.dispatch(pointer_move(nx, ny), true);
                        self.drag_last_sent = Some(now);
                        self.last_move_sent = Some(now);
                    }
                }
            }
            if self.drag_active && response.drag_stopped_by(PointerButton::Primary) {
                let pos = response
                    .interact_pointer_pos()
                    .or_else(|| ui.input(|i| i.pointer.interact_pos()));
                if let Some((nx, ny)) = pos.map(&to_norm).or(self.drag_last_norm) {
                    let _ = self.dispatch(pointer_button(nx, ny, "left", false), false);
                }
                self.drag_active = false;
                self.drag_last_sent = None;
                self.drag_last_norm = None;
            }
            // Safety net: button released outside the widget or focus was lost.
            if self.drag_active && !ui.input(|i| i.pointer.primary_down()) {
                if let Some((nx, ny)) = self.drag_last_norm {
                    let _ = self.dispatch(pointer_button(nx, ny, "left", false), false);
                }
                self.drag_active = false;
                self.drag_last_sent = None;
                self.drag_last_norm = None;
            }

            // Clicks (primary single/double, secondary, middle) when not dragging.
            if !self.drag_active {
                let click_pos = response
                    .interact_pointer_pos()
                    .or_else(|| response.hover_pos());
                if let Some(p) = click_pos {
                    if image_rect.contains(p) {
                        let (nx, ny) = to_norm(p);
                        if response.double_clicked_by(PointerButton::Primary) {
                            let _ = self.dispatch(pointer_click(nx, ny, "left", 2), false);
                        } else if response.clicked_by(PointerButton::Primary) {
                            let _ = self.dispatch(pointer_click(nx, ny, "left", 1), false);
                        }
                        if response.secondary_clicked() {
                            let _ = self.dispatch(pointer_click(nx, ny, "right", 1), false);
                        }
                        if response.middle_clicked() {
                            let _ = self.dispatch(pointer_click(nx, ny, "middle", 1), false);
                        }
                    }
                }
            }

            // Hover move + wheel scroll.
            if let Some(p) = response.hover_pos() {
                if image_rect.contains(p) && !self.drag_active {
                    let (nx, ny) = to_norm(p);
                    let now = Instant::now();
                    let due = self
                        .last_move_sent
                        .map(|t| now.duration_since(t) >= MOVE_INTERVAL)
                        .unwrap_or(true);
                    if due {
                        let _ = self.dispatch(pointer_move(nx, ny), true);
                        self.last_move_sent = Some(now);
                    }
                    let scroll = ui.input(|i| i.raw_scroll_delta);
                    if scroll.x.abs() > 0.01 || scroll.y.abs() > 0.01 {
                        let (dx, dy) = scroll_notches_from_points(scroll.x, scroll.y);
                        if dx != 0 || dy != 0 {
                            if let Some(action) = pointer_scroll(nx, ny, dx, dy) {
                                let _ = self.dispatch(action, true);
                            }
                        }
                    }
                }
            }
        }

        // Keyboard is captured only while the video surface owns egui focus.
        self.keyboard_captured = response.has_focus() && streaming;
        if self.keyboard_captured {
            self.handle_keyboard(ui);
        }
    }
}

// ---------------------------------------------------------------------------
// 自由函数（小部件辅助）
// ---------------------------------------------------------------------------

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn render_status_box(ui: &mut egui::Ui, st: &StatusMsg) {
    let (fg, bg) = match st.tone {
        Tone::Info => (theme::ACCENT_HOVER, theme::INFO_BG),
        Tone::Ok => (theme::SUCCESS, theme::OK_BG),
        Tone::Warn => (theme::WARNING, theme::WARN_BG),
        Tone::Err => (theme::DANGER, theme::ERR_BG),
    };
    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, fg.gamma_multiply(0.5)))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(&st.text).color(fg).size(12.5));
        });
}

fn metric_chip(ui: &mut egui::Ui, name: &str, value: &str) {
    egui::Frame::new()
        .fill(theme::CARD_HI)
        .stroke(Stroke::new(1.0_f32, theme::BORDER))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.label(RichText::new(name).color(theme::MUTED).size(11.5));
                ui.label(
                    RichText::new(value)
                        .color(theme::TEXT)
                        .size(12.5)
                        .strong(),
                );
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_url_derivation() {
        assert_eq!(
            ws_url_from_base("http://127.0.0.1:27183").unwrap(),
            "ws://127.0.0.1:27183/ws"
        );
        assert_eq!(
            ws_url_from_base("https://relay.example.com/").unwrap(),
            "wss://relay.example.com/ws"
        );
        assert_eq!(
            ws_url_from_base("http://host:8080/prefix/").unwrap(),
            "ws://host:8080/prefix/ws"
        );
        assert_eq!(
            ws_url_from_base("wss://host/ws").unwrap(),
            "wss://host/ws"
        );
        assert!(ws_url_from_base("ftp://host").is_err());
        assert!(ws_url_from_base("not a url").is_err());
        assert!(ws_url_from_base("http://").is_err());
    }

    #[test]
    fn fit_rect_preserves_aspect() {
        let container = Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(400.0, 400.0));
        let r = fit_rect(container, 800.0, 400.0);
        assert!((r.width() - 400.0).abs() < 0.01);
        assert!((r.height() - 200.0).abs() < 0.01);
        assert!((r.center() - container.center()).length() < 0.01);
        let r2 = fit_rect(container, 400.0, 800.0);
        assert!((r2.width() - 200.0).abs() < 0.01);
        assert!((r2.height() - 400.0).abs() < 0.01);
    }

    #[test]
    fn key_mapping_and_modifiers() {
        assert_eq!(egui_key_to_code(egui::Key::Enter), Some("Enter"));
        assert_eq!(egui_key_to_code(egui::Key::Escape), Some("Escape"));
        assert_eq!(egui_key_to_code(egui::Key::ArrowLeft), Some("ArrowLeft"));
        assert_eq!(egui_key_to_code(egui::Key::F12), Some("F12"));
        assert_eq!(egui_key_to_code(egui::Key::A), None);
        let mut mods = egui::Modifiers::NONE;
        assert!(egui_modifiers(&mods).is_empty());
        mods.shift = true;
        mods.ctrl = true;
        let v = egui_modifiers(&mods);
        assert_eq!(v, vec!["ShiftLeft".to_string(), "ControlLeft".to_string()]);
    }

    #[test]
    fn timestamps_and_truncation() {
        assert_eq!(format_timestamp(0), "—");
        assert_eq!(format_timestamp(1_700_000_000), "2023-11-14 22:13 UTC");
        assert_eq!(truncate_chars("short", 10), "short");
        assert_eq!(truncate_chars("abcdefghijkl", 5), "abcd…");
        assert_eq!(short_id("abc"), "abc");
        assert_eq!(short_id("0123456789abcdef"), "0123456789ab…");
    }

    #[test]
    fn spec_follows_preset_and_applies_explicit_overrides() {
        // 跟随预设: the preset's own fps / quality / bitrate.
        assert_eq!(
            resolve_spec("low", None, None, None, 60),
            (30, 640, 50, 4000)
        );
        assert_eq!(
            resolve_spec("balanced", None, None, None, 60),
            (60, 960, 60, 12000)
        );
        assert_eq!(
            resolve_spec("high", None, None, None, 60),
            (60, 1280, 70, 25000)
        );
        // Explicit fps / quality / bitrate override the preset base.
        assert_eq!(
            resolve_spec("balanced", Some(144), Some(75), Some(30000), 165),
            (144, 960, 75, 30000)
        );
        // fps is clamped to the session cap; long_edge always comes from the preset.
        assert_eq!(
            resolve_spec("high", Some(144), None, None, 60),
            (60, 1280, 70, 25000)
        );
        // Unknown preset falls back to balanced.
        assert_eq!(
            resolve_spec("custom", None, None, None, 240),
            (60, 960, 60, 12000)
        );
    }

    #[test]
    fn fps_cap_takes_the_lowest_known_ceiling() {
        assert_eq!(fps_cap_of(0, 0), 240);
        assert_eq!(fps_cap_of(240, 60), 60); // DXGI host
        assert_eq!(fps_cap_of(240, 30), 30); // GDI host
        assert_eq!(fps_cap_of(144, 60), 60);
        assert_eq!(fps_cap_of(60, 0), 60); // relay limit only
        assert_eq!(fps_cap_of(0, 165), 165); // capture ceiling only
        assert_eq!(fps_cap_of(240, 240), 240);
    }

    #[test]
    fn bitrate_labels() {
        assert_eq!(kbps_text(0), "不限");
        assert_eq!(kbps_text(2000), "2 Mbps");
        assert_eq!(kbps_text(12000), "12 Mbps");
        assert_eq!(kbps_text(1500), "1.5 Mbps");
    }
}
