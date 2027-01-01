//! Central hardware & thermal orchestrator with mandatory failsafe watchdog,
//! zero-wake dGPU RTD3 management, UMD lock signaling, and wake attribution.

use crate::config::{AppMode, FanControlMode, GilletteCtlConfig};
use crate::curve::CurveState;
use crate::ipc::{write_yasb_status, DaemonStatus};
use crate::wakes::WakeTracker;
use chrono::Utc;
use razer_hid::blade18::{Blade18Device, KeyboardEffect, PerfMode};
use razer_hid::cooling_pad::{CoolingPadDevice, PadRgbEffect, PAD_MAX_RPM};
use std::time::{Duration, Instant};
use telemetry::system::TelemetryCollector;
use tracing::{error, info, warn};
use win_platform::conflicts::detect_conflicts;
use win_platform::dgpu::{
    is_protected_system_gpu_process, relaunch_dgpu_wakers, request_graceful_close_processes,
    send_windows_toast, set_dgpu_pcie_enabled, stop_dgpu_wakers,
};
use win_platform::display::{query_display_topology, set_internal_panel_refresh_hz};
use win_platform::power::{apply_windows_power_profile, PowerProfileSettings};
use win_platform::umd_block::UmdBlockClient;

const PANIC_CPU_TEMP_C: f32 = 96.0;
const PANIC_GPU_TEMP_C: f32 = 86.0;

pub struct BladeController {
    pub config: GilletteCtlConfig,
    pub blade: Option<Blade18Device>,
    pub pad: Option<CoolingPadDevice>,
    telemetry: TelemetryCollector,
    blade_curve_state: CurveState,
    pad_curve_state: CurveState,
    pub manual_override_locked: bool,
    pub failsafe_hold: bool,
    pub pad_manual_override: Option<u16>,
    pub blade_manual_override: Option<u16>,
    last_blade_rpm: u16,
    last_pad_rpm: u16,
    last_event: String,
    dgpu_hard_disabled: bool,
    stopped_waker_paths: Vec<String>,
    umd_block: Option<UmdBlockClient>,
    last_umd_connect_attempt: Option<Instant>,
    external_display_on_nvidia: bool,
    last_topology_check: Option<Instant>,
    wake_tracker: WakeTracker,
    mobile_entered_at: Option<Instant>,
    mobile_stale_notified: bool,
}

impl BladeController {
    pub fn new(
        config: GilletteCtlConfig,
        blade: Option<Blade18Device>,
        pad: Option<CoolingPadDevice>,
    ) -> Self {
        let umd_block = UmdBlockClient::connect();
        let topo = query_display_topology();
        Self {
            config,
            blade,
            pad,
            telemetry: TelemetryCollector::new(),
            blade_curve_state: CurveState::default(),
            pad_curve_state: CurveState::default(),
            manual_override_locked: false,
            failsafe_hold: false,
            pad_manual_override: None,
            blade_manual_override: None,
            last_blade_rpm: 0,
            last_pad_rpm: 0,
            last_event: "Initialized".into(),
            dgpu_hard_disabled: false,
            stopped_waker_paths: Vec::new(),
            umd_block,
            last_umd_connect_attempt: Some(Instant::now()),
            external_display_on_nvidia: topo.any_display_on_nvidia,
            last_topology_check: Some(Instant::now()),
            wake_tracker: WakeTracker::new(),
            mobile_entered_at: None,
            mobile_stale_notified: false,
        }
    }

