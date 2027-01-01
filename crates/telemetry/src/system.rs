//! System CPU, RAM, AC/Battery IOCTL, and zero-wake dGPU telemetry polling.

use crate::battery::BatteryReader;
use crate::nvml::NvmlMonitor;
use crate::{GpuTelemetry, SystemTelemetry};
use std::time::{Duration, Instant};
use sysinfo::{Components, Pid, ProcessesToUpdate, System};
use win_platform::dgpu::enumerate_pids;
use win_platform::dgpu_power::{read_nvidia_gpu_power_state, DgpuPowerState};

/// Grace period in RTD3-quiet mode before touching NVML on a newly seen `D0` state.
/// Lets transient Optimus/OS wakes drop straight back into `D3` without resetting the timer.
const QUIET_NVML_GRACE: Duration = Duration::from_secs(12);
/// Minimum cooldown between NVML probes while in RTD3-quiet mode (Mobile / battery).
const QUIET_NVML_COOLDOWN: Duration = Duration::from_secs(30);

pub struct TelemetryCollector {
    sys: System,
    components: Components,
    nvml: NvmlMonitor,
    battery: BatteryReader,
    smoothed_cpu_temp: f32,
    last_pid_hash: u64,
    cached_proc_names: Vec<String>,
    tick_counter: u64,
    d0_since: Option<Instant>,
    last_quiet_nvml_poll: Option<Instant>,
    last_gpu_snapshot: GpuTelemetry,
}

impl TelemetryCollector {
    pub fn new() -> Self {
        let mut sys = System::new_all();
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let components = Components::new_with_refreshed_list();
        let cached_proc_names = sys
            .processes()
            .values()
            .map(|p| p.name().to_string_lossy().into_owned())
            .collect();
        Self {
            sys,
            components,
            nvml: NvmlMonitor::new(),
            battery: BatteryReader::new(),
            smoothed_cpu_temp: 50.0,
            last_pid_hash: 0,
            cached_proc_names,
            tick_counter: 0,
            d0_since: None,
            last_quiet_nvml_poll: None,
            last_gpu_snapshot: GpuTelemetry::default(),
        }
    }

    /// Re-initializes NVML safely only if the dGPU is confirmed in `AwakeD0` (never wakes D3/Unknown).
    pub fn reinit_gpu(&self) -> bool {
        let pnp = read_nvidia_gpu_power_state();
        if !pnp.is_awake() {
            self.nvml.shutdown();
            return false;
        }
        self.nvml.try_init()
    }

    /// Reopens the ACPI battery IOCTL handle (called after sleep/resume).
    pub fn reinit_battery(&mut self) {
        let _ = self.battery.reopen();
    }

    /// Returns cached process names updated only when `poll()` actually refreshes processes
    /// (on PID-set hash change or every 10th tick), preserving battery savings.
    pub fn cached_process_names(&self) -> &[String] {
        &self.cached_proc_names
    }

    pub fn running_process_names(&mut self) -> Vec<String> {
        self.sys.refresh_processes(ProcessesToUpdate::All, true);
        let names: Vec<String> = self
            .sys
            .processes()
            .values()
            .map(|p| p.name().to_string_lossy().into_owned())
            .collect();
        self.cached_proc_names = names.clone();
        names
    }

    pub fn poll(&mut self) -> SystemTelemetry {
        self.poll_with_options(false)
    }

