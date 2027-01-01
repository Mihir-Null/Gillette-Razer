#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! GilletteCtl Desktop GUI — modernized dark control panel inspired by
//! OpenBlade (WinUI 3), G-Helper, and Lenovo Legion Toolkit.

use core_engine::config::{config_path, status_json_path, AppMode, GilletteCtlConfig};
use core_engine::ipc::{send_ipc, DaemonStatus, IpcRequest, IpcResponse};
use eframe::egui::{self, Align, Color32, FontId, Layout, Margin, RichText, Rounding, Sense, Stroke, Vec2};
use egui_plot::{Line, Plot, PlotPoints, Points};
use razer_hid::blade18::KeyboardEffect;
use razer_hid::cooling_pad::PadRgbEffect;
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use win_platform::dgpu::{is_protected_system_gpu_process, open_windows_graphics_settings};

// Modern Obsidian / Razer Emerald palette
const BG_CANVAS: Color32 = Color32::from_rgb(14, 16, 19);
const BG_SIDEBAR: Color32 = Color32::from_rgb(18, 21, 26);
const BG_CARD: Color32 = Color32::from_rgb(24, 28, 34);
const BG_CARD_ALT: Color32 = Color32::from_rgb(30, 35, 43);
const BG_CARD_ACTIVE: Color32 = Color32::from_rgb(19, 40, 23);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(42, 48, 58);
const BORDER_HOVER: Color32 = Color32::from_rgb(66, 76, 92);

const ACCENT: Color32 = Color32::from_rgb(68, 214, 44);
const ACCENT_DIM: Color32 = Color32::from_rgb(38, 128, 28);
const ACCENT_CYAN: Color32 = Color32::from_rgb(56, 189, 248);
const ACCENT_AMBER: Color32 = Color32::from_rgb(245, 166, 35);
const ACCENT_RED: Color32 = Color32::from_rgb(255, 92, 92);

const TEXT_PRIMARY: Color32 = Color32::from_rgb(236, 240, 246);
const TEXT_MUTED: Color32 = Color32::from_rgb(142, 152, 166);
const TEXT_DIM: Color32 = Color32::from_rgb(100, 110, 124);

#[derive(PartialEq, Eq, Clone, Copy)]
enum Tab {
    Overview,
    Thermals,
    PowerBattery,
    Lighting,
    Automation,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum CurveProfile {
    Work,
    Gaming,
}

struct GilletteCtlApp {
    tab: Tab,
    curve_profile: CurveProfile,
    port: u16,
    status: Option<DaemonStatus>,
    config: GilletteCtlConfig,
    daemon_online: bool,
    last_poll: Instant,
    cpu_history: VecDeque<[f64; 2]>,
    gpu_history: VecDeque<[f64; 2]>,
    sample_idx: f64,
    pad_manual_slider: u16,
    blade_manual_slider: u16,
    kb_brightness_slider: u8,
    logo_toggle: bool,
    new_game_input: String,
    new_blocklist_input: String,
    show_all_gpu_procs: bool,
    toast: Option<(String, Color32, Instant)>,
    theme_applied: bool,
    brand_tex: Option<egui::TextureHandle>,
}

impl GilletteCtlApp {
    fn new() -> Self {
        let start_wake_inspector = std::env::args().any(|a| a == "--wake-inspector");
        let config = GilletteCtlConfig::load_or_create().unwrap_or_default();
        let port = config.ipc_port;
        let kb_brightness_slider = config.work.keyboard_brightness;
        let logo_toggle = config.work.logo_on;
        Self {
            tab: Tab::Overview,
            curve_profile: CurveProfile::Work,
            port,
            status: None,
            config,
            daemon_online: false,
            last_poll: Instant::now() - Duration::from_secs(5),
            cpu_history: VecDeque::with_capacity(180),
            gpu_history: VecDeque::with_capacity(180),
            sample_idx: 0.0,
            pad_manual_slider: 1500,
            blade_manual_slider: 3800,
            kb_brightness_slider,
            logo_toggle,
            new_game_input: String::new(),
            new_blocklist_input: String::new(),
            show_all_gpu_procs: start_wake_inspector,
            toast: None,
            theme_applied: false,
            brand_tex: None,
        }
    }

    fn ensure_brand_tex(&mut self, ctx: &egui::Context) {
        if self.brand_tex.is_some() {
            return;
        }
        let bytes = include_bytes!("../../../assets/icons/gui/logo-128.png");
        if let Ok(img) = image::load_from_memory(bytes) {
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            let color_img = egui::ColorImage::from_rgba_unmultiplied(
                [w as usize, h as usize],
                rgba.as_raw(),
            );
            self.brand_tex = Some(ctx.load_texture(
                "brand_logo",
                color_img,
                egui::TextureOptions::LINEAR,
            ));
        }
    }

    fn set_toast(&mut self, msg: impl Into<String>, color: Color32) {
        self.toast = Some((msg.into(), color, Instant::now()));
    }

    fn poll_daemon(&mut self) {
        match send_ipc(self.port, &IpcRequest::GetStatus) {
            Ok(IpcResponse::Status(st)) => {
                self.daemon_online = true;
                self.sample_idx += 1.0;
                if self.cpu_history.len() >= 180 {
                    self.cpu_history.pop_front();
                    self.gpu_history.pop_front();
                }
                self.cpu_history
                    .push_back([self.sample_idx, st.telemetry.cpu_temp_c as f64]);
                self.gpu_history
                    .push_back([self.sample_idx, st.telemetry.gpu.temp_c as f64]);
                self.status = Some(*st);
            }
            _ => {
                self.daemon_online = false;
            }
        }
    }

    fn send(&mut self, req: IpcRequest) {
        match send_ipc(self.port, &req) {
            Ok(IpcResponse::Status(st)) => {
                self.status = Some(*st);
                self.daemon_online = true;
            }
            Ok(IpcResponse::Ok(msg)) => {
                self.set_toast(msg, ACCENT);
            }
            Ok(IpcResponse::Error(e)) => {
                self.set_toast(format!("Error: {}", e), ACCENT_RED);
            }
            Err(e) => {
                self.daemon_online = false;
                self.set_toast(format!("Daemon offline: {}", e), ACCENT_AMBER);
            }
            _ => {}
        }
    }

    fn apply_theme(&mut self, ctx: &egui::Context) {
        if self.theme_applied {
            return;
        }
        let mut style = (*ctx.style()).clone();
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(12.0, 7.0);
        style.spacing.window_margin = Margin::same(16.0);
        style.spacing.slider_width = 220.0;

        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG_CANVAS;
        visuals.window_fill = BG_CARD;
        visuals.extreme_bg_color = Color32::from_rgb(10, 12, 15);
        visuals.override_text_color = Some(TEXT_PRIMARY);
        visuals.selection.bg_fill = ACCENT_DIM;
        visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);

        visuals.widgets.noninteractive.bg_fill = BG_CARD;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
        visuals.widgets.noninteractive.rounding = Rounding::same(6.0);

        visuals.widgets.inactive.bg_fill = BG_CARD_ALT;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
        visuals.widgets.inactive.rounding = Rounding::same(6.0);

        visuals.widgets.hovered.bg_fill = Color32::from_rgb(40, 47, 58);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BORDER_HOVER);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
        visuals.widgets.hovered.rounding = Rounding::same(6.0);

        visuals.widgets.active.bg_fill = ACCENT_DIM;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
        visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
        visuals.widgets.active.rounding = Rounding::same(6.0);

        style.visuals = visuals;
        ctx.set_style(style);
        self.theme_applied = true;
    }
}

// ---------- Reusable modern UI primitives ----------

fn card_frame(fill: Color32, border: Color32) -> egui::Frame {
    egui::Frame::none()
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, border))
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin::same(14.0))
}

fn pill_badge(ui: &mut egui::Ui, label: &str, fg: Color32, bg: Color32) {
    egui::Frame::none()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, fg.gamma_multiply(0.35)))
        .rounding(Rounding::same(12.0))
        .inner_margin(Margin::symmetric(8.0, 3.0))
        .show(ui, |ui| {
            ui.label(RichText::new(label).size(11.0).strong().color(fg));
        });
}

