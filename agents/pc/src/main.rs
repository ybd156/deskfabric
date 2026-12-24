//! `rd-pc-agent` — Windows PC host agent CLI.
//!
//! Commands (see `agents/pc/README.md`):
//!   run                 connect to the relay and serve sessions (default)
//!   register            force a fresh device registration
//!   selftest            real-hardware capture / encode / SendInput self-test
//!   pair code           create a 6-digit pairing code
//!   pairings            list paired controllers
//!   unpair <id>         remove a pairing
//!   token-rotate        rotate the device token
//!   version | help

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use rd_pc_agent::capture;
use rd_pc_agent::config::{self, Config};
use rd_pc_agent::display;
use rd_pc_agent::dpi;
use rd_pc_agent::input::SendInputBackend;
use rd_pc_agent::logger::{self, Level};
use rd_pc_agent::rest::{RestClient, RestError};
use rd_pc_agent::secrets;
use rd_pc_agent::selftest::{self, SelftestOpts};
use rd_pc_agent::session::{self, ConsoleCmd, HostBackends, HostOptions};
use rd_protocol::presets::Preset;

/// Non-common default port (captain rule: never 8787 / 8080 in defaults).
const DEFAULT_RELAY: &str = "https://relay.683868.xyz";

const HELP: &str = "\
rd-pc-agent — Windows PC host agent (remote desktop MVP)

USAGE:
  rd-pc-agent [GLOBAL OPTIONS] <command> [ARGS]

COMMANDS:
  run                      Connect to the relay and serve remote sessions (default)
  register                 Force a fresh device registration (overwrites the saved token)
  selftest [OPTIONS]       Real-hardware self-test (DPI, capture, JPEG, SendInput)
      --frames <N>         Frames captured for throughput (default 30)
      --long-edge <N>      Capture long edge in px (default 960)
      --quality <N>        JPEG quality 40..85 (default 65)
      --invasive           Also test left click, wheel and text typing (disturbs the focused window)
  pair code                Create a 6-digit pairing code (valid 300 s, single-use, rate limited)
  pairings                 List paired controllers
  unpair <controller_id>   Remove a pairing
  token-rotate             Rotate the device token via the relay
  version                  Print version
  help                     Show this help

