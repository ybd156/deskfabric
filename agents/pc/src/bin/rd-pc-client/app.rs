//! 应用外壳：顶部品牌/页签栏 + 两个顶层页面（远程控制 / 本机被控）。

use std::path::PathBuf;

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke};

use crate::account::load_slot;
use crate::controller::Controller;
use crate::host_view::HostView;
use crate::theme;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Controller,
    Host,
}

pub struct ClientApp {
    tab: Tab,
    data_dir: PathBuf,
    controller: Controller,
    host: HostView,
}

impl ClientApp {
    pub fn new(cc: &eframe::CreationContext<'_>, data_dir: PathBuf) -> Self {
        // 字体尺寸以 point 为单位，egui 会按显示器 scale factor 自动缩放，无需手工设置 ppp。
        theme::install(&cc.egui_ctx, cc.egui_ctx.pixels_per_point());

        let account = load_slot(&data_dir);
        let mut controller = Controller::new(data_dir.clone(), account.clone());
        let host = HostView::new(data_dir.clone(), account);
        controller.bootstrap(&cc.egui_ctx);
        Self {
            tab: Tab::Controller,
            data_dir,
            controller,
            host,
        }
    }

    fn top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("app_top_bar")
            .exact_height(58.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .inner_margin(Margin::symmetric(16, 8))
                    .stroke(Stroke::new(1.0_f32, theme::BORDER)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(
                        RichText::new("DeskFabric")
                            .color(theme::TEXT)
                            .size(20.0)
                            .strong(),
                    );
                    ui.label(
                        RichText::new("远程桌面")
                            .color(theme::ACCENT)
                            .size(20.0)
                            .strong(),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Windows 原生客户端")
                            .color(theme::MUTED)
                            .size(12.0),
                    );
                    ui.add_space(26.0);

                    for (tab, label) in [
                        (Tab::Controller, "远程控制"),
                        (Tab::Host, "本机被控"),
                    ] {
                        let selected = self.tab == tab;
                        let button = egui::Button::new(
                            RichText::new(label)
                                .size(15.0)
                                .color(if selected {
                                    Color32::WHITE
                                } else {
                                    theme::MUTED
                                })
                                .strong(),
                        )
                        .fill(if selected {
                            theme::ACCENT
                        } else {
                            theme::CARD
                        })
                        .stroke(Stroke::new(
                            1.0_f32,
                            if selected {
                                theme::ACCENT
                            } else {
                                theme::BORDER
                            },
                        ))
                        .corner_radius(CornerRadius::same(8))
                        .min_size(egui::vec2(118.0, 34.0));
                        if ui.add(button).clicked() && !selected {
                            self.tab = tab;
                            ctx.request_repaint();
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("数据目录：{}", self.data_dir.display()))
                                    .color(theme::MUTED)
                                    .size(11.5),
                            )
                            .truncate(),
                        );
                    });
                });
            });
    }
}

impl eframe::App for ClientApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.top_bar(ctx);
        match self.tab {
            Tab::Controller => self.controller.ui(ctx),
            Tab::Host => self.host.ui(ctx),
        }
    }
}
