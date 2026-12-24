//! 「本机被控」页：在应用进程内启动/停止被控服务（`session::run_host`），
//! 查看日志与生成配对码。不需要额外的 `rd-pc-agent.exe` 子进程。

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, RichText, Stroke};
use rd_pc_agent::client_local::normalize_relay_url;
use rd_pc_agent::rest::PairingCode;

use crate::account::{snapshot, AccountPanel, AccountSlot};
use crate::host_child::{generate_pair_code, host_data_dir, HostRunState, InProcHost};
use crate::theme;

const DEFAULT_RELAY: &str = "https://relay.683868.xyz";

/// Number of recent log lines shown in the host log view (mirrors logger::RING_CAP).
const LOG_CAP: usize = rd_pc_agent::logger::RING_CAP;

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
    relay_input: String,
    name_input: String,
    host: InProcHost,
    was_active: bool,
    started_at: Option<Instant>,
    status: Option<StatusMsg>,

    pair_code: Option<PairingCode>,
    code_received_at: Option<Instant>,
    pair_busy: bool,
    /// User clicked 「生成配对码」 while the host was stopped: start the host
    /// first and request the code as soon as it is running/registered.
    pending_pair: bool,
    code_tx: Sender<Result<PairingCode, String>>,
    code_rx: Receiver<Result<PairingCode, String>>,

    auto_scroll: bool,
}