    pub fn apply_mode(&mut self, mode: AppMode, lock_override: bool) {
        self.config.active_mode = mode;
        self.manual_override_locked = lock_override;
        self.failsafe_hold = false;
        self.blade_curve_state.reset();
        self.pad_curve_state.reset();
        self.pad_manual_override = None;
        self.blade_manual_override = None;

        // Release UMD lock & reset stale-GPU notification state when leaving Mobile mode
        if mode != AppMode::Mobile {
            self.mobile_entered_at = None;
            self.mobile_stale_notified = false;
            if let Some(client) = &mut self.umd_block {
                client.set_want(false);
            }
        } else if self.mobile_entered_at.is_none() {
            self.mobile_entered_at = Some(Instant::now());
            self.mobile_stale_notified = false;
        }

        // Re-enable RTX 4090 PCIe device if leaving Legacy Mobile Hard-Off
        if mode != AppMode::Mobile && self.dgpu_hard_disabled {
            if let Ok(true) = set_dgpu_pcie_enabled(true) {
                self.dgpu_hard_disabled = false;
                let _ = self.telemetry.reinit_gpu();
            }
        }

        // Relaunch any soft-blocked wakers (e.g. wallpaper64.exe) when leaving Mobile
        if mode != AppMode::Mobile && !self.stopped_waker_paths.is_empty() {
            let paths = std::mem::take(&mut self.stopped_waker_paths);
            let _ = relaunch_dgpu_wakers(&paths);
        }

        match mode {
            AppMode::Mobile => {
                let m = self.config.mobile.clone();
                if let Some(b) = &self.blade {
                    let _ = b.set_perf_mode(m.ec_perf_mode, false);
                    let _ = b.set_keyboard_brightness(m.keyboard_brightness);
                    let _ = b.set_logo_on(m.logo_on);
                }
                if let Some(p) = &self.pad {
                    let _ = p.set_fan_off();
                    self.last_pad_rpm = 0;
                    if m.pad_rgb_off {
                        let _ = p.set_effect(PadRgbEffect::Off, [0, 0, 0]);
                    }
                }
                let _ = set_internal_panel_refresh_hz(m.display_refresh_hz);
                let _ = apply_windows_power_profile(PowerProfileSettings {
                    overlay: m.windows_power_overlay,
                    disable_cpu_boost_on_dc: m.disable_cpu_boost_on_dc,
                    dc_epp_percent: m.dc_epp_percent,
                    force_energy_saver_on_dc: m.force_energy_saver_on_dc,
                    wifi_max_power_saving_on_dc: m.wifi_max_power_saving_on_dc,
                });

                // Soft Layer: gracefully close known dGPU wakers (e.g. wallpaper64.exe)
                let stopped = stop_dgpu_wakers(&m.soft_dgpu_blocklist);
                let mut stopped_names = Vec::with_capacity(stopped.len());
                for s in stopped {
                    stopped_names.push(s.name);
                    if let Some(path) = s.exe_path {
                        if !self.stopped_waker_paths.contains(&path) {
                            self.stopped_waker_paths.push(path);
                        }
                    }
                }

                // Refresh display topology before arming UMD lock
                let topo = query_display_topology();
                self.external_display_on_nvidia = topo.any_display_on_nvidia;
                self.last_topology_check = Some(Instant::now());

                if let Some(client) = &mut self.umd_block {
                    let want = m.enable_umd_block && !self.external_display_on_nvidia;
                    client.set_want(want);
                }

                // Legacy Hard Layer (deprecated opt-in; never enabled by default)
                if m.hard_disable_dgpu && !self.external_display_on_nvidia {
                    if let Ok(true) = set_dgpu_pcie_enabled(false) {
                        self.dgpu_hard_disabled = true;
                    }
                }
                self.last_event = format!(
                    "Switched to Mobile (60Hz, EPP={}%, stopped {:?}, umd_lock={})",
                    m.dc_epp_percent,
                    stopped_names,
                    self.umd_block.as_ref().is_some_and(|c| c.is_wanting())
                );
            }
            AppMode::Work => {
                let w = self.config.work.clone();
                self.apply_active_mode(&w, "Work");
            }
            AppMode::Gaming => {
                let g = self.config.gaming.clone();
                self.apply_active_mode(&g, "Gaming (HyperBoost)");
            }
        }

        self.apply_battery_care();
        let _ = self.config.save();
        info!("{}", self.last_event);
    }