fn paint_dot(ui: &mut egui::Ui, color: Color32, radius: f32) {
    let size = Vec2::splat(radius * 2.0 + 2.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().circle_filled(rect.center(), radius, color);
}

fn metric_bar(ui: &mut egui::Ui, fraction: f32, color: Color32, height: f32) {
    let frac = fraction.clamp(0.0, 1.0);
    let desired = Vec2::new(ui.available_width().max(40.0), height);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    let radius = Rounding::same((height / 2.0).max(2.0));
    ui.painter()
        .rect_filled(rect, radius, Color32::from_rgb(36, 42, 52));
    if frac > 0.005 {
        let mut filled = rect;
        filled.set_width((rect.width() * frac).max(height));
        ui.painter().rect_filled(filled, radius, color);
    }
}

fn temp_color(temp_c: f32) -> Color32 {
    if temp_c >= 86.0 {
        ACCENT_RED
    } else if temp_c >= 75.0 {
        ACCENT_AMBER
    } else {
        ACCENT
    }
}

fn toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let desired_size = Vec2::new(38.0, 20.0);
    let (rect, mut response) = ui.allocate_exact_size(desired_size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let how_on = ui.ctx().animate_bool(response.id, *on);
    let bg = if *on {
        ACCENT_DIM
    } else {
        Color32::from_rgb(44, 50, 60)
    };
    let border = if *on { ACCENT } else { BORDER_HOVER };
    let radius = rect.height() / 2.0;
    ui.painter().rect(
        rect,
        Rounding::same(radius),
        bg,
        Stroke::new(1.0_f32, border),
    );
    let circle_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
    let center = egui::pos2(circle_x, rect.center().y);
    ui.painter().circle_filled(
        center,
        radius - 3.0,
        if *on { Color32::WHITE } else { TEXT_MUTED },
    );
    response
}

fn primary_button(ui: &mut egui::Ui, text: &str, min_size: Vec2) -> egui::Response {
    let btn = egui::Button::new(RichText::new(text).color(Color32::from_rgb(10, 18, 11)).strong())
        .fill(ACCENT)
        .stroke(Stroke::NONE)
        .rounding(Rounding::same(6.0))
        .min_size(min_size);
    ui.add(btn)
}

fn nav_item(ui: &mut egui::Ui, selected: bool, label: &str) -> bool {
    let desired = Vec2::new(ui.available_width(), 34.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    let bg = if selected {
        BG_CARD_ACTIVE
    } else if resp.hovered() {
        BG_CARD_ALT
    } else {
        Color32::TRANSPARENT
    };
    ui.painter()
        .rect_filled(rect, Rounding::same(7.0), bg);
    if selected {
        let bar = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 2.0, rect.top() + 8.0),
            egui::pos2(rect.left() + 5.5, rect.bottom() - 8.0),
        );
        ui.painter()
            .rect_filled(bar, Rounding::same(2.0), ACCENT);
    }
    let text_color = if selected {
        TEXT_PRIMARY
    } else if resp.hovered() {
        Color32::WHITE
    } else {
        TEXT_MUTED
    };
    ui.painter().text(
        egui::pos2(rect.left() + 14.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        FontId::proportional(13.5),
        text_color,
    );
    resp.clicked()
}

fn kv_row(ui: &mut egui::Ui, key: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(key).size(12.0).color(TEXT_MUTED));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(value).size(12.0).color(TEXT_PRIMARY).strong());
        });
    });
}

fn section_title(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.label(RichText::new(title).size(14.0).strong().color(TEXT_PRIMARY));
    if !subtitle.is_empty() {
        ui.label(RichText::new(subtitle).size(11.5).color(TEXT_MUTED));
    }
}

fn led_strip_preview(ui: &mut egui::Ui, effect: PadRgbEffect, rgb: [u8; 3], brightness: u8, temp_c: f32) {
    let desired = Vec2::new(ui.available_width(), 24.0);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    ui.painter()
        .rect_filled(rect, Rounding::same(6.0), Color32::from_rgb(12, 14, 18));
    ui.painter().rect_stroke(
        rect,
        Rounding::same(6.0),
        Stroke::new(1.0_f32, BORDER_SUBTLE),
    );
    let count = 18usize;
    let pad_x = 10.0;
    let step = (rect.width() - pad_x * 2.0) / count as f32;
    let scale = (brightness as f32 / 255.0).max(0.15);
    let lit = (((temp_c - 40.0) / 50.0).clamp(0.0, 1.0) * count as f32).round() as usize;

    for i in 0..count {
        let cx = rect.left() + pad_x + step * (i as f32 + 0.5);
        let cy = rect.center().y;
        let color = match effect {
            PadRgbEffect::Off => Color32::from_rgb(30, 34, 40),
            PadRgbEffect::Static | PadRgbEffect::Breathing => Color32::from_rgb(
                (rgb[0] as f32 * scale) as u8,
                (rgb[1] as f32 * scale) as u8,
                (rgb[2] as f32 * scale) as u8,
            ),
            PadRgbEffect::Spectrum | PadRgbEffect::Wave => {
                let h = i as f32 / count as f32;
                let r = ((h * 6.0 - 3.0).abs() - 1.0).clamp(0.0, 1.0);
                let g = (2.0 - (h * 6.0 - 2.0).abs()).clamp(0.0, 1.0);
                let b = (2.0 - (h * 6.0 - 4.0).abs()).clamp(0.0, 1.0);
                Color32::from_rgb(
                    (r * 255.0 * scale) as u8,
                    (g * 255.0 * scale) as u8,
                    (b * 255.0 * scale) as u8,
                )
            }
            PadRgbEffect::ThermalMeter => {
                if i < lit.max(1) {
                    let t = i as f32 / (count - 1) as f32;
                    Color32::from_rgb(
                        (t * 255.0 * scale) as u8,
                        ((1.0 - t) * 220.0 * scale) as u8,
                        (20.0 * scale) as u8,
                    )
                } else {
                    Color32::from_rgb(28, 32, 38)
                }
            }
        };
        ui.painter()
            .circle_filled(egui::pos2(cx, cy), (step * 0.28).clamp(3.0, 6.0), color);
    }
}

