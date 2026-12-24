//! 「本机被控」页：启动/停止随包的 `rd-pc-agent.exe`，查看日志与生成配对码。

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, RichText, Stroke};
use rd_pc_agent::client_local::normalize_relay_url;
use rd_pc_agent::rest::PairingCode;

use crate::account::{snapshot, AccountPanel, AccountSlot};
use crate::host_child::{
    agent_exe_name, generate_pair_code, host_data_dir, resolve_agent_exe, AgentProcess, LOG_CAP,
};
use crate::theme;

const DEFAULT_RELAY: &str = "https://relay.683868.xyz";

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

pub struct HostView {
    account: AccountSlot,
    account_panel: AccountPanel,
    host_data_dir: PathBuf,
    exe_override: String,
    relay_input: String,
    name_input: String,
    agent: AgentProcess,
    was_running: bool,
    status: Option<StatusMsg>,

    pair_code: Option<PairingCode>,
    code_received_at: Option<Instant>,
    pair_busy: bool,
    code_tx: Sender<Result<PairingCode, String>>,
    code_rx: Receiver<Result<PairingCode, String>>,

    auto_scroll: bool,
}

impl HostView {
    pub fn new(client_data_dir: PathBuf, account: AccountSlot) -> Self {
        let host_dir = host_data_dir(&client_data_dir);
        let exe = resolve_agent_exe("");
        let default_relay = std::env::var("RDPC_RELAY_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_RELAY.to_string());
        let default_name = std::env::var("COMPUTERNAME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|n| format!("{n}（Windows）"))
            .unwrap_or_else(|| "我的 Windows 电脑".to_string());
        let (code_tx, code_rx) = mpsc::channel();
        Self {
            account,
            account_panel: AccountPanel::new(client_data_dir.clone()),
            host_data_dir: host_dir.clone(),
            exe_override: String::new(),
            relay_input: default_relay,
            name_input: default_name,
            agent: AgentProcess::new(exe, host_dir),
            was_running: false,
            status: None,
            pair_code: None,
            code_received_at: None,
            pair_busy: false,
            code_tx,
            code_rx,
            auto_scroll: true,
        }
    }

    fn set_status(&mut self, text: impl Into<String>, tone: Tone) {
        self.status = Some(StatusMsg {
            text: text.into(),
            tone,
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let running = self.agent.is_running();
        if self.was_running && !running {
            let note = self
                .agent
                .exit_note
                .clone()
                .unwrap_or_else(|| "被控进程已退出".to_string());
            self.set_status(
                format!("本机被控已退出：{note}（详见右侧日志）"),
                Tone::Warn,
            );
            self.pair_code = None;
            self.code_received_at = None;
        }
        self.was_running = running;

        let mut got_code = false;
        while let Ok(result) = self.code_rx.try_recv() {
            got_code = true;
            self.pair_busy = false;
            match result {
                Ok(code) => {
                    self.pair_code = Some(code);
                    self.code_received_at = Some(Instant::now());
                    self.set_status("配对码已生成，请在另一台电脑的「远程控制」页输入", Tone::Ok);
                }
                Err(e) => {
                    self.pair_code = None;
                    self.code_received_at = None;
                    self.set_status(format!("生成配对码失败：{e}"), Tone::Err);
                }
            }
        }
        if got_code || running || self.pair_busy {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        if self.pair_code_remaining().map(|r| r > 0).unwrap_or(false) {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn pair_code_remaining(&self) -> Option<u64> {
        let pc = self.pair_code.as_ref()?;
        let elapsed = self
            .code_received_at
            .map(|t| t.elapsed().as_secs())
            .unwrap_or(0);
        Some(pc.ttl_s.saturating_sub(elapsed))
    }

    fn start_agent(&mut self, ctx: &egui::Context) {
        if self.agent.is_running() {
            return;
        }
        let relay = match normalize_relay_url(&self.relay_input) {
            Ok(r) => r,
            Err(e) => {
                self.set_status(format!("启动失败：{e}"), Tone::Err);
                return;
            }
        };
        let name = {
            let n = self.name_input.trim();
            if n.is_empty() {
                "我的 Windows 电脑".to_string()
            } else {
                n.to_string()
            }
        };
        let resolved = resolve_agent_exe(&self.exe_override);
        if !resolved.is_file() {
            let msg = format!(
                "启动失败：找不到被控程序 {}。请将 {} 放到 rd-pc-client.exe 同目录，或在「被控程序路径」填写完整路径。",
                resolved.display(),
                agent_exe_name()
            );
            self.agent
                .push_log(format!("[client] {msg}"));
            self.set_status(msg, Tone::Err);
            return;
        }
        self.agent.exe = resolved;
        self.agent.exit_note = None;
        self.agent.last_relay = relay.clone();
        self.agent.last_name = name.clone();
        self.pair_code = None;
        self.code_received_at = None;
        let account_token = snapshot(&self.account).token_opt().map(str::to_string);
        match self.agent.start(&relay, &name, account_token.as_deref()) {
            Ok(()) => {
                self.was_running = true;
                self.set_status(
                    format!("已启动本机被控（独立进程）：{name} → {relay}"),
                    Tone::Ok,
                );
            }
            Err(e) => {
                self.set_status(format!("启动失败：{e}"), Tone::Err);
            }
        }
        ctx.request_repaint();
    }

    fn stop_agent(&mut self, ctx: &egui::Context) {
        let was_running = self.agent.is_running();
        self.agent.stop();
        self.pair_code = None;
        self.code_received_at = None;
        self.was_running = false;
        if was_running {
            self.set_status("已停止本机被控", Tone::Info);
        }
        ctx.request_repaint();
    }

    fn start_gen_code(&mut self, ctx: &egui::Context) {
        if self.pair_busy {
            return;
        }
        self.pair_busy = true;
        self.set_status("正在向中继申请配对码…", Tone::Info);
        let dir = self.host_data_dir.clone();
        let tx = self.code_tx.clone();
        thread::spawn(move || {
            let result = generate_pair_code(&dir);
            let _ = tx.send(result);
        });
        ctx.request_repaint();
    }

    pub fn ui(&mut self, ctx: &egui::Context) {
        self.poll(ctx);
        self.account_panel.poll(ctx, &self.account);

        let side = egui::SidePanel::left("host_side_panel")
            .resizable(false)
            .exact_width(410.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .inner_margin(egui::Margin::same(14)),
            );
        side.show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    theme::heading(ui, "本机被控");
                    ui.label(
                        RichText::new(
                            "把本机共享给另一台电脑控制。被控运行在独立的 rd-pc-agent.exe 进程中：客户端只负责启动/停止并展示日志，屏幕采集、输入注入与中继连接都由该进程完成；随客户端启动的被控进程会在客户端退出时自动结束。",
                        )
                        .color(theme::MUTED)
                        .size(13.0),
                    );
                    ui.add_space(4.0);
                    {
                        let relay = normalize_relay_url(&self.relay_input)
                            .unwrap_or_else(|_| DEFAULT_RELAY.to_string());
                        self.account_panel.show(ui, ctx, &relay, &self.account);
                    }
                    ui.add_space(10.0);
                    if snapshot(&self.account).is_logged_in() {
                        self.render_process_card(ui, ctx);
                        ui.add_space(10.0);
                        self.render_pair_card(ui, ctx);
                        ui.add_space(8.0);
                    } else {
                        ui.label(
                            RichText::new(
                                "登录账号后即可启动本机被控、生成配对码；注册与登录都在应用内完成。",
                            )
                            .color(theme::MUTED)
                            .size(12.5),
                        );
                        ui.add_space(8.0);
                    }
                    ui.label(
                        RichText::new(format!(
                            "被控端数据目录：{}（config.json、token.dpapi）",
                            self.host_data_dir.display()
                        ))
                        .color(theme::MUTED)
                        .size(11.5),
                    );
                });
        });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(ctx, |ui| {
                self.render_logs(ui);
            });
    }

    fn render_process_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let running = self.agent.is_running();
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                theme::heading(ui, "被控进程");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if running {
                        theme::badge(ui, "运行中", theme::SUCCESS, theme::OK_BG);
                    } else {
                        theme::badge(ui, "未运行", theme::MUTED, theme::CARD_HI);
                    }
                });
            });

            theme::caption(ui, "中继地址");
            ui.add(
                egui::TextEdit::singleline(&mut self.relay_input)
                    .hint_text(DEFAULT_RELAY)
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(4.0);
            theme::caption(ui, "本机设备名称（显示在控制端主机列表中）");
            ui.add(
                egui::TextEdit::singleline(&mut self.name_input)
                    .hint_text("我的 Windows 电脑")
                    .desired_width(f32::INFINITY)
                    .char_limit(48),
            );
            ui.add_space(4.0);
            theme::caption(ui, "被控程序路径（留空 = 与 rd-pc-client.exe 同目录的 rd-pc-agent.exe）");
            ui.add(
                egui::TextEdit::singleline(&mut self.exe_override)
                    .hint_text(agent_exe_name())
                    .desired_width(f32::INFINITY),
            );

            let resolved = resolve_agent_exe(&self.exe_override);
            let exists = resolved.is_file();
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("将使用：").color(theme::MUTED).size(11.5));
                ui.label(
                    RichText::new(resolved.display().to_string())
                        .color(if exists { theme::TEXT } else { theme::DANGER })
                        .size(11.5)
                        .monospace(),
                );
                if exists {
                    theme::badge(ui, "已找到", theme::SUCCESS, theme::OK_BG);
                } else {
                    theme::badge(ui, "未找到", theme::DANGER, theme::ERR_BG);
                }
            });
            if !exists {
                ui.label(
                    RichText::new(format!(
                        "未找到 {}。请把 rd-pc-agent.exe 复制到 rd-pc-client.exe 所在目录，或在上方填写它的完整路径。",
                        agent_exe_name()
                    ))
                    .color(theme::WARNING)
                    .size(12.0),
                );
            }

            ui.add_space(2.0);
            let mut do_start = false;
            let mut do_stop = false;
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!running, theme::primary_button("启动本机被控"))
                    .clicked()
                {
                    do_start = true;
                }
                if ui
                    .add_enabled(running, theme::danger_button("停止"))
                    .clicked()
                {
                    do_stop = true;
                }
                if running {
                    ui.spinner();
                    if let Some(t) = self.agent.started_at {
                        ui.label(
                            RichText::new(format!("已运行 {}", fmt_uptime(t.elapsed())))
                                .color(theme::MUTED)
                                .size(12.0),
                        );
                    }
                }
            });
            if do_start {
                self.start_agent(ctx);
            }
            if do_stop {
                self.stop_agent(ctx);
            }
            if let Some(st) = self.status.clone() {
                ui.add_space(2.0);
                render_status_box(ui, &st);
            }
        });
    }

    fn render_pair_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::heading(ui, "配对码");
            ui.label(
                RichText::new(
                    "在另一台电脑的「远程控制」页输入下面的 6 位配对码，即可控制本机。配对码一次性使用，过期后请重新生成。",
                )
                .color(theme::MUTED)
                .size(12.5),
            );
            ui.add_space(2.0);
            let mut do_gen = false;
            ui.horizontal(|ui| {
                let can = !self.pair_busy;
                if ui
                    .add_enabled(can, theme::primary_button("生成配对码"))
                    .clicked()
                {
                    do_gen = true;
                }
                if self.pair_busy {
                    ui.spinner();
                    ui.label(RichText::new("正在向中继申请…").color(theme::MUTED).size(13.0));
                }
            });
            if do_gen {
                self.start_gen_code(ctx);
            }

            if let Some(pc) = self.pair_code.clone() {
                let remaining = self.pair_code_remaining().unwrap_or(0);
                ui.add_space(4.0);
                let display = format_code_display(&pc.code);
                let active = remaining > 0;
                let border = if active {
                    theme::ACCENT
                } else {
                    theme::BORDER
                };
                egui::Frame::new()
                    .fill(theme::CARD_HI)
                    .stroke(Stroke::new(1.0_f32, border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new(&display)
                                    .color(if active { theme::TEXT } else { theme::MUTED })
                                    .size(38.0)
                                    .strong()
                                    .monospace(),
                            );
                            if active {
                                ui.label(
                                    RichText::new(format!(
                                        "剩余 {:02}:{:02} 内有效 · 一次性使用",
                                        remaining / 60,
                                        remaining % 60
                                    ))
                                    .color(theme::SUCCESS)
                                    .size(12.5),
                                );
                            } else {
                                ui.label(
                                    RichText::new("已过期，请重新生成")
                                        .color(theme::WARNING)
                                        .size(12.5),
                                );
                            }
                        });
                    });
            }
            ui.label(
                RichText::new(
                    "提示：主机需先成功注册到中继；若提示「尚未注册」，请先点击「启动本机被控」并等待右侧日志显示注册成功。",
                )
                .color(theme::MUTED)
                .size(11.5),
            );
        });
    }

    fn render_logs(&mut self, ui: &mut egui::Ui) {
        let running = self.agent.is_running();
        ui.horizontal(|ui| {
            theme::heading(ui, "运行日志");
            if running {
                theme::badge(ui, "被控进程运行中", theme::SUCCESS, theme::OK_BG);
            } else {
                theme::badge(ui, "被控进程未运行", theme::MUTED, theme::CARD_HI);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.checkbox(&mut self.auto_scroll, "自动滚动到最新");
            });
        });
        ui.label(
            RichText::new(format!(
                "进程：{}　启动参数：run --relay {} --name {} --data-dir {}（最多保留最近 {} 行）",
                self.agent.exe.display(),
                self.relay_input.trim(),
                self.name_input.trim(),
                self.host_data_dir.display(),
                LOG_CAP
            ))
            .color(theme::MUTED)
            .size(11.5),
        );
        ui.add_space(4.0);
        egui::Frame::new()
            .fill(Color32::from_rgb(0x07, 0x0B, 0x10))
            .stroke(Stroke::new(1.0_f32, theme::BORDER))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                let logs = self.agent.log_tail();
                if logs.is_empty() {
                    ui.label(
                        RichText::new(
                            "暂无日志。点击左侧「启动本机被控」后，被控进程的输出会显示在这里。",
                        )
                        .color(theme::MUTED)
                        .size(13.0),
                    );
                } else {
                    egui::ScrollArea::vertical()
                        .stick_to_bottom(self.auto_scroll)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            for line in &logs {
                                let lower = line.to_ascii_lowercase();
                                let color = if lower.contains("error")
                                    || line.contains("失败")
                                    || line.contains("拒绝")
                                {
                                    Color32::from_rgb(0xF2, 0x8B, 0x8B)
                                } else if lower.contains("warn") {
                                    Color32::from_rgb(0xF2, 0xC0, 0x7A)
                                } else if line.contains("[client]") {
                                    theme::MUTED
                                } else {
                                    Color32::from_rgb(0xC9, 0xD4, 0xE0)
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(line).color(color).monospace().size(12.0),
                                    )
                                    .wrap(),
                                );
                            }
                        });
                }
            });
    }
}