GLOBAL OPTIONS:
  --config <path>          Config file (default: <data-dir>/config.json)
  --data-dir <dir>         Data directory for config/token/logs (env RDPC_AGENT_DATA_DIR)
  --relay <url>            Relay HTTP base (default: https://relay.683868.xyz; env RDPC_AGENT_RELAY)
  --name <name>            Device display name shown to controllers (env RDPC_AGENT_NAME)
  --preset <p>             Default stream preset: low | balanced | high (env RDPC_AGENT_PRESET)
  --log-level <l>          error | warn | info | debug (env RDPC_AGENT_LOG_LEVEL)
  --no-log-file            Do not write <data-dir>/logs/agent.log
  --enroll-secret <s>      Enroll secret for register (prefer env RDPC_AGENT_ENROLL_SECRET)

CONSOLE COMMANDS (while `run` is active, type + Enter):
  pair | pairings | unpair <controller_id> | token-rotate | quit

EXIT CODES:
  0 success · 1 runtime/self-test failure · 2 usage error
";

struct Cli {
    command: String,
    rest: Vec<String>,
    config_path: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    relay: Option<String>,
    name: Option<String>,
    preset: Option<String>,
    log_level: Option<String>,
    no_log_file: bool,
    enroll_secret: Option<String>,
    selftest: SelftestOpts,
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn usage_error(msg: &str) -> ExitCode {
    eprintln!("error: {msg}\n\nRun `rd-pc-agent help` for usage.");
    ExitCode::from(2)
}

fn parse_cli() -> Result<Cli, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut cli = Cli {
        command: String::new(),
        rest: Vec::new(),
        config_path: None,
        data_dir: None,
        relay: None,
        name: None,
        preset: None,
        log_level: None,
        no_log_file: false,
        enroll_secret: None,
        selftest: SelftestOpts::default(),
    };
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let take_value = |i: &mut usize, flag: &str| -> Result<String, String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        match a {
            "-h" | "--help" | "help" => {
                cli.command = "help".into();
                i += 1;
            }
            "-V" | "--version" => {
                cli.command = "version".into();
                i += 1;
            }
            "--config" => {
                cli.config_path = Some(PathBuf::from(take_value(&mut i, "--config")?));
                i += 1;
            }
            "--data-dir" => {
                cli.data_dir = Some(PathBuf::from(take_value(&mut i, "--data-dir")?));
                i += 1;
            }
            "--relay" => {
                cli.relay = Some(take_value(&mut i, "--relay")?);
                i += 1;
            }
            "--name" => {
                cli.name = Some(take_value(&mut i, "--name")?);
                i += 1;
            }
            "--preset" => {
                cli.preset = Some(take_value(&mut i, "--preset")?);
                i += 1;
            }
            "--log-level" => {
                cli.log_level = Some(take_value(&mut i, "--log-level")?);
                i += 1;
            }
            "--no-log-file" => {
                cli.no_log_file = true;
                i += 1;
            }
            "--enroll-secret" => {
                cli.enroll_secret = Some(take_value(&mut i, "--enroll-secret")?);
                i += 1;
            }
            "--frames" => {
                let v = take_value(&mut i, "--frames")?;
                cli.selftest.frames = v.parse().map_err(|_| format!("invalid --frames: {v}"))?;
                i += 1;
            }
            "--long-edge" => {
                let v = take_value(&mut i, "--long-edge")?;
                let n: u16 = v.parse().map_err(|_| format!("invalid --long-edge: {v}"))?;
                if !(320..=1920).contains(&n) {
                    return Err("--long-edge must be within 320..=1920".into());
                }
                cli.selftest.long_edge = n;
                i += 1;
            }
            "--quality" => {
                let v = take_value(&mut i, "--quality")?;
                let n: u8 = v.parse().map_err(|_| format!("invalid --quality: {v}"))?;
                if !(40..=85).contains(&n) {
                    return Err("--quality must be within 40..=85".into());
                }
                cli.selftest.quality = n;
                i += 1;
            }
            "--invasive" => {
                cli.selftest.invasive = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option: {other}"));
            }
            other => {
                if cli.command.is_empty() {
                    cli.command = other.to_string();
                } else {
                    cli.rest.push(other.to_string());
                }
                i += 1;
            }
        }
    }
    if cli.command.is_empty() {
        cli.command = "run".into();
    }
    Ok(cli)
}

/// Resolve the effective config: file (if present) + CLI/env overrides.
fn resolve_config(cli: &Cli) -> Result<(Config, PathBuf), String> {
    let config_path = cli
        .config_path
        .clone()
        .or_else(|| env_nonempty("RDPC_AGENT_CONFIG").map(PathBuf::from))
        .unwrap_or_else(config::default_config_path);
    let relay_override = cli
        .relay
        .clone()
        .or_else(|| env_nonempty("RDPC_AGENT_RELAY"));
    let name_override = cli
        .name
        .clone()
        .or_else(|| env_nonempty("RDPC_AGENT_NAME"));

    let mut cfg = match config::load(&config_path)? {
        Some(c) => c,
        None => Config::new(relay_override.as_deref().unwrap_or(DEFAULT_RELAY), name_override.as_deref()),
    };
    if let Some(r) = &relay_override {
        cfg.relay_url = r.clone();
    }
    if let Some(n) = &name_override {
        cfg.name = n.clone();
    }
    if let Some(p) = &cli.preset {
        cfg.preset = p.clone();
    } else if let Some(p) = env_nonempty("RDPC_AGENT_PRESET") {
        cfg.preset = p;
    }
    if let Some(l) = &cli.log_level {
        cfg.log_level = l.clone();
    } else if let Some(l) = env_nonempty("RDPC_AGENT_LOG_LEVEL") {
        cfg.log_level = l;
    }
    if cli.no_log_file {
        cfg.log_file = false;
    }
    cfg.normalize()?;
    Ok((cfg, config_path))
}

