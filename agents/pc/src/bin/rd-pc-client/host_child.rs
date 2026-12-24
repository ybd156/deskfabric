//! Manages the bundled `rd-pc-agent.exe` host process for the 「本机被控」 tab.
//!
//! The host runs as a separate child process (same binary family as the CLI
//! agent), so capturing the screen and SendInput never block the UI thread and
//! the agent stays independently testable.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Maximum log lines retained for the tail view.
pub const LOG_CAP: usize = 400;

/// Name of the bundled host agent executable.
pub fn agent_exe_name() -> &'static str {
    if cfg!(windows) {
        "rd-pc-agent.exe"
    } else {
        "rd-pc-agent"
    }
}

/// Resolve the host agent path: explicit override, else next to the current
/// executable (the bundling convention).
pub fn resolve_agent_exe(override_path: &str) -> PathBuf {
    let trimmed = override_path.trim();
    if !trimmed.is_empty() {
        return PathBuf::from(trimmed);
    }
    match std::env::current_exe() {
        Ok(exe) => exe
            .parent()
            .map(|dir| dir.join(agent_exe_name()))
            .unwrap_or_else(|| PathBuf::from(agent_exe_name())),
        Err(_) => PathBuf::from(agent_exe_name()),
    }
}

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
    client
        .create_pairing_code(&token)
        .map_err(|e| format!("生成配对码失败: {e}"))
}

/// State of the child process plus its captured log tail.
pub struct AgentProcess {
    child: Option<Child>,
    logs: Arc<Mutex<VecDeque<String>>>,
    pub exe: PathBuf,
    pub data_dir: PathBuf,
    pub started_at: Option<Instant>,
    pub exit_note: Option<String>,
    pub last_relay: String,
    pub last_name: String,
}

impl AgentProcess {
    pub fn new(exe: PathBuf, data_dir: PathBuf) -> Self {
        AgentProcess {
            child: None,
            logs: Arc::new(Mutex::new(VecDeque::new())),
            exe,
            data_dir,
            started_at: None,
            exit_note: None,
            last_relay: String::new(),
            last_name: String::new(),
        }
    }

    pub fn is_running(&mut self) -> bool {
        self.poll();
        self.child.is_some()
    }

    pub fn log_tail(&self) -> Vec<String> {
        self.logs.lock().map(|l| l.iter().cloned().collect()).unwrap_or_default()
    }

    pub fn push_log(&self, line: impl Into<String>) {
        if let Ok(mut logs) = self.logs.lock() {
            if logs.len() >= LOG_CAP {
                logs.pop_front();
            }
            logs.push_back(line.into());
        }
    }

    /// Launch `rd-pc-agent run --relay <relay> --name <name> --data-dir <dir>`.
    ///
    /// `account_token` (relay account session, `rdu_...`) is passed to the
    /// child through `RDPC_ACCOUNT_TOKEN` so its device registration is bound
    /// to the logged-in account.
    pub fn start(&mut self, relay: &str, name: &str, account_token: Option<&str>) -> Result<(), String> {
        self.poll();
        if self.child.is_some() {
            return Err("本机被控已在运行".to_string());
        }
        if !self.exe.is_file() {
            let msg = format!(
                "找不到被控程序：{}\n请将 {} 放在 rd-pc-client 同一目录，或在下方填写正确路径。",
                self.exe.display(),
                agent_exe_name()
            );
            self.push_log(format!("[client] {msg}"));
            self.exit_note = Some(msg.clone());
            return Err(msg);
        }
        std::fs::create_dir_all(&self.data_dir)
            .map_err(|e| format!("无法创建数据目录 {}: {e}", self.data_dir.display()))?;
        let mut cmd = Command::new(&self.exe);
        cmd.arg("run")
            .arg("--relay")
            .arg(relay)
            .arg("--name")
            .arg(name)
            .arg("--data-dir")
            .arg(&self.data_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(token) = account_token.map(str::trim).filter(|t| !t.is_empty()) {
            cmd.env("RDPC_ACCOUNT_TOKEN", token);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("启动被控程序失败 ({}): {e}", self.exe.display()))?;
        let out = child.stdout.take();
        let err = child.stderr.take();
        if let Some(pipe) = out {
            spawn_reader(pipe, Arc::clone(&self.logs), "out");
        }
        if let Some(pipe) = err {
            spawn_reader(pipe, Arc::clone(&self.logs), "err");
        }
        self.logs.lock().map(|mut l| l.clear()).ok();
        self.push_log(format!(
            "[client] 启动 {} run --relay {} --name {} --data-dir {}",
            self.exe.display(),
            relay,
            name,
            self.data_dir.display()
        ));
        self.last_relay = relay.to_string();
        self.last_name = name.to_string();
        self.started_at = Some(Instant::now());
        self.exit_note = None;
        self.child = Some(child);
        Ok(())
    }

    /// Reap the child if it exited and record the exit status in the log.
    pub fn poll(&mut self) {
        let status = match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => return,
        };
        match status {
            Ok(Some(st)) => {
                self.push_log(format!("[client] 被控进程已退出: {st}"));
                self.exit_note = Some(format!("被控进程已退出: {st}"));
                self.child = None;
                self.started_at = None;
            }
            Ok(None) => {}
            Err(e) => {
                self.push_log(format!("[client] 等待被控进程状态失败: {e}"));
                self.child = None;
                self.started_at = None;
            }
        }
    }

