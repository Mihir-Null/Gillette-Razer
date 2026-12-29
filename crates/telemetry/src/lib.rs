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
pub struct SystemTelemetry {
    pub cpu_usage_pct: f32,
    pub cpu_temp_c: f32,
    pub ram_used_gib: f32,
    pub ram_total_gib: f32,
    pub ac_online: bool,
    pub battery_pct: u8,
    pub gpu: GpuTelemetry,
}