fn enroll_secret(cli: &Cli) -> Option<String> {
    cli.enroll_secret
        .clone()
        .or_else(|| env_nonempty("RDPC_AGENT_ENROLL_SECRET"))
}

/// Relay account session token (`rdu_...`) used to bind host registration to a
/// logged-in account when the relay requires accounts. Passed by the GUI client
/// through the environment, or set manually for CLI use.
fn account_token() -> Option<String> {
    env_nonempty("RDPC_ACCOUNT_TOKEN")
}

fn init_logger(cfg: &Config) {
    let level = Level::parse(&cfg.log_level).unwrap_or(Level::Info);
    let file = if cfg.log_file {
        Some(config::default_log_path())
    } else {
        None
    };
    logger::init(level, file, true);
}

fn print_rest_error(action: &str, e: &RestError) {
    eprintln!("{action}失败: {e}");
    if e.status == Some(429) {
        eprintln!("  提示: 配对码有频率限制（每 5 秒 1 次），请稍后再试。");
    }
}

/// Register a new device and persist token + config. Used by `register` and by
/// `run` when no token/device_id is stored yet.
fn do_register(cfg: &mut Config, config_path: &std::path::Path, secret: Option<String>) -> Result<(), String> {
    let rest = RestClient::new(cfg.http_base());
    let account = account_token();
    let reg = rest
        .register(
            secret.as_deref(),
            account.as_deref(),
            &cfg.name,
            &cfg.platform,
            &cfg.client_version,
        )
        .map_err(|e| e.to_string())?;
    cfg.device_id = reg.device_id.clone();
    config::save(config_path, cfg)?;
    secrets::save_token(&config::default_token_path(), &reg.device_token)?;
    println!("设备注册成功: device_id={}", reg.device_id);
    println!("配置已保存: {}", config_path.display());
    println!("令牌已保存: {}", config::default_token_path().display());
    Ok(())
}

fn cmd_register(cli: &Cli) -> ExitCode {
    let (mut cfg, config_path) = match resolve_config(cli) {
        Ok(v) => v,
        Err(e) => return usage_error(&e),
    };
    // force a fresh identity: drop any old token
    let token_path = config::default_token_path();
    if token_path.exists() {
        let _ = secrets::delete_token(&token_path);
    }
    match do_register(&mut cfg, &config_path, enroll_secret(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("注册失败: {e}");
            ExitCode::from(1)
        }
    }
}

fn cmd_selftest(cli: &Cli) -> ExitCode {
    let code = selftest::run_selftest(&cli.selftest);
    ExitCode::from(code as u8)
}

fn load_token_or_err(_cfg: &Config) -> Result<String, String> {
    let path = config::default_token_path();
    match secrets::load_token(&path)? {
        Some(t) => Ok(t),
        None => Err(format!(
            "未找到设备令牌（{}）。请先运行 `rd-pc-agent register` 或 `rd-pc-agent run` 完成注册。",
            path.display()
        )),
    }
}

fn cmd_pair(cli: &Cli) -> ExitCode {
    let (cfg, _) = match resolve_config(cli) {
        Ok(v) => v,
        Err(e) => return usage_error(&e),
    };
    let sub = cli.rest.first().map(|s| s.as_str()).unwrap_or("");
    if !matches!(sub, "code" | "create" | "new") {
        return usage_error("usage: rd-pc-agent pair code");
    }
    let token = match load_token_or_err(&cfg) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    let rest = RestClient::new(cfg.http_base());
    match rest.create_pairing_code(&token) {
        Ok(pc) => {
            session::print_pair_code(&pc.code, pc.ttl_s, pc.expires_at);
            ExitCode::SUCCESS
        }
        Err(e) => {
            print_rest_error("创建配对码", &e);
            ExitCode::from(1)
        }
    }
}

fn cmd_pairings(cli: &Cli) -> ExitCode {
    let (cfg, _) = match resolve_config(cli) {
        Ok(v) => v,
        Err(e) => return usage_error(&e),
    };
    let token = match load_token_or_err(&cfg) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    let rest = RestClient::new(cfg.http_base());
    match rest.list_pairings(&token) {
        Ok(v) => {
            session::print_pairings(&v);
            ExitCode::SUCCESS
        }
        Err(e) => {
            print_rest_error("获取配对列表", &e);
            ExitCode::from(1)
        }
    }
}