impl HostView {
    pub fn new(client_data_dir: PathBuf, account: AccountSlot) -> Self {
        let host_dir = host_data_dir(&client_data_dir);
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
            relay_input: default_relay,
            name_input: default_name,
            host: InProcHost::new(host_dir),
            was_active: false,
            started_at: None,
            status: None,
            pair_code: None,
            code_received_at: None,
            pair_busy: false,
            pending_pair: false,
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
        let st = self.host.poll_state();
        let active = st.is_active();
        if self.was_active && !active {
            let note = st
                .error()
                .map(str::to_string)
                .unwrap_or_else(|| "被控服务已停止".to_string());
            let tone = if st.error().is_some() {
                Tone::Err
            } else {
                Tone::Warn
            };
            self.set_status(format!("本机被控已退出：{note}（详见右侧日志）"), tone);
            self.pair_code = None;
            self.code_received_at = None;
        }
        if !self.was_active && active {
            self.started_at = Some(Instant::now());
        }
        if !active {
            self.started_at = None;
        }
        self.was_active = active;

        if self.pending_pair {
            if matches!(st, HostRunState::Running { .. }) {
                self.pending_pair = false;
                self.begin_pair_request(ctx);
            } else if let HostRunState::Failed(e) = &st {
                self.pending_pair = false;
                self.set_status(format!("启动本机被控失败：{e}"), Tone::Err);
            }
        }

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
        if got_code || active || self.pair_busy {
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

    fn start_host(&mut self, ctx: &egui::Context) {
        if self.host.is_active() {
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
        self.pair_code = None;
        self.code_received_at = None;
        let account_token = snapshot(&self.account).token_opt().map(str::to_string);
        match self.host.start(&relay, &name, account_token.as_deref()) {
            Ok(()) => {
                self.was_active = true;
                self.set_status(
                    format!("已启动本机被控（应用内后台运行）：{name} → {relay}"),
                    Tone::Ok,
                );
            }
            Err(e) => {
                self.set_status(format!("启动失败：{e}"), Tone::Err);
            }
        }
        ctx.request_repaint();
    }

    fn stop_host(&mut self, ctx: &egui::Context) {
        let was_active = self.host.is_active();
        self.host.stop();
        self.pair_code = None;
        self.code_received_at = None;
        if was_active {
            self.set_status("正在停止本机被控…", Tone::Info);
        }
        ctx.request_repaint();
    }

    fn start_gen_code(&mut self, ctx: &egui::Context) {
        if self.pair_busy {
            return;
        }
        if !self.host.is_active() {
            // One-click flow: bring the in-process host up (which registers the
            // device under the logged-in account when needed), then request the
            // pairing code once it reports Running.
            if !snapshot(&self.account).is_logged_in() {
                self.set_status("生成配对码失败：请先登录账号，再点击「生成配对码」", Tone::Err);
                return;
            }
            self.pending_pair = true;
            self.set_status("正在启动本机被控并申请配对码…", Tone::Info);
            self.start_host(ctx);
            if !self.host.is_active() {
                self.pending_pair = false;
            }
            return;
        }
        self.begin_pair_request(ctx);
    }

    fn begin_pair_request(&mut self, ctx: &egui::Context) {
        if self.pair_busy {
            return;
        }
        self.pair_busy = true;
        self.set_status("正在向中继申请配对码…", Tone::Info);
        let dir = self.host_data_dir.clone();
        let tx = self.code_tx.clone();
        let host = self.host.clone();
        thread::spawn(move || {
            // A revoked device token heals itself in the running host (it
            // re-registers under the account); retry briefly while that happens.
            let mut result = Err(String::new());
            for _ in 0..30 {
                match generate_pair_code(&dir) {
                    Ok(code) => {
                        result = Ok(code);
                        break;
                    }
                    Err(e) => {
                        let retry = e.contains("凭据已失效") && host.is_active();
                        result = Err(e);
                        if !retry {
                            break;
                        }
                        thread::sleep(Duration::from_millis(400));
                    }
                }
            }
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
                            "把本机共享给另一台电脑控制。被控服务直接运行在本应用内（无需额外程序）：屏幕采集、输入注入与中继连接都在后台线程完成；关闭本应用即停止被控。",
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
        let st = self.host.poll_state();
        let active = st.is_active();
        let label = st.label();
        let err = st.error().map(str::to_string);
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                theme::heading(ui, "被控服务");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if active {
                        theme::badge(ui, label, theme::SUCCESS, theme::OK_BG);
                    } else if err.is_some() {
                        theme::badge(ui, label, theme::DANGER, theme::ERR_BG);
                    } else {
                        theme::badge(ui, label, theme::MUTED, theme::CARD_HI);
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
            theme::caption(ui, "本机设备名称（显示在控制端设备列表中）");
            ui.add(
                egui::TextEdit::singleline(&mut self.name_input)
                    .hint_text("我的 Windows 电脑")
                    .desired_width(f32::INFINITY)
                    .char_limit(48),
            );

            if let Some(e) = &err {
                ui.add_space(2.0);
                ui.label(
                    RichText::new(format!("上次启动失败：{e}"))
                        .color(theme::DANGER)
                        .size(12.0),
                );
            }

            ui.add_space(2.0);
            let mut do_start = false;
            let mut do_stop = false;
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(st.can_start(), theme::primary_button("启动本机被控"))
                    .clicked()
                {
                    do_start = true;
                }
                if ui
                    .add_enabled(st.can_stop(), theme::danger_button("停止"))
                    .clicked()
                {
                    do_stop = true;
                }
                if active {
                    ui.spinner();
                    if let Some(t) = self.started_at {
                        ui.label(
                            RichText::new(format!("已运行 {}", fmt_uptime(t.elapsed())))
                                .color(theme::MUTED)
                                .size(12.0),
                        );
                    }
                }
            });
            if do_start {
                self.start_host(ctx);
            }
            if do_stop {
                self.stop_host(ctx);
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
                    "在另一台电脑的「远程控制」页输入下面的 6 位配对码，即可控制本机。配对码一次性使用，过期后请重新生成。若本机被控尚未启动，点「生成配对码」会自动启动它。",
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
                    "提示：本机设备凭据若已失效（例如在管理后台删除了设备），被控服务会用当前登录账号自动重新注册本机（新设备会出现在控制端设备列表中），稍等几秒后重新生成配对码即可。",
                )
                .color(theme::MUTED)
                .size(11.5),
            );
        });
    }

    fn render_logs(&mut self, ui: &mut egui::Ui) {
        let active = self.host.is_active();
        ui.horizontal(|ui| {
            theme::heading(ui, "运行日志");
            if active {
                theme::badge(ui, "被控服务运行中", theme::SUCCESS, theme::OK_BG);
            } else {
                theme::badge(ui, "被控服务未运行", theme::MUTED, theme::CARD_HI);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.checkbox(&mut self.auto_scroll, "自动滚动到最新");
            });
        });
        ui.label(
            RichText::new(format!(
                "被控服务在应用内后台运行　中继：{}　设备名：{}　数据目录：{}（最多保留最近 {} 行）",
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
                let logs = rd_pc_agent::logger::recent_lines();
                if logs.is_empty() {
                    ui.label(
                        RichText::new(
                            "暂无日志。点击左侧「启动本机被控」后，被控服务的输出会显示在这里。",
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
