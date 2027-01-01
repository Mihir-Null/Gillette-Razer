pub mod battery;
pub mod nvml;
pub mod system;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ThrottleFlags {
    pub sw_power_cap: bool,
    pub sw_thermal_slowdown: bool,
    pub hw_thermal_slowdown: bool,
    pub hw_power_brake: bool,
    pub gpu_idle: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GpuTelemetry {
    pub available: bool,
    /// True when Windows PnP `DEVPKEY_Device_PowerData` confirms the dGPU is in RTD3 D3 sleep.
    /// When true, NVML was intentionally NOT polled so the GPU stays asleep at 0 W.
    #[serde(default)]
    pub sleeping_d3: bool,
    /// Human-readable PnP D-state: "D0 (Awake)", "D3 (Asleep)", or "Unknown".
    #[serde(default)]
    pub power_state: String,
    pub name: String,
    pub temp_c: f32,
    pub power_w: f32,
    pub enforced_limit_w: f32,
    pub pstate: u32,
    pub gpu_util_pct: u32,
    pub vram_used_mib: u64,
    pub vram_total_mib: u64,
    pub throttle: ThrottleFlags,
    pub active_processes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BatteryTelemetry {
    pub available: bool,
    /// Positive when discharging (drain in W), negative when charging, 0 when full/idle.
    pub rate_w: f32,
    pub discharging: bool,
    pub charging: bool,
    /// Raw values reported by Windows/EC before slope-sanity correction.
    #[serde(default)]
    pub raw_rate_w: f32,
    #[serde(default)]
    pub raw_charging: bool,
    #[serde(default)]
    pub raw_discharging: bool,
    /// True when the slope sanity guard detected EC claiming `BATTERY_CHARGING`
    /// while `remaining_wh` actually dropped (weak USB-C PD handshake).
    #[serde(default)]
    pub ec_sign_inverted: bool,
    /// Actual measured net battery energy delta over the last 12 s window in W
    /// (positive = gaining Wh, negative = losing Wh).
    #[serde(default)]
    pub measured_net_w: Option<f32>,
    pub voltage_v: f32,
    pub remaining_wh: f32,
    pub full_charge_wh: f32,
    pub design_wh: f32,
    /// Battery health = (full_charge_wh / design_wh) * 100.
    pub health_pct: f32,
    pub cycle_count: u32,
    /// Estimated remaining runtime in minutes while discharging (None when charging/full).
    pub est_runtime_mins: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SystemTelemetry {
    pub cpu_usage_pct: f32,
    pub cpu_temp_c: f32,
    pub ram_used_gib: f32,
    pub ram_total_gib: f32,
    pub ac_online: bool,
    pub battery_pct: u8,
    #[serde(default)]
    pub battery: BatteryTelemetry,
    pub gpu: GpuTelemetry,
}