fn cmd_unpair(cli: &Cli) -> ExitCode {
    let (cfg, _) = match resolve_config(cli) {
        Ok(v) => v,
        Err(e) => return usage_error(&e),
    };
    let Some(cid) = cli.rest.first().cloned() else {
        return usage_error("usage: rd-pc-agent unpair <controller_id>");
    };
    let token = match load_token_or_err(&cfg) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    let rest = RestClient::new(cfg.http_base());
    match rest.delete_pairing(&token, &cid) {
        Ok(()) => {
            println!("已解除配对: {cid}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            print_rest_error("解除配对", &e);
            ExitCode::from(1)
        }
    }
}

fn cmd_token_rotate(cli: &Cli) -> ExitCode {
    let (cfg, _) = match resolve_config(cli) {
        Ok(v) => v,
        Err(e) => return usage_error(&e),
    };
    let token = match load_token_or_err(&cfg) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    let rest = RestClient::new(cfg.http_base());
    match rest.rotate_token(&token) {
        Ok(reg) => {
            if let Err(e) = secrets::save_token(&config::default_token_path(), &reg.device_token) {
                eprintln!("令牌已轮换但保存失败: {e}");
                return ExitCode::from(1);
            }
            println!(
                "设备令牌已轮换并保存: {}",
                config::default_token_path().display()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            print_rest_error("轮换令牌", &e);
            ExitCode::from(1)
        }
    }
}

fn spawn_console(tx: std_mpsc::Sender<ConsoleCmd>) {
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut line = String::new();
        loop {
            line.clear();
            match stdin.lock().read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let cmd = line.trim();
            if cmd.is_empty() {
                continue;
            }
            let mapped = match cmd {
                "pair" | "pairing" | "code" | "pair code" => Some(ConsoleCmd::PairCode),
                "pairings" | "list" => Some(ConsoleCmd::Pairings),
                "token-rotate" | "rotate" => Some(ConsoleCmd::TokenRotate),
                "quit" | "exit" | "q" => Some(ConsoleCmd::Quit),
                _ => {
                    if let Some(rest) = cmd.strip_prefix("unpair ") {
                        let id = rest.trim();
                        if id.is_empty() {
                            println!("用法: unpair <controller_id>");
                            None
                        } else {
                            Some(ConsoleCmd::Unpair(id.to_string()))
                        }
                    } else {
                        println!(
                            "未知命令: {cmd}（可用: pair | pairings | unpair <controller_id> | token-rotate | quit）"
                        );
                        None
                    }
                }
            };
            if let Some(c) = mapped {
                if tx.send(c).is_err() {
                    break;
                }
            }
        }
    });
}