impl eframe::App for GilletteCtlApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.apply_theme(ctx);
        self.ensure_brand_tex(ctx);

        if self.last_poll.elapsed() >= Duration::from_millis(1200) {
            self.poll_daemon();
            self.last_poll = Instant::now();
        }
        ctx.request_repaint_after(Duration::from_millis(500));

        // Left Sidebar (WinUI 3 / OpenBlade style)
        egui::SidePanel::left("nav_rail")
            .resizable(false)
            .exact_width(208.0)
            .frame(
                egui::Frame::none()
                    .fill(BG_SIDEBAR)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(Margin::same(14.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(tex) = &self.brand_tex {
                        ui.add(
                            egui::Image::new(tex)
                                .fit_to_exact_size(Vec2::splat(34.0)),
                        );
                    } else {
                        let (bar_rect, _) = ui.allocate_exact_size(Vec2::new(4.0, 30.0), Sense::hover());
                        ui.painter().rect_filled(bar_rect, Rounding::same(2.0), ACCENT);
                    }
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(
                            RichText::new("GILLETTECTL")
                                .size(14.5)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new("Blade 18 · RC21-0230")
                                .size(10.5)
                                .color(TEXT_DIM),
                        );
                    });
                });

                ui.add_space(18.0);
                ui.label(RichText::new("CONTROL").size(10.0).color(TEXT_DIM).strong());
                ui.add_space(2.0);
                if nav_item(ui, self.tab == Tab::Overview, "Overview") {
                    self.tab = Tab::Overview;
                }
                if nav_item(ui, self.tab == Tab::Thermals, "Thermals & Fans") {
                    self.tab = Tab::Thermals;
                }
                if nav_item(ui, self.tab == Tab::PowerBattery, "Power & Battery") {
                    self.tab = Tab::PowerBattery;
                }
                if nav_item(ui, self.tab == Tab::Lighting, "Lighting (Chroma)") {
                    self.tab = Tab::Lighting;
                }
                if nav_item(ui, self.tab == Tab::Automation, "Automation") {
                    self.tab = Tab::Automation;
                }

                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    if let Some(st) = &self.status {
                        ui.label(
                            RichText::new(st.last_event.as_str())
                                .size(10.0)
                                .color(TEXT_DIM),
                        );
                    }
                    ui.add_space(4.0);
                    let failsafe_btn = egui::Button::new(
                        RichText::new("Restore Auto Fans").color(ACCENT_AMBER).strong(),
                    )
                    .fill(Color32::from_rgb(42, 34, 18))
                    .stroke(Stroke::new(1.0_f32, ACCENT_AMBER.gamma_multiply(0.55)))
                    .rounding(Rounding::same(7.0))
                    .min_size(Vec2::new(ui.available_width(), 32.0));
                    if ui.add(failsafe_btn).clicked() {
                        self.send(IpcRequest::RestoreAutoFans);
                    }

                    ui.add_space(8.0);
                    card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            paint_dot(ui, if self.daemon_online { ACCENT } else { ACCENT_RED }, 4.5);
                            ui.label(
                                RichText::new(if self.daemon_online {
                                    "Daemon Connected"
                                } else {
                                    "Daemon Offline"
                                })
                                .size(12.0)
                                .strong()
                                .color(if self.daemon_online { TEXT_PRIMARY } else { ACCENT_RED }),
                            );
                        });
                        if let Some(st) = &self.status {
                            ui.add_space(2.0);
                            ui.horizontal(|ui| {
                                paint_dot(ui, if st.blade_connected { ACCENT } else { ACCENT_RED }, 3.0);
                                ui.label(RichText::new("Blade 02A0").size(10.5).color(TEXT_MUTED));
                                ui.add_space(6.0);
                                paint_dot(ui, if st.pad_connected { ACCENT } else { ACCENT_RED }, 3.0);
                                ui.label(RichText::new("Pad 0F43").size(10.5).color(TEXT_MUTED));
                            });
                        }
                    });
                });
            });

        // Main content area
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(BG_CANVAS).inner_margin(Margin::same(20.0)))
            .show(ctx, |ui| {
                // Transient toast banner (auto-dismiss after 4s)
                if let Some((msg, color, at)) = self.toast.clone() {
                    if at.elapsed() < Duration::from_secs(4) {
                        card_frame(color.gamma_multiply(0.12), color.gamma_multiply(0.45)).show(
                            ui,
                            |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new(msg).color(color).size(12.0).strong());
                            },
                        );
                        ui.add_space(8.0);
                    } else {
                        self.toast = None;
                    }
                }

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.tab {
                        Tab::Overview => self.render_overview(ui),
                        Tab::Thermals => self.render_thermals(ui),
                        Tab::PowerBattery => self.render_power_battery(ui),
                        Tab::Lighting => self.render_lighting(ui),
                        Tab::Automation => self.render_automation(ui),
                    });
            });
    }
}