    fn apply_active_mode(&mut self, m: &crate::config::ActiveModeConfig, label: &str) {
        if let Some(b) = &self.blade {
            let manual_fans = matches!(
                m.blade_fan_mode,
                FanControlMode::Curve | FanControlMode::Manual(_)
            );
            let _ = b.set_perf_mode(m.ec_perf_mode, manual_fans);
            if m.ec_perf_mode == PerfMode::Custom {
                let _ = b.set_cpu_boost(m.cpu_boost);
                let _ = b.set_gpu_boost(m.gpu_boost);
            }
            let _ = b.set_keyboard_brightness(m.keyboard_brightness);
            let _ = b.set_logo_on(m.logo_on);
        }
        let _ = set_internal_panel_refresh_hz(m.display_refresh_hz);
        let _ = apply_windows_power_profile(PowerProfileSettings {
            overlay: m.windows_power_overlay,
            disable_cpu_boost_on_dc: false,
            dc_epp_percent: 50,
            force_energy_saver_on_dc: false,
            wifi_max_power_saving_on_dc: false,
        });
        self.apply_lighting();
        self.last_event = format!("Switched to {}", label);
    }

    pub fn apply_battery_care(&mut self) {
        if let Some(b) = &self.blade {
            let enabled =
                self.config.battery_care.enabled && !self.config.battery_care.one_time_full_charge;
            let limit = self.config.battery_care.limit_percent;
            if let Err(e) = b.set_battery_care(enabled, limit) {
                warn!("Failed to apply Battery Care: {}", e);
            }
        }
    }

    pub fn apply_lighting(&mut self) {
        let l = self.config.lighting.clone();
        if let Some(b) = &self.blade {
            let _ = b.set_keyboard_effect(l.keyboard_effect, l.keyboard_color);
        }
        if let Some(p) = &self.pad {
            let _ = p.set_brightness(l.pad_brightness);
            if l.pad_effect != PadRgbEffect::ThermalMeter {
                let _ = p.set_effect(l.pad_effect, l.pad_color);
            }
        }
    }

    pub fn set_lighting_direct(
        &mut self,
        kb_brightness: u8,
        kb_effect: KeyboardEffect,
        kb_color: [u8; 3],
        logo_on: bool,
        pad_effect: PadRgbEffect,
        pad_color: [u8; 3],
        pad_brightness: u8,
    ) {
        self.config.lighting.keyboard_effect = kb_effect;
        self.config.lighting.keyboard_color = kb_color;
        self.config.lighting.pad_effect = pad_effect;
        self.config.lighting.pad_color = pad_color;
        self.config.lighting.pad_brightness = pad_brightness;

        if let Some(b) = &self.blade {
            let _ = b.set_keyboard_brightness(kb_brightness);
            let _ = b.set_logo_on(logo_on);
        }
        self.apply_lighting();
        let _ = self.config.save();
    }

    /// Emergency / shutdown failsafe: revert Blade 18 to EC Auto fans, stop Cooling Pad,
    /// and release any UMD DLL lock so the GPU is never left locked.
    pub fn failsafe_restore(&mut self) {
        warn!("Executing thermal failsafe: restoring Blade Auto fans and stopping Cooling Pad");
        if let Some(client) = &mut self.umd_block {
            client.set_want(false);
        }
        if let Some(b) = &self.blade {
            let _ = b.restore_auto_fans();
        }
        if let Some(p) = &self.pad {
            let _ = p.set_fan_off();
            self.last_pad_rpm = 0;
        }
        self.last_event = "Failsafe restored: Auto fans + Pad Off".into();
    }

    /// IPC RestoreAutoFans: restore Auto fans + Pad Off AND hold them there across
    /// subsequent ticks until the user switches mode, re-enables auto-switch, or sets a manual RPM.
    pub fn enter_failsafe_hold(&mut self) {
        self.pad_manual_override = None;
        self.blade_manual_override = None;
        self.manual_override_locked = true;
        self.failsafe_hold = true;
        self.failsafe_restore();
    }

    /// Called on Windows S0 Modern Standby / S3 resume (`PBT_APMRESUMEAUTOMATIC`).
    pub fn on_system_resume(&mut self) {
        info!("System resumed from sleep: refreshing battery handle, NVML (if awake), and profile");
        self.telemetry.reinit_battery();
        let _ = self.telemetry.reinit_gpu();
        if self.config.reassert_on_resume {
            let mode = self.config.active_mode;
            self.apply_mode(mode, self.manual_override_locked);
        }
    }

