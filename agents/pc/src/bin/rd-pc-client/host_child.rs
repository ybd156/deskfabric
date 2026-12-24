//! 进程内「本机被控」服务：直接在 GUI 进程的后台线程里运行 `session::run_host`，
//! 不再拉起 `rd-pc-agent.exe` 子进程。`rd-pc-agent.exe` 这个 bin 仍然保留以兼容
//! 旧用法与 CI。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Number of recent log lines shown in the host log view.
pub const LOG_CAP: usize = 400;

/// Host agent data directory (kept separate from the controller profile).
pub fn host_data_dir(client_data_dir: &Path) -> PathBuf {
    client_data_dir.join("host")
}

/// Read the pairing code from the host's persisted registration (config.json +
/// DPAPI token) via the REST API — the same path as `rd-pc-agent pair code`.
pub fn generate_pair_code(
    host_data_dir: &Path,
) -> Result<rd_pc_agent::rest::PairingCode, String> {
    use rd_pc_agent::{config, rest, secrets};
    let cfg_path = host_data_dir.join("config.json");
    let cfg = config::load(&cfg_path)?
        .ok_or_else(|| "被控端尚未注册：请先点击「启动本机被控」".to_string())?;
    let token_path = host_data_dir.join("token.dpapi");
    let token = secrets::load_token(&token_path)?
        .ok_or_else(|| "被控端令牌缺失：请重新启动本机被控完成注册".to_string())?;
    let client = rest::RestClient::new(cfg.http_base());
    match client.create_pairing_code(&token) {
        Ok(code) => Ok(code),
        Err(e) if e.is_auth_error() => Err(
            "本机设备凭据已失效（可能已在管理后台删除该设备）。被控服务运行时会自动重新注册本机，请等 2–3 秒后再次点击「生成配对码」；若仍未恢复，请点「停止」后再点「启动本机被控」。"
                .to_string(),
        ),
        Err(e) => Err(format!("生成配对码失败: {e}")),
    }
}

/// Lifecycle state of the in-process host service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostRunState {
    Stopped,
    Starting { device_id: String, name: String },
    Running { device_id: String, name: String },
    Stopping { device_id: String, name: String },
    Failed(String),
}

impl HostRunState {
    pub fn can_start(&self) -> bool {
        matches!(self, HostRunState::Stopped | HostRunState::Failed(_))
    }
    pub fn can_stop(&self) -> bool {
        matches!(self, HostRunState::Starting { .. } | HostRunState::Running { .. })
    }
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            HostRunState::Starting { .. }
                | HostRunState::Running { .. }
                | HostRunState::Stopping { .. }
        )
    }
    pub fn device_id(&self) -> Option<&str> {
        match self {
            HostRunState::Starting { device_id, .. }
            | HostRunState::Running { device_id, .. }
            | HostRunState::Stopping { device_id, .. } => Some(device_id.as_str()),
            _ => None,
        }
    }
    pub fn name(&self) -> Option<&str> {
        match self {
            HostRunState::Starting { name, .. }
            | HostRunState::Running { name, .. }
            | HostRunState::Stopping { name, .. } => Some(name.as_str()),
            _ => None,
        }
    }
    /// Short Chinese label for the status pill.
    pub fn label(&self) -> &'static str {
        match self {
            HostRunState::Stopped => "未启动",
            HostRunState::Starting { .. } => "启动中",
            HostRunState::Running { .. } => "运行中",
            HostRunState::Stopping { .. } => "正在停止",
            HostRunState::Failed(_) => "启动失败",
        }
    }
    pub fn error(&self) -> Option<&str> {
        match self {
            HostRunState::Failed(e) => Some(e.as_str()),
            _ => None,
        }
    }
    pub fn start_requested(self, device_id: String, name: String) -> HostRunState {
        if self.can_start() {
            HostRunState::Starting { device_id, name }
        } else {
            self
        }
    }
    pub fn started(self, device_id: String, name: String) -> HostRunState {
        match self {
            HostRunState::Starting { .. } => HostRunState::Running { device_id, name },
            HostRunState::Stopping { .. } => HostRunState::Stopping { device_id, name },
            other => other,
        }
    }
    pub fn stop_requested(self) -> HostRunState {
        match self {
            HostRunState::Starting { device_id, name }
            | HostRunState::Running { device_id, name } => {
                HostRunState::Stopping { device_id, name }
            }
            other => other,
        }
    }
    /// Final transition when the worker thread exits. `err` is `Some` when it
    /// failed without a stop request.
    pub fn exited(self, err: Option<String>) -> HostRunState {
        match self {
            HostRunState::Stopping { .. } | HostRunState::Stopped => HostRunState::Stopped,
            HostRunState::Starting { .. } | HostRunState::Running { .. } => match err {
                Some(e) => HostRunState::Failed(e),
                None => HostRunState::Stopped,
            },
            HostRunState::Failed(e) => match err {
                Some(_) => HostRunState::Failed(e),
                None => HostRunState::Stopped,
            },
        }
    }
}