fn format_code_display(code: &str) -> String {
    if code.len() == 6 && code.is_ascii() {
        format!("{} {}", &code[..3], &code[3..])
    } else {
        code.to_string()
    }
}

fn fmt_uptime(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s} 秒")
    } else if s < 3600 {
        format!("{} 分 {} 秒", s / 60, s % 60)
    } else {
        format!("{} 时 {} 分", s / 3600, (s % 3600) / 60)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_and_uptime_format() {
        assert_eq!(format_code_display("123456"), "123 456");
        assert_eq!(format_code_display("12345"), "12345");
        assert_eq!(fmt_uptime(Duration::from_secs(5)), "5 秒");
        assert_eq!(fmt_uptime(Duration::from_secs(65)), "1 分 5 秒");
        assert_eq!(fmt_uptime(Duration::from_secs(3725)), "1 时 2 分");
    }

    #[test]
    fn negative_remaining_is_zero() {
        let dir = std::env::temp_dir().join("rd-pc-client-test-hostview");
        let account = crate::account::load_slot(&dir);
        let mut view = HostView::new(dir, account);
        assert!(view.pair_code_remaining().is_none());
        view.pair_code = Some(PairingCode {
            code: "123456".to_string(),
            expires_at: 0,
            ttl_s: 300,
        });
        view.code_received_at = Some(Instant::now() - Duration::from_secs(1000));
        assert_eq!(view.pair_code_remaining(), Some(0));
    }
}