fn cmd_run(cli: &Cli) -> ExitCode {
    let (mut cfg, config_path) = match resolve_config(cli) {
        Ok(v) => v,
        Err(e) => return usage_error(&e),
    };
    init_logger(&cfg);

    // ---- ensure registered ----
    let token_path = config::default_token_path();
    let mut token = match secrets::load_token(&token_path) {
        Ok(t) => t,
        Err(e) => {
            logger::error(&format!("读取设备令牌失败: {e}"));
            return ExitCode::from(1);
        }
    };
    if token.is_none() || cfg.device_id.is_empty() {
        logger::info("未找到设备令牌或 device_id，开始注册设备…");
        if let Err(e) = do_register(&mut cfg, &config_path, enroll_secret(cli)) {
            logger::error(&format!("设备注册失败: {e}"));
            return ExitCode::from(1);
        }
        token = match secrets::load_token(&token_path) {
            Ok(t) => t,
            Err(e) => {
                logger::error(&format!("读取设备令牌失败: {e}"));
                return ExitCode::from(1);
            }
        };
    }
    let Some(token) = token else {
        logger::error("设备令牌缺失");
        return ExitCode::from(1);
    };

    // ---- DPI awareness BEFORE any metrics/capture ----
    let dpi_status = dpi::enable_per_monitor_v2();
    if !dpi_status.per_monitor {
        logger::warn(&format!(
            "per-monitor DPI awareness unavailable (awareness={}, method={}, last_error={}); coordinates may be scaled",
            dpi_status.awareness, dpi_status.method, dpi_status.last_error
        ));
    }

    // ---- capture backend (primary monitor) ----
    let preset = Preset::parse(&cfg.preset).unwrap_or(Preset::Balanced);
    let long_edge = preset.spec().long_edge;
    let capture = match capture::create_best(long_edge) {
        Ok((c, fallback)) => {
            if let Some(reason) = &fallback {
                logger::warn(&format!("DXGI Desktop Duplication 不可用，已回退 GDI 采集: {reason}"));
            }
            logger::info(&format!(
                "capture ready: backend={} source={}x{} output={}x{}",
                c.name(),
                c.source_size().0,
                c.source_size().1,
                c.output_size().0,
                c.output_size().1
            ));
            Some(c)
        }
        Err(e) => {
            logger::error(&format!("屏幕采集初始化失败: {e}"));
            return ExitCode::from(1);
        }
    };

    // ---- input backend ----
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
    let input = SendInputBackend::new(metrics);

    // ---- console + ctrl-c → ConsoleCmd ----
    let (console_tx, console_rx) = tokio::sync::mpsc::unbounded_channel::<ConsoleCmd>();
    let (std_tx, std_rx) = std_mpsc::channel::<ConsoleCmd>();
    spawn_console(std_tx);
    // bridge std mpsc → tokio mpsc
    std::thread::spawn(move || {
        while let Ok(c) = std_rx.recv() {
            if console_tx.send(c).is_err() {
                break;
            }
        }
    });
    // ctrl-c → Quit
    let cc_tx_holder: std::sync::Arc<std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<ConsoleCmd>>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    let _ = cc_tx_holder;

    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            logger::error(&format!("创建 tokio runtime 失败: {e}"));
            return ExitCode::from(1);
        }
    };

    let backends = HostBackends {
        capture,
        input: Box::new(input),
    };
    let opts = HostOptions {
        console_rx: Some(console_rx),
        max_seconds: None,
        max_frames: None,
        stop: None,
        account_token: std::env::var("RDPC_ACCOUNT_TOKEN")
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty()),
    };

    let token_path_opt = Some(token_path);
    let result = rt.block_on(async move {
        let run = session::run_host(cfg, token, token_path_opt, backends, opts);
        tokio::select! {
            r = run => r,
            _ = tokio::signal::ctrl_c() => {
                println!("收到 Ctrl-C，正在退出…");
                Ok(0u64)
            }
        }
    });
    match result {
        Ok(frames) => {
            logger::info(&format!("agent 已退出（本次进程发送 {frames} 帧）"));
            ExitCode::SUCCESS
        }
        Err(e) => {
            logger::error(&format!("agent 异常退出: {e}"));
            ExitCode::from(1)
        }
    }
}

fn main() -> ExitCode {
    let cli = match parse_cli() {
        Ok(c) => c,
        Err(e) => return usage_error(&e),
    };
    // --data-dir must be visible to config::data_dir() before any path is computed.
    if let Some(dir) = &cli.data_dir {
        std::env::set_var("RDPC_AGENT_DATA_DIR", dir);
    }

    match cli.command.as_str() {
        "help" => {
            print!("{HELP}");
            let _ = std::io::stdout().flush();
            ExitCode::SUCCESS
        }
        "version" => {
            println!("rd-pc-agent {} (protocol 1)", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "selftest" => cmd_selftest(&cli),
        "register" => cmd_register(&cli),
        "run" => cmd_run(&cli),
        "pair" => cmd_pair(&cli),
        "pairings" => cmd_pairings(&cli),
        "unpair" => cmd_unpair(&cli),
        "token-rotate" => cmd_token_rotate(&cli),
        other => usage_error(&format!("unknown command: {other}")),
    }
}

// Keep `Duration` import used when compiled without the selftest timing helpers.
#[allow(dead_code)]
fn _unused(_: Duration) {}