    /// Polls system telemetry. When `rtd3_quiet_nvml` is true (Mobile mode / battery with no
    /// external NVIDIA display), avoids polling NVML every tick so transient wakes can drop
    /// straight back into RTD3 `D3` sleep without GilletteCtl resetting the idle timer.
    pub fn poll_with_options(&mut self, rtd3_quiet_nvml: bool) -> SystemTelemetry {
        self.tick_counter = self.tick_counter.wrapping_add(1);
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        self.components.refresh(true);

        // Zero-wake PnP D-state check BEFORE touching NVML.
        // Strict: ONLY treat confirmed `AwakeD0` as awake (never wake on Unknown/LowPowerOther).
        let pnp_gpu = read_nvidia_gpu_power_state();
        let gpu_awake = pnp_gpu.is_awake();
        let power_state_label = match pnp_gpu {
            DgpuPowerState::AwakeD0 => "D0 (Awake)",
            DgpuPowerState::AsleepD3 => "D3 (Asleep)",
            DgpuPowerState::LowPowerOther(_) => "D1/D2 (Low Power)",
            DgpuPowerState::Unknown => "Unknown",
        };

        let now = Instant::now();
        if gpu_awake {
            self.d0_since.get_or_insert(now);
        } else {
            self.d0_since = None;
            self.last_quiet_nvml_poll = None;
        }

        // Fast PID-set hash peek via K32EnumProcesses so we only trigger a full
        // sysinfo process sweep when processes actually spawn/exit or every 10th tick.
        let pids = enumerate_pids();
        let pid_hash = hash_pids(&pids);
        let should_refresh_procs =
            self.tick_counter == 1 || self.tick_counter % 10 == 0 || pid_hash != self.last_pid_hash;
        if should_refresh_procs && (gpu_awake || self.tick_counter == 1 || self.tick_counter % 10 == 0)
        {
            self.sys.refresh_processes(ProcessesToUpdate::All, true);
            self.last_pid_hash = pid_hash;
            self.cached_proc_names = self
                .sys
                .processes()
                .values()
                .map(|p| p.name().to_string_lossy().into_owned())
                .collect();
        }

        let cpu_usage_pct = self.sys.global_cpu_usage();
        let ram_used_gib = self.sys.used_memory() as f32 / (1024.0 * 1024.0 * 1024.0);
        let ram_total_gib = self.sys.total_memory() as f32 / (1024.0 * 1024.0 * 1024.0);

        let sensor_temp = self
            .components
            .iter()
            .filter_map(|c| {
                let lbl = c.label().to_ascii_lowercase();
                if lbl.contains("cpu")
                    || lbl.contains("package")
                    || lbl.contains("core")
                    || lbl.contains("tz")
                {
                    c.temperature()
                } else {
                    None
                }
            })
            .fold(None::<f32>, |acc, t| Some(acc.map_or(t, |a| a.max(t))));

        let sys_ref = &self.sys;
        let gpu = if !gpu_awake {
            let g = self
                .nvml
                .poll_if_awake(false, power_state_label, &|_| None);
            self.last_gpu_snapshot = g.clone();
            g
        } else if rtd3_quiet_nvml {
            let d0_long_enough = self
                .d0_since
                .is_some_and(|t| now.duration_since(t) >= QUIET_NVML_GRACE);
            let cooldown_elapsed = self
                .last_quiet_nvml_poll
                .is_none_or(|t| now.duration_since(t) >= QUIET_NVML_COOLDOWN);
            if d0_long_enough && cooldown_elapsed {
                let g = self.nvml.poll_if_awake(true, power_state_label, &|pid| {
                    sys_ref
                        .process(Pid::from_u32(pid))
                        .map(|p| p.name().to_string_lossy().into_owned())
                });
                // Immediately release NVML handle after the single sample so RTD3 can sleep!
                self.nvml.shutdown();
                self.last_quiet_nvml_poll = Some(now);
                self.last_gpu_snapshot = g.clone();
                g
            } else {
                // Keep NVML shut down during grace/cooldown; report honest D0 PnP state
                self.nvml.shutdown();
                let mut g = self.last_gpu_snapshot.clone();
                g.sleeping_d3 = false;
                g.power_state = if !d0_long_enough {
                    "D0 (Settling)".to_string()
                } else {
                    "D0 (Quiet Backoff)".to_string()
                };
                g
            }
        } else {
            let g = self.nvml.poll_if_awake(true, power_state_label, &|pid| {
                sys_ref
                    .process(Pid::from_u32(pid))
                    .map(|p| p.name().to_string_lossy().into_owned())
            });
            self.last_gpu_snapshot = g.clone();
            g
        };

        let gpu_heat_floor = if gpu.sleeping_d3 {
            0.0
        } else {
            gpu.temp_c * 0.92
        };
        let raw_cpu_temp = sensor_temp.unwrap_or_else(|| {
            // Safe thermal floor estimate when HVCI/non-admin hides MSR/ACPI temp:
            // tracks CPU utilization + chassis heat coupling from GPU (0 when GPU is D3).
            (42.0 + cpu_usage_pct * 0.45).max(gpu_heat_floor)
        });
        self.smoothed_cpu_temp = self.smoothed_cpu_temp * 0.7 + raw_cpu_temp * 0.3;

        let (ac_online, battery_pct) = read_power_status();
        let battery = self.battery.poll();

        SystemTelemetry {
            cpu_usage_pct,
            cpu_temp_c: self.smoothed_cpu_temp,
            ram_used_gib,
            ram_total_gib,
            ac_online,
            battery_pct,
            battery,
            gpu,
        }
    }
}

fn hash_pids(pids: &[u32]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &p in pids {
        h ^= p as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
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