    /// Gracefully sends `WM_CLOSE` to non-protected apps holding stale RTX 4090 contexts.
    pub fn close_gpu_processes(&mut self, names: &[String]) -> Vec<String> {
        let signaled = request_graceful_close_processes(names);
        if !signaled.is_empty() {
            self.last_event = format!("Requested close (WM_CLOSE) for {:?}", signaled);
        }
        signaled
    }

    /// Main periodic control tick (runs every `poll_interval_ms`).
    pub fn tick(&mut self) -> DaemonStatus {
        // Use RTD3-quiet NVML backoff in Mobile mode when no external NVIDIA display is attached
        // so GilletteCtl never resets the NVIDIA idle timer or pulls the RTX 4090 into P4.
        let rtd3_quiet_nvml =
            self.config.active_mode == AppMode::Mobile && !self.external_display_on_nvidia;
        let tel = self.telemetry.poll_with_options(rtd3_quiet_nvml);
        let procs = self.telemetry.cached_process_names().to_vec();
        let mut conflicts = detect_conflicts(&procs);

        // Periodically refresh zero-wake display topology (every 5s) to detect external NVIDIA monitors
        let should_check_topo = self
            .last_topology_check
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
        if should_check_topo {
            let topo = query_display_topology();
            if topo.any_display_on_nvidia != self.external_display_on_nvidia {
                info!(
                    "External display on NVIDIA changed: {} -> {}",
                    self.external_display_on_nvidia, topo.any_display_on_nvidia
                );
                self.external_display_on_nvidia = topo.any_display_on_nvidia;
            }
            self.last_topology_check = Some(Instant::now());
        }

        // Periodically try connecting to the opt-in SYSTEM UMD helper if not yet connected
        if self.umd_block.is_none()
            && self
                .last_umd_connect_attempt
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
        {
            self.umd_block = UmdBlockClient::connect();
            self.last_umd_connect_attempt = Some(Instant::now());
        }

        // Track D3 -> D0 wakes on battery for suspect attribution
        if let Some(wake_ev) = self.wake_tracker.observe(
            tel.ac_online,
            tel.gpu.sleeping_d3,
            &tel.gpu.active_processes,
            &procs,
        ) {
            info!(
                "Battery dGPU wake detected (gpu_procs={:?}, new_procs={:?})",
                wake_ev.active_gpu_procs, wake_ev.newly_seen_procs
            );
        }

        // Identify non-protected user apps holding stale RTX 4090 contexts on battery
        let stale_gpu_procs: Vec<String> =
            if !tel.ac_online && !self.external_display_on_nvidia && !tel.gpu.sleeping_d3 {
                tel.gpu
                    .active_processes
                    .iter()
                    .filter(|p| !is_protected_system_gpu_process(p))
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };

        // Reset toast latch when returning to AC or once the GPU successfully reaches D3
        if tel.ac_online || tel.gpu.sleeping_d3 {
            self.mobile_stale_notified = false;
        }

        // Surface a one-shot Windows toast 10 s after entering Mobile on battery if stale apps
        // are still holding the RTX 4090 awake (no external NVIDIA monitor attached).
        if self.config.active_mode == AppMode::Mobile
            && !tel.ac_online
            && !self.external_display_on_nvidia
            && !stale_gpu_procs.is_empty()
            && !self.mobile_stale_notified
            && self
                .mobile_entered_at
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(10))
        {
            self.mobile_stale_notified = true;
            let preview: Vec<&str> = stale_gpu_procs.iter().take(4).map(|s| s.as_str()).collect();
            let extra = stale_gpu_procs.len().saturating_sub(preview.len());
            let list_str = if extra > 0 {
                format!("{} (+{} more)", preview.join(", "), extra)
            } else {
                preview.join(", ")
            };
            let draw_str = if tel.battery.available && tel.battery.discharging {
                format!(" ({:.1} W drain)", tel.battery.rate_w)
            } else {
                String::new()
            };
            send_windows_toast(
                &format!(
                    "{} apps keeping RTX 4090 awake{}",
                    stale_gpu_procs.len(),
                    draw_str
                ),
                &format!(
                    "Save & close or restart on battery: {}. Right-click tray -> Wake Inspector.",
                    list_str
                ),
            );
            info!(
                "Notified user of {} stale GPU process(es): {:?}",
                stale_gpu_procs.len(),
                stale_gpu_procs
            );
        }

