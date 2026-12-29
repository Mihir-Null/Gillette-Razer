//! Dynamic runtime loader for `nvml.dll` with automatic sleep/resume recovery.
//!
//! No CUDA SDK is required at build time: `nvml.dll` ships with the NVIDIA Windows driver
//! in `%SystemRoot%\System32\nvml.dll`.

use crate::{GpuTelemetry, ThrottleFlags};
use libloading::Library;
use std::ffi::{c_char, c_uint, c_ulonglong, c_void, CStr};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tracing::{debug, warn};

type NvmlReturn = c_uint;
type NvmlDevice = *mut c_void;

const NVML_SUCCESS: NvmlReturn = 0;
const NVML_TEMPERATURE_GPU: c_uint = 0;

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
}

// SAFETY: NvmlState is only accessed through a Mutex.
unsafe impl Send for NvmlState {}

pub struct NvmlMonitor {
    state: Mutex<Option<NvmlState>>,
    last_retry: Mutex<Option<Instant>>,
}

impl NvmlMonitor {
    pub fn new() -> Self {
        let monitor = Self {
            state: Mutex::new(None),
            last_retry: Mutex::new(None),
        };
        monitor.try_init();
        monitor
    }

    /// Re-initializes NVML safely (called on startup and after S0 Modern Standby resume
    /// or after re-enabling the RTX 4090 from Mobile Hard-Off).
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

        let lib = candidates.iter().find_map(|p| unsafe { Library::new(p).ok() });
        let Some(lib) = lib else {
            debug!("nvml.dll not found; GPU telemetry disabled");
            return false;
        };

        unsafe {
            let init_fn = match lib.get::<unsafe extern "C" fn() -> NvmlReturn>(b"nvmlInit_v2\0") {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let shutdown_fn = match lib.get::<unsafe extern "C" fn() -> NvmlReturn>(b"nvmlShutdown\0") {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_handle_fn = match lib.get::<unsafe extern "C" fn(c_uint, *mut NvmlDevice) -> NvmlReturn>(
                b"nvmlDeviceGetHandleByIndex_v2\0",
            ) {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_name_fn = match lib.get::<unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> NvmlReturn>(
                b"nvmlDeviceGetName\0",
            ) {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_temp_fn = match lib.get::<unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn>(
                b"nvmlDeviceGetTemperature\0",
            ) {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_power_fn = match lib.get::<unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn>(
                b"nvmlDeviceGetPowerUsage\0",
            ) {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_enforced_limit_fn = match lib.get::<unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn>(
                b"nvmlDeviceGetEnforcedPowerLimit\0",
            ) {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_pstate_fn = match lib.get::<unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn>(
                b"nvmlDeviceGetPerformanceState\0",
            ) {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_util_fn = match lib.get::<unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> NvmlReturn>(
                b"nvmlDeviceGetUtilizationRates\0",
            ) {
                Ok(s) => *s,
                Err(_) => return false,
            };
            let get_mem_fn = match lib.get::<unsafe extern "C" fn(NvmlDevice, *mut NvmlMemory) -> NvmlReturn>(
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
                .get::<unsafe extern "C" fn(NvmlDevice, *mut c_uint, *mut NvmlProcessInfo) -> NvmlReturn>(
                    b"nvmlDeviceGetGraphicsRunningProcesses_v3\0",
                )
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
            });
            true
        }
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
                CStr::from_ptr(name_buf.as_ptr()).to_string_lossy().into_owned()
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
            if let Some(pfn) = st.get_graphics_procs_fn {
                let mut count: c_uint = 32;
                let mut infos = vec![NvmlProcessInfo::default(); count as usize];
                if (pfn)(st.device, &mut count, infos.as_mut_ptr()) == NVML_SUCCESS {
                    for info in infos.into_iter().take(count as usize) {
                        if let Some(pname) = proc_name_lookup(info.pid) {
                            if !active_processes.contains(&pname) {
                                active_processes.push(pname);
                            }
                        }
                    }
                }
            }

            GpuTelemetry {
                available: true,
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
