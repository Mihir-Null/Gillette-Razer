//! Gillette-Razer Desktop GUI — OpenBlade-inspired native Rust (`eframe`/`egui` + `egui_plot`) UI.

use core_engine::config::{AppMode, GilletteRazerConfig};
use core_engine::ipc::{send_ipc, DaemonStatus, IpcRequest, IpcResponse};
use eframe::egui;
use egui_plot::{Line, Plot, PlotPoints};
use razer_hid::blade18::KeyboardEffect;
use razer_hid::cooling_pad::PadRgbEffect;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(PartialEq, Eq, Clone, Copy)]
enum Tab {
    Dashboard,
    Thermals,
    PowerBattery,
    Lighting,
    Automation,
}

struct GilletteRazerApp {
    tab: Tab,
    port: u16,
    status: Option<DaemonStatus>,
    config: GilletteRazerConfig,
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
    toast_msg: String,
}

impl GilletteRazerApp {
    fn new() -> Self {
        let config = GilletteRazerConfig::load_or_create().unwrap_or_default();
        let port = config.ipc_port;
        Self {
            tab: Tab::Dashboard,
            port,
            status: None,
            config,
            daemon_online: false,
            last_poll: Instant::now() - Duration::from_secs(5),
            cpu_history: VecDeque::with_capacity(120),
            gpu_history: VecDeque::with_capacity(120),
            sample_idx: 0.0,
            pad_manual_slider: 1500,
            blade_manual_slider: 3800,
            kb_brightness_slider: 35,
            logo_toggle: true,
            new_game_input: String::new(),
            new_blocklist_input: String::new(),
            toast_msg: String::new(),
        }
    }

    fn poll_daemon(&mut self) {
        match send_ipc(self.port, &IpcRequest::GetStatus) {
            Ok(IpcResponse::Status(st)) => {
                self.daemon_online = true;
                self.sample_idx += 1.0;
                if self.cpu_history.len() >= 120 {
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
                self.toast_msg = msg;
            }
            Ok(IpcResponse::Error(e)) => {
                self.toast_msg = format!("Error: {}", e);
            }
            Err(e) => {
                self.daemon_online = false;
                self.toast_msg = format!("Daemon offline: {}", e);
            }
            _ => {}
        }
    }
}

impl eframe::App for GilletteRazerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.last_poll.elapsed() >= Duration::from_millis(1200) {
            self.poll_daemon();
            self.last_poll = Instant::now();
        }
        ctx.request_repaint_after(Duration::from_millis(500));

        // Razer-inspired sleek dark theme
        let mut visuals = egui::Visuals::dark();
        visuals.selection.bg_fill = egui::Color32::from_rgb(44, 180, 32);
        ctx.set_visuals(visuals);

        // Left navigation rail (OpenBlade style)
        egui::SidePanel::left("nav_rail")
            .resizable(false)
            .default_width(175.0)
            .show(ctx, |ui| {
                ui.add_space(10.0);
                ui.heading(egui::RichText::new("GILLETTE-RAZER").color(egui::Color32::from_rgb(68, 214, 44)).strong());
                ui.label(egui::RichText::new("The Best a Blade Can Get").small().weak());
                ui.separator();

                ui.selectable_value(&mut self.tab, Tab::Dashboard, "Dashboard");
                ui.selectable_value(&mut self.tab, Tab::Thermals, "Thermals & Curves");
                ui.selectable_value(&mut self.tab, Tab::PowerBattery, "Power & Battery");
                ui.selectable_value(&mut self.tab, Tab::Lighting, "Lighting (RGB)");
                ui.selectable_value(&mut self.tab, Tab::Automation, "Automation & Logs");

                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.add_space(8.0);
                    if ui
                        .button(
                            egui::RichText::new("Restore Auto Fans")
                                .color(egui::Color32::from_rgb(255, 190, 60)),
                        )
                        .clicked()
                    {
                        self.send(IpcRequest::RestoreAutoFans);
                    }
                    ui.separator();
                    let dot = if self.daemon_online {
                        egui::RichText::new("● Daemon Connected").color(egui::Color32::from_rgb(68, 214, 44))
                    } else {
                        egui::RichText::new("● Daemon Offline").color(egui::Color32::from_rgb(230, 80, 80))
                    };
                    ui.label(dot);
                });
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            if !self.toast_msg.is_empty() {
                ui.colored_label(egui::Color32::from_rgb(120, 210, 255), &self.toast_msg);
            }
            match self.tab {
                Tab::Dashboard => self.render_dashboard(ui),
                Tab::Thermals => self.render_thermals(ui),
                Tab::PowerBattery => self.render_power_battery(ui),
                Tab::Lighting => self.render_lighting(ui),
                Tab::Automation => self.render_automation(ui),
            }
        });
    }
}