        // Surface Blade 18 USB-C PD shadowing quirk (AC=true yet awake GPU capped <100W)
        if tel.ac_online
            && tel.gpu.available
            && !tel.gpu.sleeping_d3
            && tel.gpu.enforced_limit_w > 0.0
            && tel.gpu.enforced_limit_w < 100.0
        {
            conflicts.push(win_platform::conflicts::ConflictWarning {
                name: "USB-C PD Shadowing".into(),
                severity: "HIGH".into(),
                advice: format!(
                    "GPU capped at {:.0} W while AC=true — laptop appears latched on USB-C PD. Briefly unplug USB-C PD to re-handshake the 330 W barrel brick.",
                    tel.gpu.enforced_limit_w
                ),
            });
        }

        // Warn if legacy hard PCIe disable is turned on
        if self.config.mobile.hard_disable_dgpu {
            conflicts.push(win_platform::conflicts::ConflictWarning {
                name: "Legacy Hard dGPU Disable".into(),
                severity: "MEDIUM".into(),
                advice: "Hard PCIe disable removes NVIDIA RTD3 _PR3 management and can increase idle draw by 15-25 W. Prefer UMD DLL Lock instead.".into(),
            });
        }

        // One-time 100% top-up auto-resets once battery reaches 99%
        if self.config.battery_care.one_time_full_charge && tel.battery_pct >= 99 {
            self.config.battery_care.one_time_full_charge = false;
            self.apply_battery_care();
            self.last_event = "One-Time 100% Top-Up complete; Battery Care re-engaged".into();
        }

        // Toggleable Auto-Switching (skipped if user locked a manual override or failsafe hold)
        if self.config.auto_switch_enabled && !self.manual_override_locked && !self.failsafe_hold {
            let desired_mode = self.evaluate_auto_mode(&tel, &procs);
            if desired_mode != self.config.active_mode {
                info!(
                    "Auto-switching mode: {:?} -> {:?}",
                    self.config.active_mode, desired_mode
                );
                self.apply_mode(desired_mode, false);
            }
        }

        // Keep UMD lock synced with live AC, mode, and external NVIDIA display guard
        if let Some(client) = &mut self.umd_block {
            let want = self.config.active_mode == AppMode::Mobile
                && !tel.ac_online
                && self.config.mobile.enable_umd_block
                && !self.external_display_on_nvidia;
            client.set_want(want);
        }

        // Thermal panic guard
        let gpu_temp_for_fan = if tel.gpu.sleeping_d3 {
            0.0
        } else {
            tel.gpu.temp_c
        };
        let combined_temp = tel.cpu_temp_c.max(gpu_temp_for_fan);
        if tel.cpu_temp_c >= PANIC_CPU_TEMP_C || gpu_temp_for_fan >= PANIC_GPU_TEMP_C {
            error!(
                "THERMAL PANIC (CPU {:.1}C / GPU {:.1}C): forcing max cooling!",
                tel.cpu_temp_c, gpu_temp_for_fan
            );
            if let Some(p) = &self.pad {
                if let Ok(rpm) = p.set_rpm(PAD_MAX_RPM) {
                    self.last_pad_rpm = rpm;
                }
            }
            if let Some(b) = &self.blade {
                let _ = b.restore_auto_fans();
            }
            self.last_event = format!(
                "Thermal Panic Guard active (CPU {:.0}C / GPU {:.0}C)",
                tel.cpu_temp_c, gpu_temp_for_fan
            );
        } else if self.failsafe_hold {
            if let Some(b) = &self.blade {
                if let Ok(rpm) = b.get_fan_rpm() {
                    self.last_blade_rpm = rpm;
                }
            }
        } else {
            self.drive_fans(combined_temp);
        }

        // Update Cooling Pad live ThermalMeter LEDs when active (and not in Mobile mode)
        if self.config.active_mode != AppMode::Mobile
            && self.config.lighting.pad_effect == PadRgbEffect::ThermalMeter
        {
            if let Some(p) = &self.pad {
                let _ = p.render_thermal_meter(combined_temp);
            }
        }