impl GilletteCtlApp {
    fn render_overview(&mut self, ui: &mut egui::Ui) {
        let active_mode = self
            .status
            .as_ref()
            .map(|s| s.active_mode)
            .unwrap_or(self.config.active_mode);

        // Header bar with live status pills
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new("System Overview").size(22.0).strong().color(TEXT_PRIMARY));
                ui.label(
                    RichText::new("Zero-driver EC, thermal curve, and power orchestration")
                        .size(12.0)
                        .color(TEXT_MUTED),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(st) = self.status.clone() {
                    let mut auto = st.auto_switch_enabled;
                    if toggle_switch(ui, &mut auto).changed() {
                        self.send(IpcRequest::SetAutoSwitch(auto));
                    }
                    ui.label(RichText::new("Auto-Switch").size(12.0).color(TEXT_MUTED));
                    ui.add_space(6.0);
                    pill_badge(
                        ui,
                        &format!("{}%", st.telemetry.battery_pct),
                        if st.telemetry.ac_online { ACCENT } else { ACCENT_AMBER },
                        if st.telemetry.ac_online {
                            Color32::from_rgb(19, 44, 24)
                        } else {
                            Color32::from_rgb(44, 34, 16)
                        },
                    );
                    pill_badge(
                        ui,
                        if st.telemetry.ac_online { "AC Online" } else { "Battery" },
                        if st.telemetry.ac_online { ACCENT_CYAN } else { ACCENT_AMBER },
                        Color32::from_rgb(20, 32, 42),
                    );
                }
            });
        });

        ui.add_space(14.0);

        // 3 Equal-Width Mode Cards (zero clipping!)
        ui.columns(3, |cols| {
            let cards = [
                (
                    AppMode::Mobile,
                    "Mobile",
                    "Battery & Quiet",
                    "60 Hz  |  Silent EC  |  Pad Off",
                    "Zero-wake D3 + UMD lock + EPP 80%",
                ),
                (
                    AppMode::Work,
                    "Work",
                    "Balanced & Fast",
                    "240 Hz  |  Quiet Pad  |  CPU High",
                    "Lifts 115W cap for snappy builds",
                ),
                (
                    AppMode::Gaming,
                    "Gaming",
                    "HyperBoost",
                    "240 Hz  |  Pad Max  |  175W TGP",
                    "Full GPU wattage & sealed-pad cooling",
                ),
            ];
            for (idx, (mode, title, tag, specs, note)) in cards.into_iter().enumerate() {
                let selected = active_mode == mode;
                let fill = if selected { BG_CARD_ACTIVE } else { BG_CARD };
                let border = if selected { ACCENT } else { BORDER_SUBTLE };
                card_frame(fill, border).show(&mut cols[idx], |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(title).size(16.0).strong().color(TEXT_PRIMARY));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if selected {
                                pill_badge(ui, "ACTIVE", ACCENT, Color32::from_rgb(16, 48, 22));
                            } else {
                                ui.label(RichText::new(tag).size(11.0).color(TEXT_DIM));
                            }
                        });
                    });
                    ui.add_space(4.0);
                    ui.label(RichText::new(specs).size(11.5).color(if selected { ACCENT } else { TEXT_MUTED }));
                    ui.label(RichText::new(note).size(11.0).color(TEXT_DIM));
                    ui.add_space(10.0);
                    if selected {
                        let btn = egui::Button::new(RichText::new("Active Profile").color(ACCENT).strong())
                            .fill(Color32::from_rgb(16, 46, 22))
                            .stroke(Stroke::new(1.0_f32, ACCENT.gamma_multiply(0.5)))
                            .rounding(Rounding::same(6.0))
                            .min_size(Vec2::new(ui.available_width(), 30.0));
                        ui.add(btn);
                    } else if primary_button(
                        ui,
                        &format!("Switch to {}", title),
                        Vec2::new(ui.available_width(), 30.0),
                    )
                    .clicked()
                    {
                        self.send(IpcRequest::SetMode {
                            mode,
                            lock_override: true,
                        });
                    }
                });
            }
        });

        ui.add_space(14.0);

        let Some(st) = self.status.clone() else {
            card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Waiting for gillettectl-daemon.exe").size(15.0).strong());
                ui.label(
                    RichText::new("Start the background daemon to stream live HID, fan, and NVML telemetry.")
                        .size(12.0)
                        .color(TEXT_MUTED),
                );
            });
            return;
        };

        // 3 KPI Telemetry Cards
        ui.columns(3, |cols| {
            // CPU Card
            let cpu_col = temp_color(st.telemetry.cpu_temp_c);
            card_frame(BG_CARD, BORDER_SUBTLE).show(&mut cols[0], |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("CPU").size(11.0).strong().color(TEXT_MUTED));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new("i9-13950HX").size(11.0).color(TEXT_DIM));
                    });
                });
                ui.label(
                    RichText::new(format!("{:.1} °C", st.telemetry.cpu_temp_c))
                        .size(26.0)
                        .strong()
                        .color(cpu_col),
                );
                metric_bar(ui, (st.telemetry.cpu_temp_c - 30.0) / 70.0, cpu_col, 6.0);
                ui.add_space(6.0);
                kv_row(ui, "Utilization", &format!("{:.1} %", st.telemetry.cpu_usage_pct));
                kv_row(ui, "Blade Fans", &format!("{} RPM", st.blade_fan_rpm));
                kv_row(
                    ui,
                    "Memory",
                    &format!("{:.1} / {:.0} GiB", st.telemetry.ram_used_gib, st.telemetry.ram_total_gib),
                );
            });

            // GPU Card (zero-wake D3 aware)
            let gpu = &st.telemetry.gpu;
            let gpu_col = if gpu.sleeping_d3 { ACCENT } else { temp_color(gpu.temp_c) };
            card_frame(BG_CARD, BORDER_SUBTLE).show(&mut cols[1], |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("GPU").size(11.0).strong().color(TEXT_MUTED));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if gpu.sleeping_d3 {
                            pill_badge(ui, "D3 SLEEP", ACCENT, Color32::from_rgb(16, 46, 22));
                        } else {
                            pill_badge(
                                ui,
                                &format!("P{}", gpu.pstate),
                                ACCENT_CYAN,
                                Color32::from_rgb(18, 36, 48),
                            );
                        }
                    });
                });
                if gpu.sleeping_d3 {
                    ui.label(RichText::new("0 W (RTD3)").size(24.0).strong().color(ACCENT));
                    metric_bar(ui, 0.0, ACCENT, 6.0);
                    ui.add_space(6.0);
                    kv_row(ui, "PnP State", "D3 (Asleep)");
                    kv_row(
                        ui,
                        "UMD Lock",
                        if st.umd_block_active {
                            "Active"
                        } else if st.umd_block_wanted {
                            "Armed (5s D3)"
                        } else if st.umd_block_helper_connected {
                            "Standby"
                        } else {
                            "Helper Off"
                        },
                    );
                } else {
                    ui.label(
                        RichText::new(format!("{:.1} °C", gpu.temp_c))
                            .size(26.0)
                            .strong()
                            .color(gpu_col),
                    );
                    metric_bar(ui, (gpu.temp_c - 30.0) / 60.0, gpu_col, 6.0);
                    ui.add_space(6.0);
                    kv_row(
                        ui,
                        "Power / Limit",
                        &format!("{:.0} W / {:.0} W", gpu.power_w, gpu.enforced_limit_w),
                    );
                    kv_row(
                        ui,
                        "VRAM",
                        &format!("{} / {} MiB", gpu.vram_used_mib, gpu.vram_total_mib),
                    );
                }
                if gpu.throttle.sw_thermal_slowdown || gpu.throttle.sw_power_cap {
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        if gpu.throttle.sw_thermal_slowdown {
                            pill_badge(ui, "SW THERMAL", ACCENT_RED, Color32::from_rgb(48, 20, 22));
                        }
                        if gpu.throttle.sw_power_cap {
                            pill_badge(ui, "POWER CAP", ACCENT_AMBER, Color32::from_rgb(46, 34, 16));
                        }
                    });
                } else {
                    kv_row(ui, "Throttling", "None");
                }
            });

            // Cooling Pad & Battery Card
            card_frame(BG_CARD, BORDER_SUBTLE).show(&mut cols[2], |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("COOLING PAD").size(11.0).strong().color(TEXT_MUTED));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        pill_badge(
                            ui,
                            if st.pad_connected { "OK" } else { "OFFLINE" },
                            if st.pad_connected { ACCENT } else { ACCENT_RED },
                            if st.pad_connected {
                                Color32::from_rgb(16, 46, 22)
                            } else {
                                Color32::from_rgb(48, 20, 22)
                            },
                        );
                    });
                });
                ui.label(
                    RichText::new(format!("{} RPM", st.pad_fan_rpm))
                        .size(26.0)
                        .strong()
                        .color(ACCENT_CYAN),
                );
                metric_bar(ui, st.pad_fan_rpm as f32 / 3200.0, ACCENT_CYAN, 6.0);
                ui.add_space(6.0);
                let batt = &st.telemetry.battery;
                let batt_summary = if batt.available && batt.discharging {
                    let est = batt
                        .est_runtime_mins
                        .map(|m| format!(" · ~{}h{}m", m / 60, m % 60))
                        .unwrap_or_default();
                    format!("{}% · -{:.1}W{}", st.telemetry.battery_pct, batt.rate_w, est)
                } else if batt.available && batt.charging {
                    format!("{}% · +{:.1}W", st.telemetry.battery_pct, batt.rate_w.abs())
                } else {
                    format!(
                        "{}% ({})",
                        st.telemetry.battery_pct,
                        if st.telemetry.ac_online { "AC" } else { "DC" }
                    )
                };
                kv_row(ui, "Battery", &batt_summary);
                if batt.available && batt.health_pct > 0.0 {
                    kv_row(
                        ui,
                        "Health / Cycles",
                        &format!("{:.0}% · {} cyc", batt.health_pct, batt.cycle_count),
                    );
                }
                kv_row(
                    ui,
                    "Battery Care",
                    &if st.one_time_full_charge {
                        "100% Top-Up".into()
                    } else if st.battery_care_enabled {
                        format!("{}% Limit", st.battery_care_limit)
                    } else {
                        "Disabled".into()
                    },
                );
                kv_row(
                    ui,
                    "Control Mode",
                    if st.manual_override_locked {
                        "Manual Lock"
                    } else {
                        "Auto-Switch"
                    },
                );
            });
        });

        ui.add_space(14.0);

        // Live Thermal Sparkline Card (fills dashboard cleanly with actionable telemetry)
        card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                section_title(ui, "Live Temperature Trend", "Rolling CPU & GPU history");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    pill_badge(ui, "GPU", ACCENT_AMBER, Color32::from_rgb(44, 34, 16));
                    pill_badge(ui, "CPU", ACCENT_CYAN, Color32::from_rgb(18, 34, 44));
                });
            });
            ui.add_space(4.0);
            Plot::new("overview_sparkline")
                .height(155.0)
                .allow_zoom(false)
                .allow_drag(false)
                .allow_scroll(false)
                .include_y(40.0)
                .include_y(95.0)
                .show_axes([false, true])
                .show(ui, |plot_ui| {
                    let cpu_pts: PlotPoints = self.cpu_history.iter().copied().collect();
                    let gpu_pts: PlotPoints = self.gpu_history.iter().copied().collect();
                    plot_ui.line(Line::new(cpu_pts).color(ACCENT_CYAN).width(2.0_f32).name("CPU °C"));
                    plot_ui.line(Line::new(gpu_pts).color(ACCENT_AMBER).width(2.0_f32).name("GPU °C"));
                });
        });

        // Conflict callouts
        if !st.conflicts.is_empty() {
            ui.add_space(12.0);
            card_frame(Color32::from_rgb(38, 30, 16), ACCENT_AMBER.gamma_multiply(0.45)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Active System Notes").size(13.0).strong().color(ACCENT_AMBER));
                for c in &st.conflicts {
                    ui.horizontal(|ui| {
                        pill_badge(ui, &c.severity, ACCENT_AMBER, Color32::from_rgb(52, 40, 18));
                        ui.label(RichText::new(format!("{}: {}", c.name, c.advice)).size(12.0).color(TEXT_PRIMARY));
                    });
                }
            });
        }

        // Battery dGPU Wake Suspects (binomial-tail attribution)
        if !st.wake_suspects.is_empty() {
            ui.add_space(12.0);
            card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
                ui.set_width(ui.available_width());
                section_title(
                    ui,
                    "Battery dGPU Wake Suspects",
                    "Processes repeatedly present during D3 -> D0 wakes on battery",
                );
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    for s_item in &st.wake_suspects {
                        pill_badge(
                            ui,
                            &format!(
                                "{} ({}/{} · {:.0}%)",
                                s_item.process_name,
                                s_item.wakes_seen,
                                s_item.total_wakes,
                                s_item.confidence * 100.0
                            ),
                            ACCENT_AMBER,
                            Color32::from_rgb(46, 34, 16),
                        );
                    }
                });
            });
        }

        // Collapsible / Actionable RTX 4090 Wake Inspector
        if !st.telemetry.gpu.active_processes.is_empty() {
            ui.add_space(12.0);
            let stale_count = st.stale_gpu_procs.len();
            let border = if stale_count > 0 { ACCENT_AMBER } else { BORDER_SUBTLE };
            card_frame(BG_CARD, border).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let blocklist_lower: Vec<String> = self
                    .config
                    .mobile
                    .soft_dgpu_blocklist
                    .iter()
                    .map(|s| s.to_ascii_lowercase())
                    .collect();

                let mut user_procs: Vec<String> = Vec::new();
                let mut sys_procs: Vec<String> = Vec::new();
                for p in &st.telemetry.gpu.active_processes {
                    if is_protected_system_gpu_process(p) {
                        sys_procs.push(p.clone());
                    } else {
                        user_procs.push(p.clone());
                    }
                }

                let mut pending_close: Vec<String> = Vec::new();
                let mut pending_block: Option<String> = None;

                ui.horizontal(|ui| {
                    let sub = if stale_count > 0 {
                        format!(
                            "{} user app(s) keeping RTX 4090 awake on battery (~{:.1} W draw) — WM_CLOSE prompts to save unsaved work",
                            stale_count, st.telemetry.battery.rate_w
                        )
                    } else {
                        "Processes holding a context on the dGPU (pin persistent apps to Intel UHD in Graphics Settings)".to_string()
                    };
                    section_title(
                        ui,
                        &format!("RTX 4090 Wake Inspector ({})", st.telemetry.gpu.active_processes.len()),
                        &sub,
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let lbl = if self.show_all_gpu_procs { "Compact" } else { "Show All" };
                        if ui.button(lbl).clicked() {
                            self.show_all_gpu_procs = !self.show_all_gpu_procs;
                        }
                        if ui.button("Graphics Settings").clicked() {
                            open_windows_graphics_settings();
                        }
                        if !user_procs.is_empty() && !st.telemetry.ac_online && !st.external_display_on_nvidia {
                            if ui
                                .button(
                                    RichText::new(format!("Close {} User Apps (WM_CLOSE)", user_procs.len()))
                                        .color(ACCENT_AMBER),
                                )
                                .clicked()
                            {
                                pending_close = user_procs.clone();
                            }
                        }
                    });
                });

                if !user_procs.is_empty() {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!("User Apps ({}) — safe graceful close:", user_procs.len()))
                            .size(11.0)
                            .strong()
                            .color(if stale_count > 0 { ACCENT_AMBER } else { TEXT_MUTED }),
                    );
                    ui.add_space(3.0);
                    ui.horizontal_wrapped(|ui| {
                        let limit = if self.show_all_gpu_procs { user_procs.len() } else { 10 };
                        for p in user_procs.iter().take(limit) {
                            let lower = p.to_ascii_lowercase();
                            let is_blocked = blocklist_lower.contains(&lower);
                            egui::Frame::none()
                                .fill(if is_blocked { Color32::from_rgb(46, 34, 16) } else { BG_CARD_ALT })
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    if is_blocked { ACCENT_AMBER } else { BORDER_SUBTLE },
                                ))
                                .rounding(Rounding::same(12.0))
                                .inner_margin(Margin::symmetric(8.0, 3.0))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        ui.label(RichText::new(p).size(11.5).color(TEXT_PRIMARY));
                                        if ui.small_button("Close").on_hover_text("Send WM_CLOSE (prompts to save)").clicked() {
                                            pending_close.push(p.clone());
                                        }
                                        if !is_blocked
                                            && ui.small_button("+Block").on_hover_text("Auto-close when entering Mobile mode").clicked()
                                        {
                                            pending_block = Some(p.clone());
                                        }
                                    });
                                });
                        }
                        if !self.show_all_gpu_procs && user_procs.len() > limit {
                            pill_badge(
                                ui,
                                &format!("+{} more", user_procs.len() - limit),
                                TEXT_DIM,
                                BG_CARD_ALT,
                            );
                        }
                    });
                }

                if !sys_procs.is_empty() {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!("Windows Shell / System ({}) — protected:", sys_procs.len()))
                            .size(11.0)
                            .color(TEXT_DIM),
                    );
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        let limit = if self.show_all_gpu_procs { sys_procs.len() } else { 8 };
                        for p in sys_procs.iter().take(limit) {
                            let is_self = p.eq_ignore_ascii_case("gillettectl-gui.exe");
                            let (fg, bg) = if is_self {
                                (ACCENT_CYAN, Color32::from_rgb(18, 34, 44))
                            } else {
                                (TEXT_DIM, BG_CARD_ALT)
                            };
                            pill_badge(ui, p, fg, bg);
                        }
                        if !self.show_all_gpu_procs && sys_procs.len() > limit {
                            pill_badge(
                                ui,
                                &format!("+{} more", sys_procs.len() - limit),
                                TEXT_DIM,
                                BG_CARD_ALT,
                            );
                        }
                    });
                }

                if !pending_close.is_empty() {
                    self.send(IpcRequest::CloseGpuProcesses { names: pending_close });
                }
                if let Some(proc_name) = pending_block {
                    if !self
                        .config
                        .mobile
                        .soft_dgpu_blocklist
                        .iter()
                        .any(|x| x.eq_ignore_ascii_case(&proc_name))
                    {
                        self.config.mobile.soft_dgpu_blocklist.push(proc_name.clone());
                        self.send(IpcRequest::UpdateConfig(Box::new(self.config.clone())));
                        self.set_toast(format!("Added {} to Mobile blocklist", proc_name), ACCENT);
                    }
                }
            });
        }
    }

    fn render_thermals(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Thermals & Coupled Fan Curves").size(22.0).strong());
        ui.label(
            RichText::new("Real-time sensor monitoring, manual overrides, and editable hysteresis curves")
                .size(12.0)
                .color(TEXT_MUTED),
        );
        ui.add_space(12.0);

        let cur_temp = self
            .status
            .as_ref()
            .map(|s| s.telemetry.cpu_temp_c.max(s.telemetry.gpu.temp_c))
            .unwrap_or(55.0) as f64;

        card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "Live CPU / GPU Temperatures", "180-sample rolling plot");
            Plot::new("temp_history_plot")
                .height(190.0)
                .legend(egui_plot::Legend::default())
                .show(ui, |plot_ui| {
                    let cpu_pts: PlotPoints = self.cpu_history.iter().copied().collect();
                    let gpu_pts: PlotPoints = self.gpu_history.iter().copied().collect();
                    plot_ui.line(Line::new(cpu_pts).color(ACCENT_CYAN).width(2.0_f32).name("CPU °C"));
                    plot_ui.line(Line::new(gpu_pts).color(ACCENT_AMBER).width(2.0_f32).name("GPU °C"));
                });
        });

        ui.add_space(12.0);

        card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "Manual Fan Overrides", "Temporarily bypasses the active curve until reset");
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Cooling Pad (RPM):").size(12.5).color(TEXT_MUTED));
                ui.add(egui::Slider::new(&mut self.pad_manual_slider, 0..=3200).step_by(50.0));
                if primary_button(ui, "Apply", Vec2::new(68.0, 26.0)).clicked() {
                    self.send(IpcRequest::SetPadManualRpm(Some(self.pad_manual_slider)));
                }
                if ui.button("Curve").clicked() {
                    self.send(IpcRequest::SetPadManualRpm(None));
                }
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("Blade Fans (RPM):").size(12.5).color(TEXT_MUTED));
                ui.add(egui::Slider::new(&mut self.blade_manual_slider, 3200..=5300).step_by(100.0));
                if primary_button(ui, "Apply", Vec2::new(68.0, 26.0)).clicked() {
                    self.send(IpcRequest::SetBladeManualRpm(Some(self.blade_manual_slider)));
                }
                if ui.button("Curve").clicked() {
                    self.send(IpcRequest::SetBladeManualRpm(None));
                }
            });
        });

        ui.add_space(12.0);

        // Editable Coupled Curve Visualizer
        card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                section_title(ui, "Coupled Fan Curve Editor", "Edit breakpoints for Work or Gaming");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.selectable_value(&mut self.curve_profile, CurveProfile::Gaming, "Gaming");
                    ui.selectable_value(&mut self.curve_profile, CurveProfile::Work, "Work");
                });
            });

            let mode_cfg = match self.curve_profile {
                CurveProfile::Work => &mut self.config.work,
                CurveProfile::Gaming => &mut self.config.gaming,
            };

            ui.add_space(4.0);
            Plot::new("fan_curve_preview")
                .height(175.0)
                .include_x(25.0)
                .include_x(95.0)
                .include_y(0.0)
                .include_y(5500.0)
                .legend(egui_plot::Legend::default())
                .show(ui, |plot_ui| {
                    let pad_pts: PlotPoints = mode_cfg
                        .cooling_pad_curve
                        .points
                        .iter()
                        .map(|(t, r)| [*t as f64, *r as f64])
                        .collect();
                    let blade_pts: PlotPoints = mode_cfg
                        .blade_fan_curve
                        .points
                        .iter()
                        .map(|(t, r)| [*t as f64, *r as f64])
                        .collect();
                    plot_ui.line(Line::new(pad_pts).color(ACCENT_CYAN).width(2.0_f32).name("Cooling Pad RPM"));
                    plot_ui.line(Line::new(blade_pts).color(ACCENT).width(2.0_f32).name("Blade Internal RPM"));
                    plot_ui.points(
                        Points::new(vec![[cur_temp, 0.0]])
                            .color(ACCENT_RED)
                            .radius(5.0_f32)
                            .name("Current Temp"),
                    );
                });

            ui.add_space(8.0);
            ui.columns(2, |cols| {
                cols[0].label(RichText::new("Cooling Pad Breakpoints").size(12.5).strong().color(ACCENT_CYAN));
                for (i, (temp, rpm)) in mode_cfg.cooling_pad_curve.points.iter_mut().enumerate() {
                    cols[0].horizontal(|ui| {
                        ui.label(RichText::new(format!("#{}", i + 1)).color(TEXT_DIM));
                        ui.add(egui::DragValue::new(temp).range(20.0..=100.0).suffix(" °C"));
                        ui.add(egui::DragValue::new(rpm).range(500..=3200).speed(50).suffix(" RPM"));
                    });
                }
                cols[1].label(RichText::new("Blade Internal Breakpoints").size(12.5).strong().color(ACCENT));
                for (i, (temp, rpm)) in mode_cfg.blade_fan_curve.points.iter_mut().enumerate() {
                    cols[1].horizontal(|ui| {
                        ui.label(RichText::new(format!("#{}", i + 1)).color(TEXT_DIM));
                        ui.add(egui::DragValue::new(temp).range(35.0..=100.0).suffix(" °C"));
                        ui.add(egui::DragValue::new(rpm).range(3200..=5300).speed(100).suffix(" RPM"));
                    });
                }
            });

            ui.add_space(8.0);
            if primary_button(ui, "Save Curves to Daemon", Vec2::new(180.0, 30.0)).clicked() {
                self.send(IpcRequest::UpdateConfig(Box::new(self.config.clone())));
                self.set_toast("Saved fan curves", ACCENT);
            }
        });
    }

    fn render_power_battery(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Power, Battery & dGPU Policy").size(22.0).strong());
        ui.label(
            RichText::new("Hardware charge limit, refresh rate policy, and Option C Mobile dGPU controls")
                .size(12.0)
                .color(TEXT_MUTED),
        );
        ui.add_space(12.0);

        // Battery Care Card
        card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let topup_active = self.config.battery_care.one_time_full_charge
                || self.status.as_ref().is_some_and(|s| s.one_time_full_charge);
            let mut send_bc = false;
            ui.horizontal(|ui| {
                section_title(
                    ui,
                    "Battery Health Optimizer",
                    "Razer EC firmware cap is 50–80%; toggle off or click 100% to charge fully",
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if toggle_switch(ui, &mut self.config.battery_care.enabled).changed() {
                        if !self.config.battery_care.enabled {
                            self.config.battery_care.one_time_full_charge = false;
                        }
                        send_bc = true;
                    }
                    let (badge, fg, bg) = if topup_active {
                        ("ONE-TIME TOP-UP → 100%", ACCENT_CYAN, Color32::from_rgb(18, 36, 48))
                    } else if self.config.battery_care.enabled {
                        ("CAP ENABLED", ACCENT, Color32::from_rgb(16, 46, 22))
                    } else {
                        ("CAP OFF (100%)", TEXT_MUTED, BG_CARD_ALT)
                    };
                    pill_badge(ui, badge, fg, bg);
                });
            });
            ui.add_space(6.0);
            let cur_pct = self.status.as_ref().map(|s| s.telemetry.battery_pct).unwrap_or(0);
            kv_row(ui, "Current Charge", &format!("{} %", cur_pct));
            metric_bar(ui, cur_pct as f32 / 100.0, ACCENT, 8.0);
            ui.add_space(6.0);
            ui.add_enabled_ui(self.config.battery_care.enabled, |ui| {
                ui.add(
                    egui::Slider::new(&mut self.config.battery_care.limit_percent, 50..=80)
                        .step_by(5.0)
                        .text("EC Hardware Cap % (max 80%)"),
                );
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if primary_button(ui, "Apply Limit", Vec2::new(112.0, 30.0)).clicked() {
                    self.config.battery_care.enabled = true;
                    self.config.battery_care.one_time_full_charge = false;
                    send_bc = true;
                }
                if ui.button("One-Time 100% Top-Up").clicked() {
                    self.config.battery_care.enabled = true;
                    self.config.battery_care.one_time_full_charge = true;
                    send_bc = true;
                }
                if ui.button("100% (Cap Off)").clicked() {
                    self.config.battery_care.enabled = false;
                    self.config.battery_care.one_time_full_charge = false;
                    send_bc = true;
                }
            });
            if send_bc {
                self.send(IpcRequest::SetBatteryCare {
                    enabled: self.config.battery_care.enabled,
                    limit_percent: self.config.battery_care.limit_percent,
                    one_time_full: self.config.battery_care.one_time_full_charge,
                });
            }
        });

        ui.add_space(12.0);

        // Live Power Delivery & Battery Diagnostics Card
        if let Some(st) = &self.status {
            let b = &st.telemetry.battery;
            let g = &st.telemetry.gpu;
            let pd_low = st.telemetry.ac_online
                && g.available
                && !g.sleeping_d3
                && g.enforced_limit_w > 0.0
                && g.enforced_limit_w < 100.0;
            let (src_lbl, src_fg, src_bg) = if !st.telemetry.ac_online {
                ("BATTERY (DC)", TEXT_MUTED, BG_CARD_ALT)
            } else if b.ec_sign_inverted || (b.measured_net_w.is_some_and(|w| w < -5.0)) {
                ("WEAK PD — NET DRAIN ON AC!", ACCENT_RED, Color32::from_rgb(56, 20, 20))
            } else if pd_low {
                ("USB-C PD (<100 W GPU CAP)", ACCENT_AMBER, Color32::from_rgb(46, 34, 16))
            } else {
                ("AC (BARREL / HIGH-WATT)", ACCENT, Color32::from_rgb(16, 46, 22))
            };

            card_frame(
                BG_CARD,
                if b.ec_sign_inverted { ACCENT_RED } else { BORDER_SUBTLE },
            )
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    section_title(
                        ui,
                        "Live Power Delivery & Diagnostics",
                        "Compares Windows/EC reported state against actual measured Wh/h slope",
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        pill_badge(ui, src_lbl, src_fg, src_bg);
                    });
                });
                ui.add_space(6.0);
                ui.columns(2, |cols| {
                    cols[0].label(RichText::new("Power & Battery (ACPI IOCTL)").size(12.0).strong().color(ACCENT_CYAN));
                    cols[0].add_space(3.0);
                    kv_row(&mut cols[0], "Windows AC Online", if st.telemetry.ac_online { "Yes" } else { "No" });
                    let raw_state = if b.raw_charging {
                        format!("Charging ({:+.1} W)", b.raw_rate_w.abs())
                    } else if b.raw_discharging {
                        format!("Discharging (-{:.1} W)", b.raw_rate_w.abs())
                    } else if b.available {
                        "Idle / Hold (0.0 W)".to_string()
                    } else {
                        "Unavailable".to_string()
                    };
                    let ec_str = if b.ec_sign_inverted {
                        format!("{} [INVERTED!]", raw_state)
                    } else {
                        raw_state
                    };
                    kv_row(&mut cols[0], "EC Reported", &ec_str);
                    let net_str = match b.measured_net_w {
                        Some(w) if w > 0.5 => format!("+{:.1} W (gaining Wh)", w),
                        Some(w) if w < -0.5 => format!("{:.1} W (losing Wh)", w),
                        Some(w) => format!("{:+.1} W (steady)", w),
                        None => "Sampling (~12 s)...".to_string(),
                    };
                    kv_row(&mut cols[0], "Measured Net Slope", &net_str);
                    if b.available {
                        kv_row(&mut cols[0], "Pack Voltage", &format!("{:.3} V", b.voltage_v));
                        kv_row(
                            &mut cols[0],
                            "Energy (Rem / Full)",
                            &format!("{:.1} / {:.1} Wh (design {:.1})", b.remaining_wh, b.full_charge_wh, b.design_wh),
                        );
                        kv_row(
                            &mut cols[0],
                            "Health / Cycles",
                            &format!("{:.1}% · {} cycles", b.health_pct, b.cycle_count),
                        );
                        if let Some(m) = b.est_runtime_mins {
                            kv_row(&mut cols[0], "Est. Runtime", &format!("{}h {:02}m", m / 60, m % 60));
                        }
                    }

                    cols[1].label(RichText::new("dGPU Power & RTD3 State").size(12.0).strong().color(ACCENT));
                    cols[1].add_space(3.0);
                    kv_row(&mut cols[1], "PnP Power State", if g.power_state.is_empty() { "Unknown" } else { &g.power_state });
                    let gpu_cap_str = if g.sleeping_d3 {
                        "0 W (D3 Sleep)".to_string()
                    } else if g.enforced_limit_w > 0.0 {
                        format!("{:.0} W", g.enforced_limit_w)
                    } else {
                        "— (quiet backoff)".to_string()
                    };
                    kv_row(&mut cols[1], "Enforced GPU Cap", &gpu_cap_str);
                    let gpu_draw_str = if g.sleeping_d3 {
                        "0 W (zero-wake)".to_string()
                    } else {
                        format!("{:.1} W (P{})", g.power_w, g.pstate)
                    };
                    kv_row(&mut cols[1], "Live GPU Draw", &gpu_draw_str);
                    kv_row(
                        &mut cols[1],
                        "Ext Display on 4090",
                        if st.external_display_on_nvidia { "Yes (unlocks UMD)" } else { "No" },
                    );
                    let umd_str = if st.umd_block_active {
                        "Holding DLL Locks"
                    } else if st.umd_block_wanted {
                        "Armed (waiting 5s D3)"
                    } else if st.umd_block_helper_connected {
                        "Standby (Helper OK)"
                    } else {
                        "Helper Not Installed"
                    };
                    kv_row(&mut cols[1], "UMD Lock Guard", umd_str);
                    kv_row(
                        &mut cols[1],
                        "Battery Wakes Logged",
                        &format!("{}", st.recent_wakes.len()),
                    );
                });
                if b.ec_sign_inverted {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "⚠ Weak USB-C PD detected: Blade 18 EC reported Charging while remaining Wh dropped. Note: 2023 Blade 18 supports max 100 W (20 V × 5 A) SPR PD — try another PD port or the 330 W barrel charger."
                        )
                        .size(11.5)
                        .color(ACCENT_RED),
                    );
                }
            });
            ui.add_space(12.0);
        }

        // Mobile Efficiency & Zero-Wake dGPU Policy Card
        card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let helper_ok = self.status.as_ref().is_some_and(|s| s.umd_block_helper_connected);
            let ext_nv = self.status.as_ref().is_some_and(|s| s.external_display_on_nvidia);
            ui.horizontal(|ui| {
                section_title(
                    ui,
                    "Mobile Mode Power & Zero-Wake dGPU Policy",
                    "Native powrprof EPP/EPP2, UMD DLL exclusive lock, and soft waker closer",
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ext_nv {
                        pill_badge(ui, "EXT DISPLAY ON 4090", ACCENT_CYAN, Color32::from_rgb(18, 36, 48));
                    }
                    pill_badge(
                        ui,
                        if helper_ok { "HELPER CONNECTED" } else { "HELPER NOT INSTALLED" },
                        if helper_ok { ACCENT } else { TEXT_DIM },
                        if helper_ok { Color32::from_rgb(16, 46, 22) } else { BG_CARD_ALT },
                    );
                });
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if toggle_switch(ui, &mut self.config.mobile.enable_umd_block).changed() {
                    self.send(IpcRequest::SetUmdBlock(self.config.mobile.enable_umd_block));
                }
                ui.label(
                    RichText::new("Zero-Wake UMD DLL Lock on battery (opt-in SYSTEM helper; auto-releases on AC or external NVIDIA monitor)")
                        .size(12.0),
                );
            });
            ui.horizontal(|ui| {
                if toggle_switch(ui, &mut self.config.mobile.force_energy_saver_on_dc).changed() {
                    self.send(IpcRequest::UpdateConfig(Box::new(self.config.clone())));
                }
                ui.label(RichText::new("Force Windows Energy Saver on DC (100% threshold)").size(12.0));
            });
            ui.horizontal(|ui| {
                if toggle_switch(ui, &mut self.config.mobile.wifi_max_power_saving_on_dc).changed() {
                    self.send(IpcRequest::UpdateConfig(Box::new(self.config.clone())));
                }
                ui.label(RichText::new("Wi-Fi Maximum Power Saving on DC").size(12.0));
            });
            ui.horizontal(|ui| {
                if toggle_switch(ui, &mut self.config.mobile.skip_ec_fan_poll_in_mobile).changed() {
                    self.send(IpcRequest::UpdateConfig(Box::new(self.config.clone())));
                }
                ui.label(RichText::new("Skip Blade 18 EC fan HID polling in Mobile mode").size(12.0));
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("DC EPP / EPP2 (P+E cores):").size(12.0).color(TEXT_MUTED));
                if ui
                    .add(egui::Slider::new(&mut self.config.mobile.dc_epp_percent, 0..=100).suffix("%"))
                    .drag_stopped()
                {
                    self.send(IpcRequest::UpdateConfig(Box::new(self.config.clone())));
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if toggle_switch(ui, &mut self.config.mobile.hard_disable_dgpu).changed() {
                    self.send(IpcRequest::SetHardDisableDgpu(self.config.mobile.hard_disable_dgpu));
                }
                ui.label(
                    RichText::new("Legacy Hard-Off (deprecated): disable PCIe node via pnputil — can increase idle draw by 15-25 W")
                        .size(11.5)
                        .color(ACCENT_AMBER),
                );
            });
            ui.add_space(8.0);
            ui.label(RichText::new("Soft RTD3 Blocklist").size(12.0).strong().color(TEXT_MUTED));
            let mut remove_idx = None;
            ui.horizontal_wrapped(|ui| {
                for (idx, p) in self.config.mobile.soft_dgpu_blocklist.iter().enumerate() {
                    egui::Frame::none()
                        .fill(BG_CARD_ALT)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .rounding(Rounding::same(12.0))
                        .inner_margin(Margin::symmetric(8.0, 3.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                ui.label(RichText::new(p).size(11.5).color(TEXT_PRIMARY));
                                if ui.small_button("x").clicked() {
                                    remove_idx = Some(idx);
                                }
                            });
                        });
                }
            });
            if let Some(i) = remove_idx {
                self.config.mobile.soft_dgpu_blocklist.remove(i);
                self.send(IpcRequest::UpdateConfig(Box::new(self.config.clone())));
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_blocklist_input)
                        .hint_text("e.g. wallpaper64.exe")
                        .desired_width(240.0),
                );
                if ui.button("Add Process").clicked() && !self.new_blocklist_input.trim().is_empty() {
                    self.config
                        .mobile
                        .soft_dgpu_blocklist
                        .push(self.new_blocklist_input.trim().to_string());
                    self.new_blocklist_input.clear();
                    self.send(IpcRequest::UpdateConfig(Box::new(self.config.clone())));
                }
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new("Tip: Set gillettectl-gui.exe to Power Saving (Intel UHD) in Windows Graphics Settings so it doesn't wake the 4090.")
                    .size(11.0)
                    .color(TEXT_DIM),
            );
        });
    }

    fn render_lighting(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Lighting & Chroma").size(22.0).strong());
        ui.label(
            RichText::new("Blade 18 keyboard, lid logo, and Cooling Pad 18-LED lightbar")
                .size(12.0)
                .color(TEXT_MUTED),
        );
        ui.add_space(12.0);

        let cur_temp = self
            .status
            .as_ref()
            .map(|s| s.telemetry.cpu_temp_c.max(s.telemetry.gpu.temp_c))
            .unwrap_or(62.0);

        // Blade 18 Keyboard Card
        card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                section_title(ui, "Blade 18 Keyboard & Lid Logo", "Built-in EC lighting control");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    toggle_switch(ui, &mut self.logo_toggle);
                    ui.label(RichText::new("Lid Logo").size(12.0).color(TEXT_MUTED));
                });
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Brightness:").size(12.5).color(TEXT_MUTED));
                ui.add(egui::Slider::new(&mut self.kb_brightness_slider, 0..=255));
                ui.add_space(12.0);
                ui.label(RichText::new("Color:").size(12.5).color(TEXT_MUTED));
                ui.color_edit_button_srgb(&mut self.config.lighting.keyboard_color);
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Effect:").size(12.0).color(TEXT_MUTED));
                for (eff, lbl) in [
                    (KeyboardEffect::Off, "Off"),
                    (KeyboardEffect::Static, "Static"),
                    (KeyboardEffect::Breathing, "Breathing"),
                    (KeyboardEffect::Spectrum, "Spectrum"),
                    (KeyboardEffect::Wave, "Wave"),
                ] {
                    ui.selectable_value(&mut self.config.lighting.keyboard_effect, eff, lbl);
                }
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Presets:").size(12.0).color(TEXT_MUTED));
                for preset in self.config.keyboard_presets.clone() {
                    let c = Color32::from_rgb(preset.color[0], preset.color[1], preset.color[2]);
                    let btn = egui::Button::new(RichText::new(&preset.name).size(11.5))
                        .fill(BG_CARD_ALT)
                        .stroke(Stroke::new(1.5_f32, c.gamma_multiply(0.75)))
                        .rounding(Rounding::same(12.0));
                    if ui.add(btn).clicked() {
                        self.config.lighting.keyboard_color = preset.color;
                        self.config.lighting.pad_color = preset.color;
                    }
                }
            });
        });

        ui.add_space(12.0);

        // Cooling Pad 18-LED Card with Live Vector Preview
        card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "Cooling Pad 18-LED Strip", "Live hardware preview");
            ui.add_space(6.0);
            led_strip_preview(
                ui,
                self.config.lighting.pad_effect,
                self.config.lighting.pad_color,
                self.config.lighting.pad_brightness,
                cur_temp,
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Brightness:").size(12.5).color(TEXT_MUTED));
                ui.add(egui::Slider::new(&mut self.config.lighting.pad_brightness, 0..=255));
                ui.add_space(12.0);
                ui.label(RichText::new("Color:").size(12.5).color(TEXT_MUTED));
                ui.color_edit_button_srgb(&mut self.config.lighting.pad_color);
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for (eff, lbl) in [
                    (PadRgbEffect::Off, "Off"),
                    (PadRgbEffect::Static, "Static"),
                    (PadRgbEffect::Breathing, "Breathing"),
                    (PadRgbEffect::Spectrum, "Spectrum"),
                    (PadRgbEffect::Wave, "Wave"),
                    (PadRgbEffect::ThermalMeter, "Thermal Meter"),
                ] {
                    ui.selectable_value(&mut self.config.lighting.pad_effect, eff, lbl);
                }
            });
        });

        ui.add_space(12.0);
        if primary_button(ui, "Apply Lighting Now", Vec2::new(180.0, 34.0)).clicked() {
            self.send(IpcRequest::SetLighting {
                kb_brightness: self.kb_brightness_slider,
                kb_effect: self.config.lighting.keyboard_effect,
                kb_color: self.config.lighting.keyboard_color,
                logo_on: self.logo_toggle,
                pad_effect: self.config.lighting.pad_effect,
                pad_color: self.config.lighting.pad_color,
                pad_brightness: self.config.lighting.pad_brightness,
            });
        }
    }

    fn render_automation(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Automation & Diagnostics").size(22.0).strong());
        ui.label(
            RichText::new("Profile rules, global hotkeys, game watchlist, and config paths")
                .size(12.0)
                .color(TEXT_MUTED),
        );
        ui.add_space(12.0);

        // Rule Cards (Legion Toolkit inspired)
        card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "Automatic Switching Rules", "Override anytime by clicking a mode card");
            ui.add_space(6.0);
            for (flag, label) in [
                (
                    &mut self.config.auto_switch.switch_to_mobile_on_battery,
                    "Switch to Mobile when unplugged / on battery",
                ),
                (
                    &mut self.config.auto_switch.switch_to_work_on_ac,
                    "Switch to Work when barrel AC is connected",
                ),
                (
                    &mut self.config.auto_switch.switch_to_gaming_on_game,
                    "Switch to Gaming (HyperBoost) when a listed game launches",
                ),
                (
                    &mut self.config.reassert_on_resume,
                    "Re-assert active profile after Modern Standby wake",
                ),
            ] {
                ui.horizontal(|ui| {
                    toggle_switch(ui, flag);
                    ui.label(RichText::new(label).size(12.5));
                });
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Global Hotkeys:").size(12.0).color(TEXT_MUTED));
                pill_badge(ui, "Ctrl+Alt+1 Mobile", ACCENT_CYAN, Color32::from_rgb(18, 34, 44));
                pill_badge(ui, "Ctrl+Alt+2 Work", ACCENT, Color32::from_rgb(16, 44, 22));
                pill_badge(ui, "Ctrl+Alt+3 Gaming", ACCENT_AMBER, Color32::from_rgb(44, 34, 16));
            });
        });

        ui.add_space(12.0);

        card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "Game Watchlist", "Triggers Gaming (HyperBoost) while on AC");
            ui.add_space(6.0);
            let mut rem = None;
            ui.horizontal_wrapped(|ui| {
                for (i, g) in self.config.auto_switch.game_processes.iter().enumerate() {
                    egui::Frame::none()
                        .fill(BG_CARD_ALT)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .rounding(Rounding::same(12.0))
                        .inner_margin(Margin::symmetric(8.0, 3.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                ui.label(RichText::new(g).size(11.5).color(TEXT_PRIMARY));
                                if ui.small_button("x").clicked() {
                                    rem = Some(i);
                                }
                            });
                        });
                }
            });
            if let Some(i) = rem {
                self.config.auto_switch.game_processes.remove(i);
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_game_input)
                        .hint_text("e.g. helldivers2.exe")
                        .desired_width(240.0),
                );
                if ui.button("Add Game").clicked() && !self.new_game_input.trim().is_empty() {
                    self.config
                        .auto_switch
                        .game_processes
                        .push(self.new_game_input.trim().to_string());
                    self.new_game_input.clear();
                }
            });
            ui.add_space(6.0);
            if primary_button(ui, "Save Automation Settings", Vec2::new(190.0, 30.0)).clicked() {
                self.send(IpcRequest::UpdateConfig(Box::new(self.config.clone())));
                self.set_toast("Saved automation rules", ACCENT);
            }
        });

        ui.add_space(12.0);

        card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "Paths & Runtime Diagnostics", "");
            ui.add_space(4.0);
            kv_row(ui, "Config TOML", &config_path().display().to_string());
            kv_row(ui, "YASB Status JSON", &status_json_path().display().to_string());
            if let Some(st) = &self.status {
                kv_row(ui, "Last Event", &st.last_event);
                kv_row(ui, "Last Update", &st.updated_at_iso);
            }
        });
    }
}

fn load_window_icon() -> Option<std::sync::Arc<egui::IconData>> {
    let bytes = include_bytes!("../../../assets/icons/gui/logo-256.png");
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    Some(std::sync::Arc::new(egui::IconData {
        rgba: img.into_raw(),
        width: w,
        height: h,
    }))
}

fn main() -> eframe::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1080.0, 740.0])
        .with_min_inner_size([860.0, 560.0])
        .with_title("GilletteCtl — Blade 18 & Cooling Pad");
    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let opts = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "GilletteCtl",
        opts,
        Box::new(|_cc| Ok(Box::new(GilletteCtlApp::new()))),
    )
}