impl GilletteRazerApp {
    fn render_dashboard(&mut self, ui: &mut egui::Ui) {
        ui.heading("System Overview & Mode Control");
        ui.add_space(6.0);

        let active_mode = self
            .status
            .as_ref()
            .map(|s| s.active_mode)
            .unwrap_or(self.config.active_mode);

        ui.horizontal(|ui| {
            for (mode, title, desc) in [
                (AppMode::Mobile, "Mobile / Battery", "60 Hz · 4090 Off · Pad Off"),
                (AppMode::Work, "Work (Silent + Fast)", "240 Hz · Quiet Pad · CPU High"),
                (AppMode::Gaming, "Gaming (HyperBoost)", "240 Hz · Pad Max · 175W TGP"),
            ] {
                let selected = active_mode == mode;
                let frame = egui::Frame::group(ui.style()).fill(if selected {
                    egui::Color32::from_rgb(28, 62, 30)
                } else {
                    egui::Color32::from_rgb(30, 32, 36)
                });
                frame.show(ui, |ui| {
                    ui.set_min_width(205.0);
                    ui.vertical(|ui| {
                        ui.strong(title);
                        ui.label(egui::RichText::new(desc).small().weak());
                        ui.add_space(4.0);
                        if ui.button(if selected { "Active" } else { "Activate" }).clicked() {
                            self.send(IpcRequest::SetMode {
                                mode,
                                lock_override: true,
                            });
                        }
                    });
                });
            }
        });

        ui.add_space(10.0);

        if let Some(st) = self.status.clone() {
            let mut auto = st.auto_switch_enabled;
            if ui.checkbox(&mut auto, "Auto-Switch Modes (AC / Battery / Games)").changed() {
                self.send(IpcRequest::SetAutoSwitch(auto));
            }

            ui.add_space(8.0);
            ui.columns(3, |cols| {
                cols[0].group(|ui| {
                    ui.strong("CPU (i9-13950HX)");
                    ui.label(format!("Temp: {:.1} °C", st.telemetry.cpu_temp_c));
                    ui.label(format!("Load: {:.1} %", st.telemetry.cpu_usage_pct));
                    ui.label(format!("Blade Fans: {} RPM", st.blade_fan_rpm));
                });
                cols[1].group(|ui| {
                    ui.strong("GPU (RTX 4090 Laptop)");
                    ui.label(format!("Temp: {:.1} °C (P{})", st.telemetry.gpu.temp_c, st.telemetry.gpu.pstate));
                    ui.label(format!(
                        "Power: {:.1} W / {:.0} W limit",
                        st.telemetry.gpu.power_w, st.telemetry.gpu.enforced_limit_w
                    ));
                    ui.label(format!(
                        "VRAM: {} / {} MiB",
                        st.telemetry.gpu.vram_used_mib, st.telemetry.gpu.vram_total_mib
                    ));
                    if st.telemetry.gpu.throttle.sw_thermal_slowdown {
                        ui.colored_label(egui::Color32::from_rgb(255, 110, 90), "⚠ SW Thermal Slowdown");
                    }
                    if st.telemetry.gpu.throttle.sw_power_cap {
                        ui.colored_label(egui::Color32::from_rgb(255, 180, 70), "⚠ SW Power Cap");
                    }
                });
                cols[2].group(|ui| {
                    ui.strong("Cooling Pad & Battery");
                    ui.label(format!(
                        "Pad: {} ({} RPM)",
                        if st.pad_connected { "Connected" } else { "Offline" },
                        st.pad_fan_rpm
                    ));
                    ui.label(format!(
                        "Battery: {}% ({})",
                        st.telemetry.battery_pct,
                        if st.telemetry.ac_online { "AC Online" } else { "On Battery" }
                    ));
                    ui.label(format!(
                        "Battery Care: {}",
                        if st.one_time_full_charge {
                            "100% Top-Up Active".into()
                        } else if st.battery_care_enabled {
                            format!("{}% Limit", st.battery_care_limit)
                        } else {
                            "Off".into()
                        }
                    ));
                });
            });

            if !st.conflicts.is_empty() {
                ui.add_space(8.0);
                ui.group(|ui| {
                    ui.colored_label(egui::Color32::from_rgb(255, 180, 60), "Active Conflict Warnings");
                    for c in &st.conflicts {
                        ui.label(format!("[{}] {}: {}", c.severity, c.name, c.advice));
                    }
                });
            }

            if !st.telemetry.gpu.active_processes.is_empty() {
                ui.add_space(8.0);
                ui.group(|ui| {
                    ui.strong(format!(
                        "Processes Holding RTX 4090 ({})",
                        st.telemetry.gpu.active_processes.len()
                    ));
                    ui.label(st.telemetry.gpu.active_processes.join(", "));
                });
            }
        } else {
            ui.label("Start `gillette-daemon.exe` to view live hardware telemetry.");
        }
    }