/// True when a stored config + token pair is sufficient to skip registration.
pub fn host_registered(cfg: Option<&rd_pc_agent::config::Config>, token: Option<&str>) -> bool {
    match (cfg, token) {
        (Some(c), Some(t)) => !c.device_id.trim().is_empty() && !t.trim().is_empty(),
        _ => false,
    }
}

struct HostInner {
    dir: PathBuf,
    state: Mutex<HostRunState>,
    stop: Arc<AtomicBool>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

/// Handle to the in-process host worker. Cheap to keep in `HostView`.
#[derive(Clone)]
pub struct InProcHost {
    inner: Arc<HostInner>,
}

impl InProcHost {
    pub fn new(host_dir: PathBuf) -> Self {
        InProcHost {
            inner: Arc::new(HostInner {
                dir: host_dir,
                state: Mutex::new(HostRunState::Stopped),
                stop: Arc::new(AtomicBool::new(false)),
                handle: Mutex::new(None),
            }),
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.dir
    }

    /// Current state (joins a finished worker thread as a side effect).
    pub fn poll_state(&self) -> HostRunState {
        self.reap();
        self.inner
            .state
            .lock()
            .map(|s| s.clone())
            .unwrap_or(HostRunState::Stopped)
    }

    pub fn is_active(&self) -> bool {
        self.poll_state().is_active()
    }

    pub fn was_stop_requested(&self) -> bool {
        self.inner.stop.load(Ordering::SeqCst)
    }

    fn reap(&self) {
        let finished = self
            .inner
            .handle
            .lock()
            .ok()
            .and_then(|mut h| h.as_ref().map(|j| j.is_finished()).map(|f| (f, h.take())))
            .and_then(|(f, h)| if f { h } else { None });
        if let Some(j) = finished {
            let _ = j.join();
        }
    }

    /// Start the in-process host: register the device if needed, then run
    /// `session::run_host` on a background thread with its own tokio runtime.
    ///
    /// `account_token` (`rdu_...`) is required: the host device is bound to the
    /// logged-in relay account.
    pub fn start(
        &self,
        relay: &str,
        name: &str,
        account_token: Option<&str>,
    ) -> Result<(), String> {
        let token = account_token
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| "请先登录账号，再开启本机被控".to_string())?;
        let name = {
            let n = name.trim();
            if n.is_empty() {
                "我的 Windows 电脑".to_string()
            } else {
                n.to_string()
            }
        };
        {
            let mut st = self
                .inner
                .state
                .lock()
                .map_err(|_| "被控状态锁损坏".to_string())?;
            if !st.can_start() {
                return Err("本机被控已在运行".to_string());
            }
            let cached = rd_pc_agent::config::load(&self.inner.dir.join("config.json")).ok().flatten();
            let device_id = cached
                .as_ref()
                .map(|c| c.device_id.clone())
                .unwrap_or_default();
            *st = st.clone().start_requested(device_id, name.clone());
        }
        self.inner.stop.store(false, Ordering::SeqCst);
        let inner = self.inner.clone();
        let relay = relay.to_string();
        let account_token = token.to_string();
        let join = std::thread::Builder::new()
            .name("rd-host".into())
            .spawn(move || run_host_thread(inner, relay, name, account_token))
            .map_err(|e| {
                if let Ok(mut st) = self.inner.state.lock() {
                    *st = HostRunState::Failed(format!("无法启动被控线程: {e}"));
                }
                format!("无法启动被控线程: {e}")
            })?;
        if let Ok(mut h) = self.inner.handle.lock() {
            *h = Some(join);
        }
        Ok(())
    }