        let status = DaemonStatus {
            active_mode: self.config.active_mode,
            auto_switch_enabled: self.config.auto_switch_enabled,
            manual_override_locked: self.manual_override_locked,
            blade_connected: self.blade.is_some(),
            pad_connected: self.pad.is_some(),
            blade_fan_rpm: self.last_blade_rpm,
            pad_fan_rpm: self.last_pad_rpm,
            battery_care_enabled: self.config.battery_care.enabled,
            battery_care_limit: self.config.battery_care.limit_percent,
            one_time_full_charge: self.config.battery_care.one_time_full_charge,
            hard_disable_dgpu: self.config.mobile.hard_disable_dgpu,
            umd_block_enabled: self.config.mobile.enable_umd_block,
            umd_block_helper_connected: self.umd_block.is_some(),
            umd_block_wanted: self.umd_block.as_ref().is_some_and(|c| c.is_wanting()),
            umd_block_active: self.umd_block.as_ref().is_some_and(|c| c.is_holding()),
            external_display_on_nvidia: self.external_display_on_nvidia,
            recent_wakes: self.wake_tracker.recent_wakes(),
            wake_suspects: self.wake_tracker.top_suspects(5),
            stale_gpu_procs,
            telemetry: tel,
            conflicts,
            last_event: self.last_event.clone(),
            updated_at_iso: Utc::now().to_rfc3339(),
        };

        let _ = write_yasb_status(&status);
        status
    }

    fn evaluate_auto_mode(&self, tel: &telemetry::SystemTelemetry, procs: &[String]) -> AppMode {
        let low_watt_pd = tel.gpu.available
            && !tel.gpu.sleeping_d3
            && tel.gpu.enforced_limit_w > 0.0
            && tel.gpu.enforced_limit_w < 100.0;
        if (!tel.ac_online || low_watt_pd) && self.config.auto_switch.switch_to_mobile_on_battery {
            return AppMode::Mobile;
        }
        if tel.ac_online && self.config.auto_switch.switch_to_gaming_on_game {
            let lower_procs: Vec<String> = procs.iter().map(|s| s.to_ascii_lowercase()).collect();
            for gp in &self.config.auto_switch.game_processes {
                let g = gp.to_ascii_lowercase();
                if lower_procs.iter().any(|p| p == &g) {
                    return AppMode::Gaming;
                }
            }
        }
        if tel.ac_online && self.config.auto_switch.switch_to_work_on_ac {
            return AppMode::Work;
        }
        self.config.active_mode
    }

    fn drive_fans(&mut self, combined_temp: f32) {
        // Cooling Pad control
        if let Some(manual_rpm) = self.pad_manual_override {
            if let Some(p) = &self.pad {
                if let Ok(q) = p.set_rpm(manual_rpm) {
                    self.last_pad_rpm = q;
                }
            }
        } else {
            let target_pad = match self.config.active_mode {
                AppMode::Mobile => Some(0),
                AppMode::Work => match self.config.work.cooling_pad_mode {
                    FanControlMode::Curve => Some(
                        self.pad_curve_state
                            .update(combined_temp, &self.config.work.cooling_pad_curve),
                    ),
                    FanControlMode::Manual(r) => Some(r),
                    FanControlMode::Off => Some(0),
                    FanControlMode::Auto => None,
                },
                AppMode::Gaming => match self.config.gaming.cooling_pad_mode {
                    FanControlMode::Curve => Some(
                        self.pad_curve_state
                            .update(combined_temp, &self.config.gaming.cooling_pad_curve),
                    ),
                    FanControlMode::Manual(r) => Some(r),
                    FanControlMode::Off => Some(0),
                    FanControlMode::Auto => None,
                },
            };
            if let (Some(rpm), Some(p)) = (target_pad, &self.pad) {
                // In Mobile mode, avoid redundant HID writes when pad is already at 0 RPM
                if !(self.config.active_mode == AppMode::Mobile && rpm == 0 && self.last_pad_rpm == 0)
                {
                    if let Ok(q) = p.set_rpm(rpm) {
                        self.last_pad_rpm = q;
                    }
                }
            }
        }

        // Blade 18 internal fan control
        if let Some(manual_rpm) = self.blade_manual_override {
            if let Some(b) = &self.blade {
                if let Ok(q) = b.set_fan_rpm(manual_rpm) {
                    self.last_blade_rpm = q;
                }
            }
        } else {
            let target_blade = match self.config.active_mode {
                AppMode::Mobile => None,
                AppMode::Work => match self.config.work.blade_fan_mode {
                    FanControlMode::Curve => Some(
                        self.blade_curve_state
                            .update(combined_temp, &self.config.work.blade_fan_curve),
                    ),
                    FanControlMode::Manual(r) => Some(r),
                    _ => None,
                },
                AppMode::Gaming => match self.config.gaming.blade_fan_mode {
                    FanControlMode::Curve => Some(
                        self.blade_curve_state
                            .update(combined_temp, &self.config.gaming.blade_fan_curve),
                    ),
                    FanControlMode::Manual(r) => Some(r),
                    _ => None,
                },
            };
            if let (Some(rpm), Some(b)) = (target_blade, &self.blade) {
                if let Ok(q) = b.set_fan_rpm(rpm) {
                    self.last_blade_rpm = q;
                }
            } else if let Some(b) = &self.blade {
                // Skip periodic EC HID fan RPM read in Mobile mode to save USB/EC wake power
                let skip_poll = self.config.active_mode == AppMode::Mobile
                    && self.config.mobile.skip_ec_fan_poll_in_mobile;
                if !skip_poll {
                    if let Ok(rpm) = b.get_fan_rpm() {
                        self.last_blade_rpm = rpm;
                    }
                }
            }
        }
    }
}

