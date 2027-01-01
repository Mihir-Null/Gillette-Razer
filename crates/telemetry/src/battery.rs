//! Direct Win32 Battery IOCTL telemetry reader (`IOCTL_BATTERY_QUERY_*`).
//!
//! Ported from GpuSnooze's `Battery.cs` — reads real-time discharge/charge wattage,
//! remaining Wh, full-charge Wh, design Wh, health %, cycle count, and estimated runtime
//! directly from the ACPI battery device interface (`GUID_DEVCLASS_BATTERY`) without
//! invoking WMI or PowerShell.
//!
//! Automatically filters post-wake EC spike artifacts (> 250 W) and reopens the device
//! handle if the battery tag invalidates after sleep/resume or AC transitions.

use crate::BatteryTelemetry;

pub const MAX_PLAUSIBLE_WATTS: f32 = 250.0;

/// Compute battery health percentage and estimated runtime minutes from raw readings.
pub fn compute_derived(
    rate_mw_signed: i32,
    discharging: bool,
    remaining_mwh: u32,
    full_charge_mwh: u32,
    design_mwh: u32,
) -> (f32, f32, Option<u32>) {
    let raw_w = (rate_mw_signed as f32) / 1000.0;
    // Normalize sign: positive = discharge draw, negative = charging
    let rate_w = if discharging {
        raw_w.abs()
    } else if rate_mw_signed > 0 {
        -raw_w
    } else {
        raw_w
    };
    let rate_w = if rate_w.abs() > MAX_PLAUSIBLE_WATTS {
        0.0
    } else {
        rate_w
    };

    let health_pct = if design_mwh > 0 && full_charge_mwh > 0 {
        ((full_charge_mwh as f32 / design_mwh as f32) * 100.0).clamp(0.0, 110.0)
    } else {
        0.0
    };

    let est_runtime_mins = if discharging && rate_w >= 1.5 && remaining_mwh > 0 {
        let hours = (remaining_mwh as f32 / 1000.0) / rate_w;
        Some((hours * 60.0).round().clamp(1.0, 2400.0) as u32)
    } else {
        None
    };

    (rate_w, health_pct, est_runtime_mins)
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::c_void;
    use tracing::debug;
    use windows_sys::core::GUID;
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
        SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    // GUID_DEVCLASS_BATTERY = {72631e54-78a4-11d0-bcf7-00aa00b7b32a}
    const GUID_DEVCLASS_BATTERY: GUID = GUID {
        data1: 0x72631e54,
        data2: 0x78a4,
        data3: 0x11d0,
        data4: [0xbc, 0xf7, 0x00, 0xaa, 0x00, 0xb7, 0xb3, 0x2a],
    };

    const IOCTL_BATTERY_QUERY_TAG: u32 = 0x0029_4040;
    const IOCTL_BATTERY_QUERY_INFORMATION: u32 = 0x0029_4044;
    const IOCTL_BATTERY_QUERY_STATUS: u32 = 0x0029_404C;

    const BATTERY_POWER_ON_LINE: u32 = 0x0000_0001;
    const BATTERY_DISCHARGING: u32 = 0x0000_0002;
    const BATTERY_CHARGING: u32 = 0x0000_0004;
    const BATTERY_UNKNOWN_RATE: i32 = i32::MIN; // 0x80000000

    #[repr(C)]
    struct BatteryQueryInformation {
        battery_tag: u32,
        information_level: u32, // 0 = BatteryInformation
        at_rate: i32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct BatteryInformation {
        capabilities: u32,
        technology: u8,
        reserved: [u8; 3],
        chemistry: [u8; 4],
        designed_capacity: u32,
        full_charged_capacity: u32,
        default_alert1: u32,
        default_alert2: u32,
        critical_bias: u32,
        cycle_count: u32,
    }

    #[repr(C)]
    struct BatteryWaitStatus {
        battery_tag: u32,
        timeout: u32,
        power_state: u32,
        low_capacity: u32,
        high_capacity: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct BatteryStatus {
        power_state: u32,
        capacity: u32,
        voltage: u32,
        rate: i32,
    }

    pub struct BatteryReader {
        handle: HANDLE,
        tag: u32,
        design_mwh: u32,
        full_charge_mwh: u32,
        cycle_count: u32,
        /// Baseline sample used to detect EC misreporting discharge as `BATTERY_CHARGING`
        /// during weak USB-C PD handshakes on Razer Blade 18.
        slope_anchor: Option<(std::time::Instant, u32)>,
        ec_sign_inverted: bool,
        last_measured_net_w: Option<f32>,
    }

    unsafe impl Send for BatteryReader {}

    impl BatteryReader {
        pub fn new() -> Self {
            let mut r = Self {
                handle: INVALID_HANDLE_VALUE,
                tag: 0,
                design_mwh: 0,
                full_charge_mwh: 0,
                cycle_count: 0,
                slope_anchor: None,
                ec_sign_inverted: false,
                last_measured_net_w: None,
            };
            let _ = r.reopen();
            r
        }

        fn close(&mut self) {
            if self.handle != INVALID_HANDLE_VALUE && !self.handle.is_null() {
                unsafe {
                    CloseHandle(self.handle);
                }
            }
            self.handle = INVALID_HANDLE_VALUE;
            self.tag = 0;
        }

        pub fn reopen(&mut self) -> bool {
            self.close();

            unsafe {
                let hdev = SetupDiGetClassDevsW(
                    &GUID_DEVCLASS_BATTERY,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
                );
                if hdev == -1isize || hdev == 0isize {
                    return false;
                }

                let mut iface: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
                iface.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;

                if SetupDiEnumDeviceInterfaces(
                    hdev,
                    std::ptr::null(),
                    &GUID_DEVCLASS_BATTERY,
                    0,
                    &mut iface,
                ) == 0
                {
                    SetupDiDestroyDeviceInfoList(hdev);
                    return false;
                }

                let mut req_size: u32 = 0;
                SetupDiGetDeviceInterfaceDetailW(
                    hdev,
                    &iface,
                    std::ptr::null_mut(),
                    0,
                    &mut req_size,
                    std::ptr::null_mut(),
                );
                if req_size == 0 {
                    SetupDiDestroyDeviceInfoList(hdev);
                    return false;
                }

                let mut detail_buf = vec![0u8; req_size as usize];
                let detail_ptr = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
                (*detail_ptr).cbSize =
                    std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;

                let ok = SetupDiGetDeviceInterfaceDetailW(
                    hdev,
                    &iface,
                    detail_ptr,
                    req_size,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                SetupDiDestroyDeviceInfoList(hdev);
                if ok == 0 {
                    return false;
                }

                let path_ptr = std::ptr::addr_of!((*detail_ptr).DevicePath) as *const u16;
                let h = CreateFileW(
                    path_ptr,
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    std::ptr::null_mut(),
                );
                if h == INVALID_HANDLE_VALUE || h.is_null() {
                    return false;
                }

                let mut wait_timeout: u32 = 0;
                let mut tag: u32 = 0;
                let mut returned: u32 = 0;
                let ok_tag = DeviceIoControl(
                    h,
                    IOCTL_BATTERY_QUERY_TAG,
                    &mut wait_timeout as *mut u32 as *const c_void,
                    std::mem::size_of::<u32>() as u32,
                    &mut tag as *mut u32 as *mut c_void,
                    std::mem::size_of::<u32>() as u32,
                    &mut returned,
                    std::ptr::null_mut(),
                );
                if ok_tag == 0 || tag == 0 {
                    CloseHandle(h);
                    return false;
                }

                let q = BatteryQueryInformation {
                    battery_tag: tag,
                    information_level: 0, // BatteryInformation
                    at_rate: 0,
                };
                let mut info = BatteryInformation::default();
                let ok_info = DeviceIoControl(
                    h,
                    IOCTL_BATTERY_QUERY_INFORMATION,
                    &q as *const BatteryQueryInformation as *const c_void,
                    std::mem::size_of::<BatteryQueryInformation>() as u32,
                    &mut info as *mut BatteryInformation as *mut c_void,
                    std::mem::size_of::<BatteryInformation>() as u32,
                    &mut returned,
                    std::ptr::null_mut(),
                );
                if ok_info != 0 {
                    self.design_mwh = info.designed_capacity;
                    self.full_charge_mwh = info.full_charged_capacity;
                    self.cycle_count = info.cycle_count;
                }

                self.handle = h;
                self.tag = tag;
                debug!(
                    "Opened ACPI battery IOCTL handle (design={} mWh, full={} mWh, cycles={})",
                    self.design_mwh, self.full_charge_mwh, self.cycle_count
                );
                true
            }
        }

        pub fn poll(&mut self) -> BatteryTelemetry {
            if self.handle == INVALID_HANDLE_VALUE || self.handle.is_null() {
                if !self.reopen() {
                    return BatteryTelemetry::default();
                }
            }

            if let Some(mut t) = self.read_status() {
                self.apply_slope_sanity(&mut t);
                return t;
            }

            // Battery tag likely invalidated after sleep/resume — reopen once and retry.
            if self.reopen() {
                if let Some(mut t) = self.read_status() {
                    self.apply_slope_sanity(&mut t);
                    return t;
                }
            }

            BatteryTelemetry::default()
        }

        fn apply_slope_sanity(&mut self, t: &mut BatteryTelemetry) {
            t.raw_rate_w = t.rate_w;
            t.raw_charging = t.charging;
            t.raw_discharging = t.discharging;

            let cur_mwh = (t.remaining_wh * 1000.0).round().max(0.0) as u32;
            let now = std::time::Instant::now();
            match self.slope_anchor {
                None => {
                    self.slope_anchor = Some((now, cur_mwh));
                    self.ec_sign_inverted = false;
                    self.last_measured_net_w = None;
                }
                Some((ts, anchor_mwh)) => {
                    let secs = now.duration_since(ts).as_secs_f32();
                    if secs >= 12.0 {
                        let delta_mwh = cur_mwh as i64 - anchor_mwh as i64;
                        let net_w = (delta_mwh as f32 / 1000.0) * (3600.0 / secs);
                        // Filter out implausible spikes > 250 W from sleep/resume jumps
                        if net_w.abs() <= MAX_PLAUSIBLE_WATTS {
                            self.last_measured_net_w = Some(net_w);
                            // If EC claims charging yet battery lost > 5 W net, the Blade EC
                            // is misreporting unsigned discharge magnitude during weak USB-C PD.
                            self.ec_sign_inverted = t.charging && net_w < -5.0;
                        }
                        self.slope_anchor = Some((now, cur_mwh));
                    }
                }
            }
            t.measured_net_w = self.last_measured_net_w;
            t.ec_sign_inverted = self.ec_sign_inverted && t.raw_charging;
            if t.ec_sign_inverted {
                t.charging = false;
                t.discharging = true;
                t.rate_w = t.rate_w.abs();
                if t.rate_w >= 1.5 && t.remaining_wh > 0.0 {
                    t.est_runtime_mins =
                        Some(((t.remaining_wh / t.rate_w) * 60.0).round().clamp(1.0, 2400.0) as u32);
                }
            }
        }

        fn read_status(&self) -> Option<BatteryTelemetry> {
            unsafe {
                let wait = BatteryWaitStatus {
                    battery_tag: self.tag,
                    timeout: 0,
                    power_state: 0,
                    low_capacity: 0,
                    high_capacity: 0,
                };
                let mut status = BatteryStatus::default();
                let mut returned: u32 = 0;
                let ok = DeviceIoControl(
                    self.handle,
                    IOCTL_BATTERY_QUERY_STATUS,
                    &wait as *const BatteryWaitStatus as *const c_void,
                    std::mem::size_of::<BatteryWaitStatus>() as u32,
                    &mut status as *mut BatteryStatus as *mut c_void,
                    std::mem::size_of::<BatteryStatus>() as u32,
                    &mut returned,
                    std::ptr::null_mut(),
                );
                if ok == 0 {
                    return None;
                }

                let discharging = (status.power_state & BATTERY_DISCHARGING) != 0;
                let charging = (status.power_state & BATTERY_CHARGING) != 0;
                let _on_line = (status.power_state & BATTERY_POWER_ON_LINE) != 0;
                let rate_mw = if status.rate == BATTERY_UNKNOWN_RATE {
                    0
                } else {
                    status.rate
                };

                let (rate_w, health_pct, est_runtime_mins) = compute_derived(
                    rate_mw,
                    discharging,
                    status.capacity,
                    self.full_charge_mwh,
                    self.design_mwh,
                );

                Some(BatteryTelemetry {
                    available: true,
                    rate_w,
                    discharging,
                    charging,
                    raw_rate_w: rate_w,
                    raw_charging: charging,
                    raw_discharging: discharging,
                    ec_sign_inverted: false,
                    measured_net_w: None,
                    voltage_v: status.voltage as f32 / 1000.0,
                    remaining_wh: status.capacity as f32 / 1000.0,
                    full_charge_wh: self.full_charge_mwh as f32 / 1000.0,
                    design_wh: self.design_mwh as f32 / 1000.0,
                    health_pct,
                    cycle_count: self.cycle_count,
                    est_runtime_mins,
                })
            }
        }
    }

    impl Drop for BatteryReader {
        fn drop(&mut self) {
            self.close();
        }
    }
}

#[cfg(not(windows))]
mod win_impl {
    use super::*;

    pub struct BatteryReader;

    impl BatteryReader {
        pub fn new() -> Self {
            Self
        }
        pub fn reopen(&mut self) -> bool {
            false
        }
        pub fn poll(&mut self) -> BatteryTelemetry {
            BatteryTelemetry::default()
        }
    }
}

pub use win_impl::BatteryReader;

impl Default for BatteryReader {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_discharge_runtime_and_health() {
        let (rate_w, health, mins) = compute_derived(-14_500, true, 72_500, 88_000, 91_700);
        assert!((rate_w - 14.5).abs() < 0.01);
        assert!((health - 95.96).abs() < 0.1);
        assert_eq!(mins, Some(300)); // 72.5 Wh / 14.5 W = 5.0 h = 300 min
    }

    #[test]
    fn filters_post_wake_spike_above_250w() {
        let (rate_w, _, mins) = compute_derived(-400_000, true, 70_000, 88_000, 91_700);
        assert_eq!(rate_w, 0.0);
        assert_eq!(mins, None);
    }
}
