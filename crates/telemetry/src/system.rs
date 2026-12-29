//! System CPU, RAM, AC/Battery, and combined telemetry polling.

use crate::nvml::NvmlMonitor;
use crate::SystemTelemetry;
use sysinfo::{Components, Pid, ProcessesToUpdate, System};

pub struct TelemetryCollector {
    sys: System,
    components: Components,
    nvml: NvmlMonitor,
    smoothed_cpu_temp: f32,
}

impl TelemetryCollector {
    pub fn new() -> Self {
        let mut sys = System::new_all();
        sys.refresh_all();
        let components = Components::new_with_refreshed_list();
        Self {
            sys,
            components,
            nvml: NvmlMonitor::new(),
            smoothed_cpu_temp: 50.0,
        }
    }

    pub fn reinit_gpu(&self) -> bool {
        self.nvml.try_init()
    }

    pub fn running_process_names(&mut self) -> Vec<String> {
        self.sys.refresh_processes(ProcessesToUpdate::All, true);
        self.sys
            .processes()
            .values()
            .map(|p| p.name().to_string_lossy().into_owned())
            .collect()
    }

    pub fn poll(&mut self) -> SystemTelemetry {
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        self.sys.refresh_processes(ProcessesToUpdate::All, true);
        self.components.refresh(true);

        let cpu_usage_pct = self.sys.global_cpu_usage();
        let ram_used_gib = self.sys.used_memory() as f32 / (1024.0 * 1024.0 * 1024.0);
        let ram_total_gib = self.sys.total_memory() as f32 / (1024.0 * 1024.0 * 1024.0);

        // Read CPU thermal sensor if exposed; otherwise estimate conservatively from load + GPU chassis heat
        let sensor_temp = self
            .components
            .iter()
            .filter_map(|c| {
                let lbl = c.label().to_ascii_lowercase();
                if lbl.contains("cpu") || lbl.contains("package") || lbl.contains("core") || lbl.contains("tz") {
                    c.temperature()
                } else {
                    None
                }
            })
            .fold(None::<f32>, |acc, t| Some(acc.map_or(t, |a| a.max(t))));

        let sys_ref = &self.sys;
        let gpu = self.nvml.poll(&|pid| {
            sys_ref
                .process(Pid::from_u32(pid))
                .map(|p| p.name().to_string_lossy().into_owned())
        });

        let raw_cpu_temp = sensor_temp.unwrap_or_else(|| {
            // Safe thermal floor estimate when HVCI/non-admin hides MSR/ACPI temp:
            // tracks CPU utilization + chassis heat coupling from GPU.
            (42.0 + cpu_usage_pct * 0.45).max(gpu.temp_c * 0.92)
        });
        self.smoothed_cpu_temp = self.smoothed_cpu_temp * 0.7 + raw_cpu_temp * 0.3;

        let (ac_online, battery_pct) = read_power_status();

        SystemTelemetry {
            cpu_usage_pct,
            cpu_temp_c: self.smoothed_cpu_temp,
            ram_used_gib,
            ram_total_gib,
            ac_online,
            battery_pct,
            gpu,
        }
    }
}

impl Default for TelemetryCollector {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
fn read_power_status() -> (bool, u8) {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    unsafe {
        let mut sps: SYSTEM_POWER_STATUS = std::mem::zeroed();
        if GetSystemPowerStatus(&mut sps) != 0 {
            let ac = sps.ACLineStatus == 1;
            let pct = if sps.BatteryLifePercent <= 100 {
                sps.BatteryLifePercent
            } else {
                100
            };
            return (ac, pct);
        }
    }
    (true, 100)
}

#[cfg(not(windows))]
fn read_power_status() -> (bool, u8) {
    (true, 80)
}