    /// Stop the child (kill + wait). Safe to call when not running.
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            self.push_log("[client] 正在停止本机被控…");
            let _ = child.kill();
            match child.wait() {
                Ok(st) => {
                    self.push_log(format!("[client] 本机被控已停止 ({st})"));
                    self.exit_note = Some(format!("已停止 ({st})"));
                }
                Err(e) => self.push_log(format!("[client] 停止被控进程失败: {e}")),
            }
        }
        self.started_at = None;
    }
}

impl Drop for AgentProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn_reader<R: std::io::Read + Send + 'static>(
    pipe: R,
    logs: Arc<Mutex<VecDeque<String>>>,
    _tag: &'static str,
) {
    std::thread::Builder::new()
        .name("rd-host-log".into())
        .spawn(move || {
            let reader = BufReader::new(pipe);
            for line in reader.lines() {
                match line {
                    Ok(line) => {
                        if line.trim().is_empty() {
                            continue;
                        }
                        if let Ok(mut logs) = logs.lock() {
                            if logs.len() >= LOG_CAP {
                                logs.pop_front();
                            }
                            logs.push_back(line);
                        }
                    }
                    Err(_) => break,
                }
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_bundled_exe_next_to_current_exe_and_honours_override() {
        let auto = resolve_agent_exe("   ");
        assert_eq!(auto.file_name().unwrap().to_str().unwrap(), agent_exe_name());
        assert_eq!(auto.parent(), std::env::current_exe().ok().unwrap().parent());
        let custom = resolve_agent_exe(r"D:\tools\agent.exe");
        assert_eq!(custom, PathBuf::from(r"D:\tools\agent.exe"));
    }

    #[test]
    fn host_data_dir_is_a_subdirectory_of_the_client_data_dir() {
        let d = host_data_dir(Path::new(r"C:\x\rd-pc-agent"));
        assert_eq!(d, PathBuf::from(r"C:\x\rd-pc-agent\host"));
    }

    #[test]
    fn start_with_missing_exe_reports_clear_error() {
        let dir = std::env::temp_dir().join(format!("rd-pc-client-hosttest-{}", std::process::id()));
        let mut proc = AgentProcess::new(PathBuf::from(r"Z:\definitely\missing\rd-pc-agent.exe"), dir.clone());
        let err = proc.start("http://127.0.0.1:1", "test", None).unwrap_err();
        assert!(err.contains("找不到被控程序"), "{err}");
        assert!(err.contains("rd-pc-agent"));
        assert!(!proc.is_running());
        let logs = proc.log_tail();
        assert!(logs.iter().any(|l| l.contains("找不到被控程序")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn generate_pair_code_requires_registered_host() {
        let dir = std::env::temp_dir().join(format!("rd-pc-client-pairtest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let err = generate_pair_code(&dir).unwrap_err();
        assert!(err.contains("尚未注册"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
