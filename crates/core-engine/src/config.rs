//! Persistent TOML configuration schema for Gillette-Razer.

use anyhow::Result;
use directories::ProjectDirs;
use razer_hid::blade18::{CpuBoost, GpuBoost, KeyboardEffect, PerfMode};
use razer_hid::cooling_pad::PadRgbEffect;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use win_platform::power::WindowsPowerOverlay;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppMode {
    Mobile,
    Work,
    Gaming,
}

impl std::fmt::Display for AppMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AppMode::Mobile => write!(f, "Mobile"),
            AppMode::Work => write!(f, "Work"),
            AppMode::Gaming => write!(f, "Gaming"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FanControlMode {
    Auto,
    Curve,
    Manual(u16),
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CurveConfig {
    pub hysteresis_up_c: f32,
    pub hysteresis_down_c: f32,
    pub max_step_rpm_per_tick: u16,
    pub smoothing_alpha: f32,
    /// Ordered `(temp_c, target_rpm)` pairs.
    pub points: Vec<(f32, u16)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatteryCareConfig {
    pub enabled: bool,
    pub limit_percent: u8,
    pub one_time_full_charge: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoSwitchConfig {
    pub switch_to_mobile_on_battery: bool,
    pub switch_to_work_on_ac: bool,
    pub switch_to_gaming_on_game: bool,
    pub game_processes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MobileModeConfig {
    pub ec_perf_mode: PerfMode,
    pub cpu_boost: CpuBoost,
    pub gpu_boost: GpuBoost,
    pub blade_fan_mode: FanControlMode,
    pub cooling_pad_mode: FanControlMode,
    pub display_refresh_hz: u32,
    pub windows_power_overlay: WindowsPowerOverlay,
    pub disable_cpu_boost_on_dc: bool,
    pub keyboard_brightness: u8,
    pub logo_on: bool,
    pub pad_rgb_off: bool,
    pub soft_dgpu_blocklist: Vec<String>,
    pub hard_disable_dgpu: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveModeConfig {
    pub ec_perf_mode: PerfMode,
    pub cpu_boost: CpuBoost,
    pub gpu_boost: GpuBoost,
    pub blade_fan_mode: FanControlMode,
    pub cooling_pad_mode: FanControlMode,
    pub display_refresh_hz: u32,
    pub windows_power_overlay: WindowsPowerOverlay,
    pub keyboard_brightness: u8,
    pub logo_on: bool,
    pub cooling_pad_curve: CurveConfig,
    pub blade_fan_curve: CurveConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LightingConfig {
    pub keyboard_effect: KeyboardEffect,
    pub keyboard_color: [u8; 3],
    pub pad_effect: PadRgbEffect,
    pub pad_color: [u8; 3],
    pub pad_brightness: u8,
    pub lights_always_on: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyboardPreset {
    pub name: String,
    pub color: [u8; 3],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GilletteRazerConfig {
    pub active_mode: AppMode,
    pub auto_switch_enabled: bool,
    pub reassert_on_resume: bool,
    pub poll_interval_ms: u64,
    pub ipc_port: u16,
    pub battery_care: BatteryCareConfig,
    pub auto_switch: AutoSwitchConfig,
    pub mobile: MobileModeConfig,
    pub work: ActiveModeConfig,
    pub gaming: ActiveModeConfig,
    pub lighting: LightingConfig,
    pub keyboard_presets: Vec<KeyboardPreset>,
}

impl Default for GilletteRazerConfig {
    fn default() -> Self {
        Self {
            active_mode: AppMode::Work,
            auto_switch_enabled: true,
            reassert_on_resume: true,
            poll_interval_ms: 1500,
            ipc_port: 48490,
            battery_care: BatteryCareConfig {
                enabled: true,
                limit_percent: 80,
                one_time_full_charge: false,
            },
            auto_switch: AutoSwitchConfig {
                switch_to_mobile_on_battery: true,
                switch_to_work_on_ac: true,
                switch_to_gaming_on_game: true,
                game_processes: vec![
                    "factorio.exe".into(),
                    "mtga.exe".into(),
                    "javaw.exe".into(),
                    "eldenring.exe".into(),
                    "cyberpunk2077.exe".into(),
                ],
            },
            mobile: MobileModeConfig {
                ec_perf_mode: PerfMode::Silent,
                cpu_boost: CpuBoost::Low,
                gpu_boost: GpuBoost::Low,
                blade_fan_mode: FanControlMode::Auto,
                cooling_pad_mode: FanControlMode::Off,
                display_refresh_hz: 60,
                windows_power_overlay: WindowsPowerOverlay::BestPowerEfficiency,
                disable_cpu_boost_on_dc: true,
                keyboard_brightness: 0,
                logo_on: false,
                pad_rgb_off: true,
                soft_dgpu_blocklist: vec![
                    "wallpaper64.exe".into(),
                    "wallpaper32.exe".into(),
                    "NVIDIA Overlay.exe".into(),
                ],
                hard_disable_dgpu: false,
            },
            work: ActiveModeConfig {
                ec_perf_mode: PerfMode::Custom,
                cpu_boost: CpuBoost::High,
                gpu_boost: GpuBoost::Medium,
                blade_fan_mode: FanControlMode::Curve,
                cooling_pad_mode: FanControlMode::Curve,
                display_refresh_hz: 240,
                windows_power_overlay: WindowsPowerOverlay::Balanced,
                keyboard_brightness: 35,
                logo_on: true,
                cooling_pad_curve: CurveConfig {
                    hysteresis_up_c: 2.5,
                    hysteresis_down_c: 3.5,
                    max_step_rpm_per_tick: 150,
                    smoothing_alpha: 0.25,
                    points: vec![
                        (35.0, 650),
                        (55.0, 950),
                        (70.0, 1400),
                        (80.0, 2100),
                        (88.0, 2800),
                    ],
                },
                blade_fan_curve: CurveConfig {
                    hysteresis_up_c: 3.0,
                    hysteresis_down_c: 4.0,
                    max_step_rpm_per_tick: 200,
                    smoothing_alpha: 0.20,
                    points: vec![
                        (45.0, 3200),
                        (68.0, 3400),
                        (78.0, 3900),
                        (86.0, 4500),
                        (93.0, 5100),
                    ],
                },
            },
            gaming: ActiveModeConfig {
                ec_perf_mode: PerfMode::Custom,
                cpu_boost: CpuBoost::Boost,
                gpu_boost: GpuBoost::High,
                blade_fan_mode: FanControlMode::Curve,
                cooling_pad_mode: FanControlMode::Curve,
                display_refresh_hz: 240,
                windows_power_overlay: WindowsPowerOverlay::BestPerformance,
                keyboard_brightness: 80,
                logo_on: true,
                cooling_pad_curve: CurveConfig {
                    hysteresis_up_c: 2.0,
                    hysteresis_down_c: 2.0,
                    max_step_rpm_per_tick: 300,
                    smoothing_alpha: 0.40,
                    points: vec![
                        (20.0, 1000),
                        (60.0, 1800),
                        (72.0, 2600),
                        (80.0, 3200),
                    ],
                },
                blade_fan_curve: CurveConfig {
                    hysteresis_up_c: 2.5,
                    hysteresis_down_c: 3.5,
                    max_step_rpm_per_tick: 250,
                    smoothing_alpha: 0.30,
                    points: vec![
                        (45.0, 3400),
                        (65.0, 4000),
                        (76.0, 4500),
                        (83.0, 4800),
                        (92.0, 5200),
                    ],
                },
            },
            lighting: LightingConfig {
                keyboard_effect: KeyboardEffect::Static,
                keyboard_color: [68, 214, 44],
                pad_effect: PadRgbEffect::ThermalMeter,
                pad_color: [68, 214, 44],
                pad_brightness: 180,
                lights_always_on: false,
            },
            keyboard_presets: vec![
                KeyboardPreset { name: "White".into(), color: [255, 255, 255] },
                KeyboardPreset { name: "Razer Green".into(), color: [68, 214, 44] },
                KeyboardPreset { name: "Red".into(), color: [255, 0, 0] },
                KeyboardPreset { name: "Blue".into(), color: [0, 80, 255] },
                KeyboardPreset { name: "Purple".into(), color: [128, 0, 255] },
                KeyboardPreset { name: "Sunset".into(), color: [255, 110, 40] },
                KeyboardPreset { name: "Ocean".into(), color: [0, 180, 255] },
            ],
        }
    }
}

pub fn config_path() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata)
                .join("gillette-razer")
                .join("config.toml");
        }
    }
    if let Some(dirs) = ProjectDirs::from("io", "gilletterazer", "gillette-razer") {
        dirs.config_dir().join("config.toml")
    } else {
        PathBuf::from("gillette-razer.toml")
    }
}

pub fn status_json_path() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local)
                .join("gillette-razer")
                .join("status.json");
        }
    }
    if let Some(dirs) = ProjectDirs::from("io", "gilletterazer", "gillette-razer") {
        dirs.data_local_dir().join("status.json")
    } else {
        PathBuf::from("status.json")
    }
}

impl GilletteRazerConfig {
    pub fn load_or_create() -> Result<Self> {
        let path = config_path();
        if path.exists() {
            let text = std::fs::read_to_string(&path)?;
            Ok(toml::from_str(&text)?)
        } else {
            let cfg = Self::default();
            cfg.save()?;
            Ok(cfg)
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = config_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self)?;
        std::fs::write(&path, text)?;
        Ok(())
    }
}