    fn render_thermals(&mut self, ui: &mut egui::Ui) {
        ui.heading("Live Thermals & Coupled Fan Control");
        ui.add_space(6.0);

        Plot::new("temp_history_plot")
            .height(200.0)
            .legend(egui_plot::Legend::default())
            .show(ui, |plot_ui| {
                let cpu_pts: PlotPoints = self.cpu_history.iter().copied().collect();
                let gpu_pts: PlotPoints = self.gpu_history.iter().copied().collect();
                plot_ui.line(Line::new(cpu_pts).name("CPU °C"));
                plot_ui.line(Line::new(gpu_pts).name("GPU °C"));
            });

        ui.add_space(10.0);
        ui.group(|ui| {
            ui.strong("Quick Manual Override");
            ui.horizontal(|ui| {
                ui.label("Cooling Pad RPM:");
                ui.add(egui::Slider::new(&mut self.pad_manual_slider, 0..=3200).step_by(50.0));
                if ui.button("Apply Pad").clicked() {
                    self.send(IpcRequest::SetPadManualRpm(Some(self.pad_manual_slider)));
                }
                if ui.button("Auto Curve").clicked() {
                    self.send(IpcRequest::SetPadManualRpm(None));
                }
            });
            ui.horizontal(|ui| {
                ui.label("Blade Internal RPM:");
                ui.add(egui::Slider::new(&mut self.blade_manual_slider, 3200..=5300).step_by(100.0));
                if ui.button("Apply Blade").clicked() {
                    self.send(IpcRequest::SetBladeManualRpm(Some(self.blade_manual_slider)));
                }
                if ui.button("Auto Curve").clicked() {
                    self.send(IpcRequest::SetBladeManualRpm(None));
                }
            });
        });

        ui.add_space(10.0);
        ui.group(|ui| {
            ui.strong("Gaming Cooling Pad Curve (Editable Breakpoints)");
            for (i, (temp, rpm)) in self.config.gaming.cooling_pad_curve.points.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(format!("Pt {}:", i + 1));
                    ui.add(egui::DragValue::new(temp).range(20.0..=100.0).suffix(" °C"));
                    ui.add(egui::DragValue::new(rpm).range(500..=3200).speed(50).suffix(" RPM"));
                });
            }
            if ui.button("Save Curve Changes to Daemon").clicked() {
                self.send(IpcRequest::UpdateConfig(Box::new(self.config.clone())));
            }
        });
    }

    fn render_power_battery(&mut self, ui: &mut egui::Ui) {
        ui.heading("Battery Care & Mobile dGPU Policy");
        ui.add_space(8.0);

        ui.group(|ui| {
            ui.strong("Battery Health Optimizer");
            ui.checkbox(&mut self.config.battery_care.enabled, "Enable Charge Limit");
            ui.add(
                egui::Slider::new(&mut self.config.battery_care.limit_percent, 50..=80)
                    .step_by(5.0)
                    .text("Charge Limit %"),
            );
            ui.horizontal(|ui| {
                if ui.button("Apply Battery Care").clicked() {
                    self.send(IpcRequest::SetBatteryCare {
                        enabled: self.config.battery_care.enabled,
                        limit_percent: self.config.battery_care.limit_percent,
                        one_time_full: false,
                    });
                }
                if ui.button("One-Time 100% Top-Up").clicked() {
                    self.config.battery_care.one_time_full_charge = true;
                    self.send(IpcRequest::SetBatteryCare {
                        enabled: self.config.battery_care.enabled,
                        limit_percent: self.config.battery_care.limit_percent,
                        one_time_full: true,
                    });
                }
            });
        });

        ui.add_space(10.0);
        ui.group(|ui| {
            ui.strong("Mobile Mode dGPU Enforcement (Option C)");
            if ui
                .checkbox(
                    &mut self.config.mobile.hard_disable_dgpu,
                    "Strict Hard-Off: Disable RTX 4090 PCIe device on Mobile (requires Admin)",
                )
                .changed()
            {
                self.send(IpcRequest::SetHardDisableDgpu(self.config.mobile.hard_disable_dgpu));
            }
            ui.label("Soft RTD3 Blocklist (auto-stopped when entering Mobile):");
            let mut remove_idx = None;
            for (idx, p) in self.config.mobile.soft_dgpu_blocklist.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(p);
                    if ui.small_button("×").clicked() {
                        remove_idx = Some(idx);
                    }
                });
            }
            if let Some(i) = remove_idx {
                self.config.mobile.soft_dgpu_blocklist.remove(i);
                self.send(IpcRequest::UpdateConfig(Box::new(self.config.clone())));
            }
            ui.horizontal(|ui| {
                ui.text_edit_singleline(&mut self.new_blocklist_input);
                if ui.button("Add Process").clicked() && !self.new_blocklist_input.trim().is_empty() {
                    self.config
                        .mobile
                        .soft_dgpu_blocklist
                        .push(self.new_blocklist_input.trim().to_string());
                    self.new_blocklist_input.clear();
                    self.send(IpcRequest::UpdateConfig(Box::new(self.config.clone())));
                }
            });
        });
    }

    fn render_lighting(&mut self, ui: &mut egui::Ui) {
        ui.heading("Blade 18 Keyboard & Cooling Pad 18-LED Chroma");
        ui.add_space(8.0);

        ui.group(|ui| {
            ui.strong("Blade 18 Keyboard & Lid Logo");
            ui.add(egui::Slider::new(&mut self.kb_brightness_slider, 0..=255).text("Brightness"));
            ui.checkbox(&mut self.logo_toggle, "Lid Logo Illuminated");

            ui.horizontal(|ui| {
                ui.label("Effect:");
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

            ui.horizontal_wrapped(|ui| {
                ui.label("Presets:");
                for preset in self.config.keyboard_presets.clone() {
                    if ui.button(&preset.name).clicked() {
                        self.config.lighting.keyboard_color = preset.color;
                        self.config.lighting.pad_color = preset.color;
                    }
                }
            });
        });

        ui.add_space(8.0);
        ui.group(|ui| {
            ui.strong("Cooling Pad 18-LED Strip");
            ui.add(egui::Slider::new(&mut self.config.lighting.pad_brightness, 0..=255).text("Pad Brightness"));
            ui.horizontal_wrapped(|ui| {
                for (eff, lbl) in [
                    (PadRgbEffect::Off, "Off"),
                    (PadRgbEffect::Static, "Static"),
                    (PadRgbEffect::Breathing, "Breathing"),
                    (PadRgbEffect::Spectrum, "Spectrum"),
                    (PadRgbEffect::Wave, "Wave"),
                    (PadRgbEffect::ThermalMeter, "Live Thermal Meter"),
                ] {
                    ui.selectable_value(&mut self.config.lighting.pad_effect, eff, lbl);
                }
            });
        });

        ui.add_space(8.0);
        if ui.button("Apply Lighting Now").clicked() {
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
        ui.heading("Auto-Switching & Game Watchlist");
        ui.add_space(8.0);

        ui.group(|ui| {
            ui.checkbox(
                &mut self.config.auto_switch.switch_to_mobile_on_battery,
                "Switch to Mobile when unplugged / on USB-C battery",
            );
            ui.checkbox(
                &mut self.config.auto_switch.switch_to_work_on_ac,
                "Switch to Work when barrel AC is connected",
            );
            ui.checkbox(
                &mut self.config.auto_switch.switch_to_gaming_on_game,
                "Switch to Gaming (HyperBoost) when a listed game launches",
            );
            ui.label("Global Hotkeys: Ctrl+Alt+1 (Mobile) · Ctrl+Alt+2 (Work) · Ctrl+Alt+3 (Gaming)");
        });

        ui.add_space(8.0);
        ui.group(|ui| {
            ui.strong("Game Executables");
            let mut rem = None;
            for (i, g) in self.config.auto_switch.game_processes.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(g);
                    if ui.small_button("×").clicked() {
                        rem = Some(i);
                    }
                });
            }
            if let Some(i) = rem {
                self.config.auto_switch.game_processes.remove(i);
            }
            ui.horizontal(|ui| {
                ui.text_edit_singleline(&mut self.new_game_input);
                if ui.button("Add Game").clicked() && !self.new_game_input.trim().is_empty() {
                    self.config
                        .auto_switch
                        .game_processes
                        .push(self.new_game_input.trim().to_string());
                    self.new_game_input.clear();
                }
            });
            if ui.button("Save Automation Settings").clicked() {
                self.send(IpcRequest::UpdateConfig(Box::new(self.config.clone())));
            }
        });

        if let Some(st) = &self.status {
            ui.add_space(8.0);
            ui.label(format!("Last Event: {}", st.last_event));
            ui.label(format!("Updated: {}", st.updated_at_iso));
        }
    }
}

fn main() -> eframe::Result<()> {
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([920.0, 620.0])
            .with_title("Gillette-Razer — The Best a Blade Can Get — The Best a Blade Can Get Manager"),
        ..Default::default()
    };
    eframe::run_native(
        "Gillette-Razer",
        opts,
        Box::new(|_cc| Ok(Box::new(GilletteRazerApp::new()))),
    )
}