    /// Request a graceful stop. The worker thread disconnects and exits
    /// asynchronously; poll `poll_state()` until `Stopped`.
    pub fn stop(&self) {
        if let Ok(mut st) = self.inner.state.lock() {
            if st.can_stop() {
                self.inner.stop.store(true, Ordering::SeqCst);
                *st = st.clone().stop_requested();
            }
        }
    }
}

impl Drop for HostInner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn set_state(inner: &HostInner, f: impl FnOnce(HostRunState) -> HostRunState) {
    if let Ok(mut st) = inner.state.lock() {
        *st = f(st.clone());
    }
}

fn run_host_thread(inner: Arc<HostInner>, relay: String, name: String, account_token: String) {
    use rd_pc_agent::{capture, config, dpi, display, input, logger, rest, secrets, session};

    let result = (|| -> Result<(), String> {
        let host_dir = inner.dir.clone();
        let cfg_path = host_dir.join("config.json");
        let token_path = host_dir.join("token.dpapi");
        logger::info(&format!(
            "被控服务准备中: name={name} relay={relay} data_dir={}",
            host_dir.display()
        ));

        let mut cfg = match config::load(&cfg_path)? {
            Some(c) => c,
            None => config::Config::new(&relay, Some(&name)),
        };
        cfg.relay_url = relay.clone();
        cfg.name = name.clone();
        if cfg.log_level.is_empty() {
            cfg.log_level = "info".to_string();
        }
        cfg.normalize()?;

        let mut token = secrets::load_token(&token_path)?;
        if !host_registered(Some(&cfg), token.as_deref()) {
            logger::info("未找到被控设备令牌，正在用当前账号注册本机设备…");
            let client = rest::RestClient::new(cfg.http_base());
            let reg = client
                .register(
                    None,
                    Some(&account_token),
                    &cfg.name,
                    &cfg.platform,
                    &cfg.client_version,
                )
                .map_err(|e| format!("设备注册失败: {e}"))?;
            cfg.device_id = reg.device_id.clone();
            config::save(&cfg_path, &cfg)?;
            secrets::save_token(&token_path, &reg.device_token)?;
            token = Some(reg.device_token);
            logger::info(&format!("本机设备注册成功: device_id={}", reg.device_id));
        } else {
            // Persist relay/name overrides so pairing-code requests use the same relay.
            let _ = config::save(&cfg_path, &cfg);
        }
        let token = token.ok_or_else(|| "被控设备令牌缺失".to_string())?;
        let device_id = cfg.device_id.clone();

        if inner.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        set_state(&inner, |s| s.started(device_id.clone(), name.clone()));

        let dpi_status = dpi::enable_per_monitor_v2();
        if !dpi_status.per_monitor {
            logger::warn(&format!(
                "per-monitor DPI awareness unavailable (awareness={}, method={}, last_error={})",
                dpi_status.awareness, dpi_status.method, dpi_status.last_error
            ));
        }

        let preset = rd_protocol::presets::Preset::parse(&cfg.preset)
            .unwrap_or(rd_protocol::presets::Preset::Balanced);
        let capture = match capture::create_best(preset.spec().long_edge) {
            Ok((c, fallback)) => {
                if let Some(reason) = &fallback {
                    logger::warn(&format!(
                        "DXGI Desktop Duplication 不可用，已回退 GDI 采集: {reason}"
                    ));
                }
                logger::info(&format!(
                    "capture ready: backend={} source={}x{} output={}x{}",
                    c.name(),
                    c.source_size().0,
                    c.source_size().1,
                    c.output_size().0,
                    c.output_size().1
                ));
                c
            }
            Err(e) => return Err(format!("屏幕采集初始化失败: {e}")),
        };
        let metrics = display::ScreenMetrics::current();
        logger::info(&format!(
            "display: primary={}x{} virtual=({},{} {}x{})",
            metrics.primary_width,
            metrics.primary_height,
            metrics.virtual_left,
            metrics.virtual_top,
            metrics.virtual_width,
            metrics.virtual_height
        ));
        let input = input::SendInputBackend::new(metrics);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("创建 tokio runtime 失败: {e}"))?;
        let backends = session::HostBackends {
            capture: Some(capture),
            input: Box::new(input),
        };
        let opts = session::HostOptions {
            console_rx: None,
            max_seconds: None,
            max_frames: None,
            stop: Some(inner.stop.clone()),
            account_token: Some(account_token.clone()),
        };
        let run = rt.block_on(session::run_host(
            cfg,
            token,
            Some(token_path),
            backends,
            opts,
        ));
        if inner.stop.load(Ordering::SeqCst) {
            logger::info("本机被控已停止");
            Ok(())
        } else {
            match run {
                Ok(frames) => {
                    logger::info(&format!("本机被控已退出（发送 {frames} 帧）"));
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
    })();

    match result {
        Ok(()) => {
            let stopped_by_flag = inner.stop.load(Ordering::SeqCst);
            set_state(&inner, |s| {
                if stopped_by_flag {
                    HostRunState::Stopped
                } else {
                    s.exited(None)
                }
            });
        }
        Err(e) => {
            logger::error(&format!("本机被控异常: {e}"));
            let stopped_by_flag = inner.stop.load(Ordering::SeqCst);
            set_state(&inner, |s| {
                if stopped_by_flag {
                    HostRunState::Stopped
                } else {
                    s.exited(Some(e))
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rd_pc_agent::config::Config;

    #[test]
    fn state_machine_start_stop_cycle() {
        let st = HostRunState::Stopped;
        assert!(st.can_start() && !st.can_stop());
        let st = st.start_requested("dev1".into(), "PC".into());
        assert!(matches!(st, HostRunState::Starting { .. }));
        assert!(st.can_stop() && !st.can_start());
        // duplicate start is ignored
        let dup = st.clone().start_requested("x".into(), "y".into());
        assert_eq!(dup, st);
        // started while stop was requested stays Stopping
        let stopping = st.clone().stop_requested();
        assert!(matches!(stopping, HostRunState::Stopping { .. }));
        let after = stopping.clone().started("dev1".into(), "PC".into());
        assert!(matches!(after, HostRunState::Stopping { .. }));
        // exit after stop always lands in Stopped
        assert_eq!(stopping.exited(Some("boom".into())), HostRunState::Stopped);
        // normal running exit
        let running = st.started("dev1".into(), "PC".into());
        assert!(matches!(running, HostRunState::Running { .. }));
        assert_eq!(running.clone().exited(None), HostRunState::Stopped);
        assert_eq!(
            running.clone().exited(Some("err".into())),
            HostRunState::Failed("err".into())
        );
        // restart from Failed allowed
        let failed = HostRunState::Failed("err".into());
        assert!(failed.can_start());
        assert!(matches!(
            failed.start_requested("d".into(), "n".into()),
            HostRunState::Starting { .. }
        ));
        // labels
        assert_eq!(HostRunState::Stopped.label(), "未启动");
        assert_eq!(running.label(), "运行中");
    }

    #[test]
    fn registered_requires_both_config_device_and_token() {
        let mut cfg = Config::new("http://127.0.0.1:1", Some("PC"));
        assert!(!host_registered(None, None));
        assert!(!host_registered(Some(&cfg), Some("tok")));
        cfg.device_id = "dev_1".into();
        assert!(!host_registered(Some(&cfg), None));
        assert!(!host_registered(Some(&cfg), Some("  ")));
        assert!(host_registered(Some(&cfg), Some("tok")));
    }

    #[test]
    fn start_without_account_is_rejected_before_spawning() {
        let dir = std::env::temp_dir().join(format!("rdpc-host-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let host = InProcHost::new(dir.clone());
        let err = host.start("http://127.0.0.1:1", "PC", None).unwrap_err();
        assert!(err.contains("先登录"));
        assert_eq!(host.poll_state(), HostRunState::Stopped);
        let err = host.start("http://127.0.0.1:1", "PC", Some("  ")).unwrap_err();
        assert!(err.contains("先登录"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