impl Drop for BladeController {
    fn drop(&mut self) {
        self.failsafe_restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use razer_hid::transport::MockTransport;
    use razer_hid::{BLADE_18_2023_PID, COOLING_PAD_PID, RAZER_VID};
    use std::sync::Arc;

    #[test]
    fn mode_switching_and_failsafe_on_mock_hardware() {
        let blade_mock = Arc::new(MockTransport::new(RAZER_VID, BLADE_18_2023_PID));
        let pad_mock = Arc::new(MockTransport::new(RAZER_VID, COOLING_PAD_PID));
        let mut ctrl = BladeController::new(
            GilletteCtlConfig::default(),
            Some(Blade18Device::new(blade_mock)),
            Some(CoolingPadDevice::new(pad_mock.clone())),
        );

        ctrl.apply_mode(AppMode::Gaming, true);
        assert_eq!(ctrl.config.active_mode, AppMode::Gaming);

        ctrl.apply_mode(AppMode::Mobile, true);
        assert_eq!(ctrl.config.active_mode, AppMode::Mobile);
        assert_eq!(*pad_mock.fan_rpm_echo.lock().unwrap(), 0);

        ctrl.failsafe_restore();
        assert_eq!(*pad_mock.fan_rpm_echo.lock().unwrap(), 0);
    }

    #[test]
    fn failsafe_hold_prevents_tick_from_reramping_fans() {
        let blade_mock = Arc::new(MockTransport::new(RAZER_VID, BLADE_18_2023_PID));
        let pad_mock = Arc::new(MockTransport::new(RAZER_VID, COOLING_PAD_PID));
        let mut ctrl = BladeController::new(
            GilletteCtlConfig::default(),
            Some(Blade18Device::new(blade_mock)),
            Some(CoolingPadDevice::new(pad_mock.clone())),
        );

        ctrl.apply_mode(AppMode::Gaming, true);
        ctrl.enter_failsafe_hold();
        let st = ctrl.tick();
        assert!(ctrl.failsafe_hold);
        assert_eq!(st.pad_fan_rpm, 0);
        assert_eq!(*pad_mock.fan_rpm_echo.lock().unwrap(), 0);

        // Switching mode explicitly releases failsafe_hold
        ctrl.apply_mode(AppMode::Work, true);
        assert!(!ctrl.failsafe_hold);
    }
}
