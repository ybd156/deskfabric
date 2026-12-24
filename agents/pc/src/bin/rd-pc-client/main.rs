#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! `rd-pc-client` — DeskFabric 的 Windows 原生客户端（eframe/egui，无浏览器/WebView）。
//!
//! 同时承担两个角色：
//! - 「远程控制」：配对中继上的主机、查看已配对主机、建立 WS 会话并显示画面、发送键鼠输入；
//! - 「本机被控」：在应用进程内启动/停止被控服务、查看日志、生成配对码。
//!
//! 本文件只做参数解析与窗口启动；界面与逻辑在 `app` / `controller` / `host_view` 等模块。

mod account;
mod app;
mod controller;
mod host_child;
mod host_view;
mod theme;

use std::path::PathBuf;

use eframe::egui;

fn print_usage(program: &str) {
    println!(
        "DeskFabric Windows 原生客户端（{program}）

用法:
  {program} [--data-dir <目录>]

页面:
  远程控制  输入 6 位配对码配对主机；查看已配对主机（在线状态）；连接后显示远程画面并发送键鼠输入
  本机被控  在应用内启动/停止被控服务（单 exe，无需额外进程），查看运行日志，生成 6 位配对码

选项:
  --data-dir <目录>   本机数据根目录（默认 %LOCALAPPDATA%\\rd-pc-agent）
                        · 控制端配置：<目录>\\client\\controller.json
                        · 被控端数据：<目录>\\host\\（config.json、token.dpapi）
  -h, --help          显示本帮助

环境变量:
  RDPC_RELAY_URL      可覆盖默认中继地址（默认 https://relay.683868.xyz）

被控服务:
  被控服务直接运行在本应用进程内，不需要 rd-pc-agent.exe；关闭应用即停止被控。
  运行日志显示在「本机被控」页右侧，同时写入 <数据目录>\\host\\host.log。

说明:
  本程序为未签名的 Windows 可执行文件，首次运行可能被 SmartScreen 提示；请确认来源后选择「仍要运行」。
"
    );
}

fn default_data_dir() -> PathBuf {
    rd_pc_agent::config::data_dir()
}

/// 返回 `Ok(Some(dir))` 表示运行 GUI，`Ok(None)` 表示已打印帮助并应退出 0。
fn parse_args(args: &[String]) -> Result<Option<PathBuf>, String> {
    let mut data_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "-h" || arg == "--help" {
            return Ok(None);
        } else if arg == "--data-dir" {
            let value = args
                .get(i + 1)
                .ok_or_else(|| "--data-dir 需要一个目录参数".to_string())?;
            if value.trim().is_empty() {
                return Err("--data-dir 不能为空".to_string());
            }
            data_dir = Some(PathBuf::from(value));
            i += 2;
        } else if let Some(rest) = arg.strip_prefix("--data-dir=") {
            if rest.trim().is_empty() {
                return Err("--data-dir 不能为空".to_string());
            }
            data_dir = Some(PathBuf::from(rest));
            i += 1;
        } else {
            return Err(format!("未知参数：{arg}"));
        }
    }
    Ok(Some(data_dir.unwrap_or_else(default_data_dir)))
}

fn run_gui(data_dir: PathBuf) -> eframe::Result<()> {
    // Logs from the in-process host thread land in the process-wide ring that
    // the 「本机被控」 log view reads (`logger::recent_lines`).
    let log_path = data_dir.join("host").join("host.log");
    rd_pc_agent::logger::init(rd_pc_agent::logger::Level::Info, Some(log_path), false);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("DeskFabric 远程桌面")
            .with_app_id("rd-pc-client")
            .with_inner_size([1280.0, 840.0])
            .with_min_inner_size([1020.0, 680.0]),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "DeskFabric 远程桌面",
        options,
        Box::new(move |cc| Ok(Box::new(app::ClientApp::new(cc, data_dir.clone())))),
    )
}

fn main() {
    let all_args: Vec<String> = std::env::args().collect();
    let program = all_args
        .first()
        .map(|s| s.as_str())
        .and_then(|s| std::path::Path::new(s).file_name().and_then(|n| n.to_str()))
        .unwrap_or("rd-pc-client.exe");
    let args = &all_args[1..];
    let data_dir = match parse_args(args) {
        Ok(Some(dir)) => dir,
        Ok(None) => {
            print_usage(program);
            std::process::exit(0);
        }
        Err(msg) => {
            eprintln!("参数错误：{msg}\n");
            print_usage(program);
            std::process::exit(2);
        }
    };

    if let Err(err) = run_gui(data_dir) {
        let dbg = format!("{err:?}");
        let hint = if dbg.contains("Winit") || dbg.contains("EventLoop") || dbg.contains("Window") {
            "\n提示：无法初始化图形窗口。请确认在带桌面的 Windows 会话中运行，且显卡/远程桌面支持 OpenGL 或 DirectX。"
        } else {
            ""
        };
        eprintln!("rd-pc-client 启动失败：{err}{hint}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_args_handles_data_dir_and_help() {
        assert!(parse_args(&v(&["--help"])).unwrap().is_none());
        assert!(parse_args(&v(&["-h"])).unwrap().is_none());
        let dir = parse_args(&v(&["--data-dir", "C:\\tmp\\rd"])).unwrap().unwrap();
        assert_eq!(dir, PathBuf::from("C:\\tmp\\rd"));
        let dir = parse_args(&v(&["--data-dir=C:\\tmp\\rd2"])).unwrap().unwrap();
        assert_eq!(dir, PathBuf::from("C:\\tmp\\rd2"));
        assert!(parse_args(&v(&["--data-dir"])).is_err());
        assert!(parse_args(&v(&["--data-dir="])).is_err());
        assert!(parse_args(&v(&["--bogus"])).is_err());
        // 无参数 → 默认数据目录
        assert!(parse_args(&v(&[])).unwrap().is_some());
    }
}
