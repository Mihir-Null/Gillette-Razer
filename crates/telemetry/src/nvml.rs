//! Dynamic runtime loader for `nvml.dll` with zero-wake D3 gating and sleep/resume recovery.
//!
//! No CUDA SDK is required at build time: `nvml.dll` ships with the NVIDIA Windows driver
//! in `%SystemRoot%\System32\nvml.dll`.
//!
//! CRITICAL ZERO-WAKE GUARANTEE (v0.2):
//! `NvmlMonitor` NEVER initializes or queries `nvml.dll` when the caller reports that
//! Windows PnP `DEVPKEY_Device_PowerData` shows the dGPU in RTD3 D3 sleep. Calling any
//! NVML API while the GPU is in D3 wakes the RTX 4090 die for several seconds (~20–30 W).

use crate::{GpuTelemetry, ThrottleFlags};
use libloading::Library;
use std::ffi::{c_char, c_uint, c_ulonglong, c_void, CStr};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tracing::{debug, warn};

type NvmlReturn = c_uint;
type NvmlDevice = *mut c_void;

const NVML_SUCCESS: NvmlReturn = 0;
const NVML_ERROR_INSUFFICIENT_SIZE: NvmlReturn = 7;
const NVML_TEMPERATURE_GPU: c_uint = 0;
const NVML_INITIAL_PROC_CAP: usize = 64;
const NVML_MAX_PROC_CAP: usize = 512;

// NVML Clocks Throttle / Event Reason bitmasks
const REASON_GPU_IDLE: u64 = 0x0000_0000_0000_0001;
const REASON_SW_POWER_CAP: u64 = 0x0000_0000_0000_0004;
const REASON_SW_THERMAL_SLOWDOWN: u64 = 0x0000_0000_0000_0020;
const REASON_HW_THERMAL_SLOWDOWN: u64 = 0x0000_0000_0000_0040;
const REASON_HW_POWER_BRAKE: u64 = 0x0000_0000_0000_0080;

#[repr(C)]
#[derive(Default)]
struct NvmlUtilization {
    gpu: c_uint,
    memory: c_uint,
}

