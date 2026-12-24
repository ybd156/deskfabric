//! 中继账号面板：「远程控制」与「本机被控」两页共用的登录 / 注册 / 退出登录 UI。
//!
//! 账号令牌（`rdu_...`）保存在 `<data-dir>/client/controller.json` 的
//! `account_token` / `account_username` 字段里，与控制器身份同文件；两个页面通过
//! 同一个 [`AccountSlot`] 共享内存状态，登录后立即对配对与主机注册生效。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke};
use rd_pc_agent::client_local::{default_profile_path, load_profile, save_profile, ClientProfile};
use rd_pc_agent::rest::{AccountSession, RestClient};

use crate::theme;

/// In-memory account session shared by both pages.
#[derive(Clone, Default, PartialEq)]
pub struct AccountState {
    pub token: String,
    pub username: String,
}

impl AccountState {
    pub fn is_logged_in(&self) -> bool {
        !self.token.is_empty()
    }

    /// Bearer token for host registration / pairing claims, or `None` when
    /// logged out (relays with accounts disabled still accept anonymous hosts).
    pub fn token_opt(&self) -> Option<&str> {
        if self.token.is_empty() {
            None
        } else {
            Some(self.token.as_str())
        }
    }
}

pub type AccountSlot = Arc<Mutex<AccountState>>;

/// Load the stored account session from the shared controller profile.
pub fn load_slot(data_dir: &Path) -> AccountSlot {
    let path = default_profile_path(data_dir);
    let state = load_profile(&path)
        .ok()
        .flatten()
        .map(|p| AccountState {
            token: p.account_token,
            username: p.account_username,
        })
        .unwrap_or_default();
    Arc::new(Mutex::new(state))
}

pub fn snapshot(slot: &AccountSlot) -> AccountState {
    slot.lock().map(|g| g.clone()).unwrap_or_default()
}

/// Persist account fields into the shared controller profile, merging with the
/// controller identity already on disk so pairing data is never clobbered.
pub fn persist(data_dir: &Path, state: &AccountState) -> Result<(), String> {
    let path = default_profile_path(data_dir);
    let mut profile = load_profile(&path)?.unwrap_or_else(ClientProfile::default);
    profile.account_token = state.token.clone();
    profile.account_username = state.username.clone();
    save_profile(&path, &profile)
}

/// Update the in-memory slot and write it to disk.
pub fn set_account(slot: &AccountSlot, data_dir: &Path, state: AccountState) -> Result<(), String> {
    if let Ok(mut guard) = slot.lock() {
        *guard = state.clone();
    }
    persist(data_dir, &state)
}

/// Drop the account session from memory and disk.
pub fn clear_account(slot: &AccountSlot, data_dir: &Path) {
    let empty = AccountState::default();
    if let Ok(mut guard) = slot.lock() {
        *guard = empty.clone();
    }
    let _ = persist(data_dir, &empty);
}

enum Msg {
    Auth {
        register_mode: bool,
        result: Result<AccountSession, String>,
    },
}

pub struct AccountPanel {
    data_dir: PathBuf,
    username: String,
    password: String,
    signup_code: String,
    register_mode: bool,
    busy: bool,
    error: Option<String>,
    notice: Option<String>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

impl AccountPanel {
    pub fn new(data_dir: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            data_dir,
            username: String::new(),
            password: String::new(),
            signup_code: String::new(),
            register_mode: false,
            busy: false,
            error: None,
            notice: None,
            tx,
            rx,
        }
    }

    /// Apply finished background requests. Call once per frame before drawing.
    pub fn poll(&mut self, ctx: &egui::Context, slot: &AccountSlot) {
        let mut any = false;
        while let Ok(msg) = self.rx.try_recv() {
            any = true;
            match msg {
                Msg::Auth {
                    register_mode,
                    result,
                } => {
                    self.busy = false;
                    match result {
                        Ok(session) => {
                            self.error = None;
                            self.notice = Some(format!("已登录账号：{}", session.username));
                            self.password.clear();
                            self.signup_code.clear();
                            let state = AccountState {
                                token: session.user_token.clone(),
                                username: session.username.clone(),
                            };
                            if let Err(e) = set_account(slot, &self.data_dir, state) {
                                self.error = Some(format!("登录成功但保存账号令牌失败：{e}"));
                            }
                        }
                        Err(e) => {
                            self.error = Some(if register_mode {
                                format!("注册失败：{e}")
                            } else {
                                format!("登录失败：{e}")
                            });
                        }
                    }
                }
            }
        }
        if any {
            ctx.request_repaint();
        }
    }