#[repr(C)]
#[derive(Default)]
struct NvmlMemory {
    total: c_ulonglong,
    free: c_ulonglong,
    used: c_ulonglong,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvmlProcessInfo {
    pid: c_uint,
    used_gpu_memory: c_ulonglong,
    gpu_instance_id: c_uint,
    compute_instance_id: c_uint,
}

struct NvmlState {
    _lib: Library,
    initialized: bool,
    device: NvmlDevice,
    shutdown_fn: unsafe extern "C" fn() -> NvmlReturn,
    get_name_fn: unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> NvmlReturn,
    get_temp_fn: unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn,
    get_power_fn: unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn,
    get_enforced_limit_fn: unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn,
    get_pstate_fn: unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn,
    get_util_fn: unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> NvmlReturn,
    get_mem_fn: unsafe extern "C" fn(NvmlDevice, *mut NvmlMemory) -> NvmlReturn,
    get_throttle_fn: Option<unsafe extern "C" fn(NvmlDevice, *mut c_ulonglong) -> NvmlReturn>,
    get_graphics_procs_fn:
        Option<unsafe extern "C" fn(NvmlDevice, *mut c_uint, *mut NvmlProcessInfo) -> NvmlReturn>,
    get_compute_procs_fn:
        Option<unsafe extern "C" fn(NvmlDevice, *mut c_uint, *mut NvmlProcessInfo) -> NvmlReturn>,
}

// SAFETY: NvmlState is only accessed through a Mutex.
unsafe impl Send for NvmlState {}

pub struct NvmlMonitor {
    state: Mutex<Option<NvmlState>>,
    last_retry: Mutex<Option<Instant>>,
    cached_name: Mutex<String>,
}

impl NvmlMonitor {
    /// Creates a lazy `NvmlMonitor` without calling `nvmlInit_v2` yet so starting on battery
    /// never wakes a sleeping RTX 4090.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(None),
            last_retry: Mutex::new(None),
            cached_name: Mutex::new("NVIDIA GeForce RTX 4090 Laptop GPU".to_string()),
        }
    }

    /// Re-initializes NVML safely (called when the GPU is confirmed awake or after resume).
    pub fn try_init(&self) -> bool {
        let mut guard = self.state.lock().unwrap();
        if let Some(old) = guard.take() {
            if old.initialized {
                unsafe {
                    (old.shutdown_fn)();
                }
            }
        }

        let candidates = [
            "nvml.dll",
            r"C:\Windows\System32\nvml.dll",
            r"C:\Program Files\NVIDIA Corporation\NVSMI\nvml.dll",
        ];

        let lib = candidates
            .iter()
            .find_map(|p| unsafe { Library::new(p).ok() });
        let Some(lib) = lib else {
            debug!("nvml.dll not found; GPU telemetry disabled");
            return false;
        };

        unsafe {
            let init_fn = match lib.get::<unsafe extern "C" fn() -> NvmlReturn>(b"nvmlInit_v2\0") {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let shutdown_fn =
                match lib.get::<unsafe extern "C" fn() -> NvmlReturn>(b"nvmlShutdown\0") {
                    Ok(s) => *s,
                    Err(_) => return false,
                };
            let get_handle_fn = match lib
                .get::<unsafe extern "C" fn(c_uint, *mut NvmlDevice) -> NvmlReturn>(
                    b"nvmlDeviceGetHandleByIndex_v2\0",
                ) {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_name_fn = match lib
                .get::<unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> NvmlReturn>(
                    b"nvmlDeviceGetName\0",
                ) {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_temp_fn = match lib
                .get::<unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn>(
                    b"nvmlDeviceGetTemperature\0",
                ) {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_power_fn = match lib
                .get::<unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn>(
                    b"nvmlDeviceGetPowerUsage\0",
                ) {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_enforced_limit_fn = match lib
                .get::<unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn>(
                    b"nvmlDeviceGetEnforcedPowerLimit\0",
                ) {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_pstate_fn = match lib
                .get::<unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn>(
                    b"nvmlDeviceGetPerformanceState\0",
                ) {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_util_fn = match lib
                .get::<unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> NvmlReturn>(
                    b"nvmlDeviceGetUtilizationRates\0",
                ) {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_mem_fn = match lib
                .get::<unsafe extern "C" fn(NvmlDevice, *mut NvmlMemory) -> NvmlReturn>(
                    b"nvmlDeviceGetMemoryInfo\0",
                ) {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_throttle_fn = lib
                .get::<unsafe extern "C" fn(NvmlDevice, *mut c_ulonglong) -> NvmlReturn>(
                    b"nvmlDeviceGetCurrentClocksEventReasons\0",
                )
                .or_else(|_| {
                    lib.get::<unsafe extern "C" fn(NvmlDevice, *mut c_ulonglong) -> NvmlReturn>(
                        b"nvmlDeviceGetCurrentClocksThrottleReasons\0",
                    )
                })
                .ok()
                .map(|s| *s);

            let get_graphics_procs_fn = lib
                .get::<unsafe extern "C" fn(
                    NvmlDevice,
                    *mut c_uint,
                    *mut NvmlProcessInfo,
                ) -> NvmlReturn>(b"nvmlDeviceGetGraphicsRunningProcesses_v3\0")
                .ok()
                .map(|s| *s);

            let get_compute_procs_fn = lib
                .get::<unsafe extern "C" fn(
                    NvmlDevice,
                    *mut c_uint,
                    *mut NvmlProcessInfo,
                ) -> NvmlReturn>(b"nvmlDeviceGetComputeRunningProcesses_v3\0")
                .ok()
                .map(|s| *s);

            if (init_fn)() != NVML_SUCCESS {
                warn!("nvmlInit_v2 failed");
                return false;
            }
            let mut device: NvmlDevice = std::ptr::null_mut();
            if (get_handle_fn)(0, &mut device) != NVML_SUCCESS {
                (shutdown_fn)();
                return false;
            }

            *guard = Some(NvmlState {
                _lib: lib,
                initialized: true,
                device,
                shutdown_fn,
                get_name_fn,
                get_temp_fn,
                get_power_fn,
                get_enforced_limit_fn,
                get_pstate_fn,
                get_util_fn,
                get_mem_fn,
                get_throttle_fn,
                get_graphics_procs_fn,
                get_compute_procs_fn,
            });
            true
        }
    }

    /// Explicitly unloads/shuts down `nvml.dll` so zero driver handles linger during RTD3 D3
    /// sleep or Mobile-mode backoff windows.
    pub fn shutdown(&self) {
        let mut guard = self.state.lock().unwrap();
        if let Some(old) = guard.take() {
            if old.initialized {
                unsafe {
                    (old.shutdown_fn)();
                }
            }
        }
    }

    /// Zero-wake poll: if `gpu_awake` is false, immediately shuts down any cached NVML handle
    /// and returns a D3 sleep snapshot without invoking NVML queries.
    pub fn poll_if_awake(
        &self,
        gpu_awake: bool,
        power_state_label: &str,
        proc_name_lookup: &dyn Fn(u32) -> Option<String>,
    ) -> GpuTelemetry {
        if !gpu_awake {
            self.shutdown();
            let name = self.cached_name.lock().unwrap().clone();
            return GpuTelemetry {
                available: false,
                sleeping_d3: true,
                power_state: power_state_label.to_string(),
                name,
                ..Default::default()
            };
        }

        let mut t = self.poll(proc_name_lookup);
        t.sleeping_d3 = false;
        t.power_state = power_state_label.to_string();
        if !t.name.is_empty() {
            *self.cached_name.lock().unwrap() = t.name.clone();
        }
        t
    }

    pub fn poll(&self, proc_name_lookup: &dyn Fn(u32) -> Option<String>) -> GpuTelemetry {
        let needs_retry = {
            let guard = self.state.lock().unwrap();
            guard.is_none()
        };
        if needs_retry {
            let should_try = {
                let mut lr = self.last_retry.lock().unwrap();
                match *lr {
                    None => {
                        *lr = Some(Instant::now());
                        true
                    }
                    Some(t) if t.elapsed() >= Duration::from_secs(5) => {
                        *lr = Some(Instant::now());
                        true
                    }
                    _ => false,
                }
            };
            if should_try {
                let _ = self.try_init();
            }
        }

        let mut guard = self.state.lock().unwrap();
        let Some(st) = guard.as_mut() else {
            return GpuTelemetry::default();
        };

        unsafe {
            let mut temp: c_uint = 0;
            if (st.get_temp_fn)(st.device, NVML_TEMPERATURE_GPU, &mut temp) != NVML_SUCCESS {
                // Driver reset / sleep recovery: drop state so next tick re-inits cleanly
                let _ = (st.shutdown_fn)();
                st.initialized = false;
                *guard = None;
                return GpuTelemetry::default();
            }

            let mut name_buf = [0 as c_char; 96];
            let name = if (st.get_name_fn)(st.device, name_buf.as_mut_ptr(), 96) == NVML_SUCCESS {
                CStr::from_ptr(name_buf.as_ptr())
                    .to_string_lossy()
                    .into_owned()
            } else {
                "NVIDIA GPU".to_string()
            };

            let mut power_mw: c_uint = 0;
            let power_w = if (st.get_power_fn)(st.device, &mut power_mw) == NVML_SUCCESS {
                power_mw as f32 / 1000.0
            } else {
                0.0
            };

            let mut limit_mw: c_uint = 0;
            let enforced_limit_w =
                if (st.get_enforced_limit_fn)(st.device, &mut limit_mw) == NVML_SUCCESS {
                    limit_mw as f32 / 1000.0
                } else {
                    0.0
                };

            let mut pstate: c_uint = 8;
            let _ = (st.get_pstate_fn)(st.device, &mut pstate);

            let mut util = NvmlUtilization::default();
            let _ = (st.get_util_fn)(st.device, &mut util);

            let mut mem = NvmlMemory::default();
            let _ = (st.get_mem_fn)(st.device, &mut mem);

            let mut throttle = ThrottleFlags::default();
            if let Some(tfn) = st.get_throttle_fn {
                let mut reasons: c_ulonglong = 0;
                if (tfn)(st.device, &mut reasons) == NVML_SUCCESS {
                    throttle.gpu_idle = (reasons & REASON_GPU_IDLE) != 0;
                    throttle.sw_power_cap = (reasons & REASON_SW_POWER_CAP) != 0;
                    throttle.sw_thermal_slowdown = (reasons & REASON_SW_THERMAL_SLOWDOWN) != 0;
                    throttle.hw_thermal_slowdown = (reasons & REASON_HW_THERMAL_SLOWDOWN) != 0;
                    throttle.hw_power_brake = (reasons & REASON_HW_POWER_BRAKE) != 0;
                }
            }

            let mut active_processes = Vec::new();
            for pfn in [st.get_graphics_procs_fn, st.get_compute_procs_fn]
                .into_iter()
                .flatten()
            {
                let infos = query_nvml_processes(st.device, pfn);
                for info in infos {
                    if let Some(pname) = proc_name_lookup(info.pid) {
                        if !active_processes.contains(&pname) {
                            active_processes.push(pname);
                        }
                    }
                }
            }

            GpuTelemetry {
                available: true,
                sleeping_d3: false,
                power_state: "D0 (Awake)".to_string(),
                name,
                temp_c: temp as f32,
                power_w,
                enforced_limit_w,
                pstate,
                gpu_util_pct: util.gpu,
                vram_used_mib: mem.used / (1024 * 1024),
                vram_total_mib: mem.total / (1024 * 1024),
                throttle,
                active_processes,
            }
        }
    }
}

impl Default for NvmlMonitor {
    fn default() -> Self {
        Self::new()
    }
}

/// Queries NVML graphics/compute process lists with automatic buffer growth on
/// `NVML_ERROR_INSUFFICIENT_SIZE` (up to `NVML_MAX_PROC_CAP`).
fn query_nvml_processes(
    device: NvmlDevice,
    pfn: unsafe extern "C" fn(NvmlDevice, *mut c_uint, *mut NvmlProcessInfo) -> NvmlReturn,
) -> Vec<NvmlProcessInfo> {
    let mut cap = NVML_INITIAL_PROC_CAP;
    for _ in 0..3 {
        let mut count: c_uint = cap as c_uint;
        let mut infos = vec![NvmlProcessInfo::default(); cap];
        let rc = unsafe { (pfn)(device, &mut count, infos.as_mut_ptr()) };
        if rc == NVML_SUCCESS {
            infos.truncate((count as usize).min(infos.len()));
            return infos;
        }
        if rc == NVML_ERROR_INSUFFICIENT_SIZE {
            let needed = (count as usize).max(cap * 2).min(NVML_MAX_PROC_CAP);
            if needed <= cap {
                return Vec::new();
            }
            cap = needed;
            continue;
        }
        return Vec::new();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn mock_grow_procs(
        _dev: NvmlDevice,
        count: *mut c_uint,
        infos: *mut NvmlProcessInfo,
    ) -> NvmlReturn {
        let requested = *count as usize;
        if requested < 100 {
            *count = 100;
            return NVML_ERROR_INSUFFICIENT_SIZE;
        }
        *count = 2;
        (*infos).pid = 4242;
        (*infos.add(1)).pid = 9001;
        NVML_SUCCESS
    }

    #[test]
    fn grows_nvml_process_buffer_on_insufficient_size() {
        let list = query_nvml_processes(std::ptr::null_mut(), mock_grow_procs);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].pid, 4242);
        assert_eq!(list[1].pid, 9001);
    }
}