    fn submit(&mut self, ctx: &egui::Context, relay: &str) {
        if self.busy {
            return;
        }
        let username = self.username.trim().to_string();
        let password = self.password.clone();
        if username.is_empty() || password.is_empty() {
            self.error = Some("请输入账号和密码".to_string());
            return;
        }
        let register_mode = self.register_mode;
        let signup_code = self.signup_code.trim().to_string();
        let relay = relay.to_string();
        self.busy = true;
        self.error = None;
        self.notice = None;
        let tx = self.tx.clone();
        thread::spawn(move || {
            let client = RestClient::new(&relay);
            let result = if register_mode {
                client
                    .account_register(
                        &username,
                        &password,
                        if signup_code.is_empty() {
                            None
                        } else {
                            Some(signup_code.as_str())
                        },
                    )
                    .map_err(|e| e.to_string())
            } else {
                client
                    .account_login(&username, &password)
                    .map_err(|e| e.to_string())
            };
            let _ = tx.send(Msg::Auth {
                register_mode,
                result,
            });
        });
        ctx.request_repaint();
    }

    /// Full-window login / register screen. Drawn only while logged out; it
    /// contains nothing from the logged-in workspace.
    pub fn ui_login(&mut self, ctx: &egui::Context, relay: &str, slot: &AccountSlot) {
        self.poll(ctx, slot);
        if snapshot(slot).is_logged_in() {
            return;
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .inner_margin(Margin::symmetric(24, 24)),
            )
            .show(ctx, |ui| {
                let avail_h = ui.available_height();
                ui.vertical_centered(|ui| {
                    ui.add_space((avail_h * 0.10).max(12.0));
                    ui.horizontal(|ui| {
                        ui.add_space((ui.available_width() - 220.0).max(0.0) / 2.0);
                        ui.label(
                            RichText::new("DeskFabric")
                                .color(theme::TEXT)
                                .size(26.0)
                                .strong(),
                        );
                        ui.label(
                            RichText::new("远程桌面")
                                .color(theme::ACCENT)
                                .size(26.0)
                                .strong(),
                        );
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Windows 客户端 · 登录后管理你的设备与远程会话")
                            .color(theme::MUTED)
                            .size(13.0),
                    );
                    ui.add_space(22.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(430.0, 0.0),
                        Layout::top_down(Align::Center),
                        |ui| {
                            self.login_card(ui, ctx, relay);
                        },
                    );
                });
            });
    }

    fn login_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, relay: &str) {
        let panel_frame = egui::Frame::new()
            .fill(theme::PANEL)
            .stroke(Stroke::new(1.0_f32, theme::BORDER))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(24));
        panel_frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Segmented login / register switch.
            ui.horizontal(|ui| {
                let tab = |ui: &mut egui::Ui, selected: bool, text: &str| -> bool {
                    let btn = egui::Button::new(
                        RichText::new(text)
                            .size(14.0)
                            .strong()
                            .color(if selected {
                                Color32::WHITE
                            } else {
                                theme::MUTED
                            }),
                    )
                    .fill(if selected { theme::ACCENT } else { theme::CARD })
                    .stroke(Stroke::new(
                        1.0_f32,
                        if selected {
                            theme::ACCENT
                        } else {
                            theme::BORDER
                        },
                    ))
                    .corner_radius(CornerRadius::same(8))
                    .min_size(egui::vec2(116.0, 32.0));
                    ui.add(btn).clicked()
                };
                if tab(ui, !self.register_mode, "登录") && self.register_mode {
                    self.register_mode = false;
                    self.error = None;
                }
                if tab(ui, self.register_mode, "注册") && !self.register_mode {
                    self.register_mode = true;
                    self.error = None;
                }
            });
            ui.add_space(12.0);
            theme::caption(ui, "账号");
            ui.add(
                egui::TextEdit::singleline(&mut self.username)
                    .hint_text("3–32 位小写字母 / 数字 / . _ -")
                    .desired_width(f32::INFINITY)
                    .margin(Margin::symmetric(10, 9)),
            );
            ui.add_space(8.0);
            theme::caption(ui, "密码");
            let pw_resp = ui.add(
                egui::TextEdit::singleline(&mut self.password)
                    .password(true)
                    .hint_text("至少 8 位")
                    .desired_width(f32::INFINITY)
                    .margin(Margin::symmetric(10, 9)),
            );
            let enter = pw_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if self.register_mode {
                ui.add_space(8.0);
                theme::caption(ui, "邀请码（可选）");
                ui.add(
                    egui::TextEdit::singleline(&mut self.signup_code)
                        .hint_text("中继开启注册码时填写")
                        .desired_width(f32::INFINITY)
                        .margin(Margin::symmetric(10, 9)),
                );
            }
            ui.add_space(14.0);
            let label = if self.register_mode {
                "注册并登录"
            } else {
                "登录"
            };
            let can = !self.busy
                && !self.username.trim().is_empty()
                && !self.password.is_empty();
            let mut go = false;
            let btn = theme::primary_button(label).min_size(egui::vec2(ui.available_width(), 40.0));
            if ui.add_enabled(can, btn).clicked() || (enter && can) {
                go = true;
            }
            if self.busy {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("请求中…").color(theme::MUTED).size(13.0));
                });
            }
            if let Some(err) = self.error.clone() {
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(theme::ERR_BG)
                    .stroke(Stroke::new(1.0_f32, theme::DANGER.gamma_multiply(0.5)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(err).color(theme::DANGER).size(12.5));
                    });
            }
            if let Some(msg) = self.notice.clone() {
                ui.add_space(6.0);
                ui.label(RichText::new(msg).color(theme::SUCCESS).size(12.5));
            }
            ui.add_space(10.0);
            ui.label(
                RichText::new(format!("中继地址：{relay}"))
                    .color(theme::MUTED)
                    .size(11.5),
            );
            if go {
                self.submit(ctx, relay);
            }
        });
    }

    /// Compact logged-in account chip + logout button for the top bar.
    pub fn ui_account_bar(&mut self, ui: &mut egui::Ui, relay: &str, slot: &AccountSlot) {
        let state = snapshot(slot);
        if !state.is_logged_in() {
            return;
        }
        theme::badge(ui, "已登录", theme::SUCCESS, theme::OK_BG);
        ui.label(
            RichText::new(state.username.clone())
                .color(theme::TEXT)
                .size(13.5)
                .strong(),
        );
        if ui
            .add(
                egui::Button::new(RichText::new("退出登录").size(12.5))
                    .corner_radius(CornerRadius::same(7)),
            )
            .clicked()
        {
            let token = state.token.clone();
            let relay = relay.to_string();
            clear_account(slot, &self.data_dir);
            self.notice = Some("已退出登录".to_string());
            self.error = None;
            thread::spawn(move || {
                let client = RestClient::new(&relay);
                let _ = client.account_logout(&token);
            });
        }
    }

    /// Draw the account card (kept for embedding in custom layouts).
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        relay: &str,
        slot: &AccountSlot,
    ) {
        let state = snapshot(slot);
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            if state.is_logged_in() {
                ui.horizontal(|ui| {
                    theme::heading(ui, "账号");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(egui::Button::new(RichText::new("退出登录").size(12.5)))
                            .clicked()
                        {
                            let token = state.token.clone();
                            let relay = relay.to_string();
                            clear_account(slot, &self.data_dir);
                            self.notice = Some("已退出登录".to_string());
                            self.error = None;
                            thread::spawn(move || {
                                let client = RestClient::new(&relay);
                                let _ = client.account_logout(&token);
                            });
                        }
                    });
                });
                ui.horizontal_wrapped(|ui| {
                    theme::badge(ui, "已登录", theme::SUCCESS, theme::OK_BG);
                    ui.label(
                        RichText::new(state.username.clone())
                            .color(theme::TEXT)
                            .size(13.5)
                            .strong(),
                    );
                });
                if let Some(msg) = self.notice.clone() {
                    ui.label(RichText::new(msg).color(theme::SUCCESS).size(12.0));
                }
                return;
            }

            theme::heading(ui, "中继账号");
            ui.label(
                RichText::new(
                    "登录后，你的电脑、手机与电视都归属同一个账号；注册与登录都在应用内完成，无需另外安装任何软件。",
                )
                .color(theme::MUTED)
                .size(12.5),
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.selectable_label(!self.register_mode, "登录").clicked() {
                    self.register_mode = false;
                    self.error = None;
                }
                if ui.selectable_label(self.register_mode, "注册新账号").clicked() {
                    self.register_mode = true;
                    self.error = None;
                }
            });
            theme::caption(ui, "账号（3–32 位小写字母 / 数字 / . _ -）");
            ui.add(
                egui::TextEdit::singleline(&mut self.username)
                    .hint_text("例如 alice")
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(4.0);
            theme::caption(ui, "密码（至少 8 位）");
            ui.add(
                egui::TextEdit::singleline(&mut self.password)
                    .password(true)
                    .hint_text("请输入密码")
                    .desired_width(f32::INFINITY),
            );
            if self.register_mode {
                ui.add_space(4.0);
                theme::caption(ui, "邀请码（中继开启注册码时填写，可留空）");
                ui.add(
                    egui::TextEdit::singleline(&mut self.signup_code)
                        .hint_text("可留空")
                        .desired_width(f32::INFINITY),
                );
            }
            ui.add_space(6.0);
            let label = if self.register_mode { "注册并登录" } else { "登录" };
            let mut go = false;
            ui.horizontal(|ui| {
                let can = !self.busy
                    && !self.username.trim().is_empty()
                    && !self.password.is_empty();
                if ui.add_enabled(can, theme::primary_button(label)).clicked() {
                    go = true;
                }
                if self.busy {
                    ui.spinner();
                    ui.label(RichText::new("请求中…").color(theme::MUTED).size(13.0));
                }
            });
            ui.label(
                RichText::new(format!("中继：{relay}"))
                    .color(theme::MUTED)
                    .size(11.5),
            );
            if let Some(err) = self.error.clone() {
                ui.label(RichText::new(err).color(theme::DANGER).size(12.5));
            }
            if let Some(msg) = self.notice.clone() {
                ui.label(RichText::new(msg).color(theme::SUCCESS).size(12.5));
            }
            if go {
                self.submit(ctx, relay);
            }
        });
    }
}
