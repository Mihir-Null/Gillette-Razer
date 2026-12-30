//! Platform HID feature-report transport.
//!
//! Critical Windows 11 detail verified on RZ09-0484UEH4:
//! - Blade 18 (`1532:02A0`, `MI_02`, UsagePage 0x0001:0x0002 Mouse TLC) returns
//!   `ERROR_ACCESS_DENIED (5)` if opened with GENERIC_READ | GENERIC_WRITE.
//!   Opening with `desiredAccess = 0` allows `HidD_SetFeature` / `HidD_GetFeature`
//!   cleanly alongside `RzDev_02a0.sys`.
//! - Cooling Pad (`1532:0F43`, `MI_00`, UsagePage 0x000C:0x0001 Consumer TLC)
//!   accepts `desiredAccess = 0` or shared RW cleanly.

use crate::packet::{RazerPacket, REPORT_LEN, STATUS_SUCCESS};
#[cfg(windows)]
use crate::packet::STATUS_BUSY;
use crate::Result;
#[cfg(windows)]
use crate::HidError;
use std::sync::Mutex;
#[cfg(windows)]
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct HidDeviceInfo {
    pub vid: u16,
    pub pid: u16,
    pub path: String,
    pub usage_page: u16,
    pub usage: u16,
    pub feature_report_len: u16,
}

pub trait HidTransport: Send + Sync {
    fn send_and_receive(&self, pkt: &RazerPacket, wait_ms: u64) -> Result<RazerPacket>;
    fn get_feature_raw(&self) -> Result<RazerPacket>;
    fn device_info(&self) -> HidDeviceInfo;
}

/// Pure in-memory mock transport for unit tests and headless GUI development.
pub struct MockTransport {
    info: HidDeviceInfo,
    last_sent: Mutex<Option<RazerPacket>>,
    pub fan_rpm_echo: Mutex<u16>,
    pub battery_care_pct: Mutex<u8>,
    pub perf_mode: Mutex<u8>,
}

impl MockTransport {
    pub fn new(vid: u16, pid: u16) -> Self {
        Self {
            info: HidDeviceInfo {
                vid,
                pid,
                path: format!("mock://{:04x}:{:04x}", vid, pid),
                usage_page: 0x000C,
                usage: 0x0001,
                feature_report_len: REPORT_LEN as u16,
            },
            last_sent: Mutex::new(None),
            fan_rpm_echo: Mutex::new(1200),
            battery_care_pct: Mutex::new(80),
            perf_mode: Mutex::new(0x04),
        }
    }

    pub fn last_packet(&self) -> Option<RazerPacket> {
        self.last_sent.lock().unwrap().clone()
    }
}

impl HidTransport for MockTransport {
    fn send_and_receive(&self, pkt: &RazerPacket, _wait_ms: u64) -> Result<RazerPacket> {
        *self.last_sent.lock().unwrap() = Some(pkt.clone());
        let mut resp = pkt.clone();
        resp.status = STATUS_SUCCESS;

        // Simulate realistic readbacks
        match (pkt.command_class, pkt.command_id) {
            (0x0D, 0x01) => {
                if self.info.pid == crate::COOLING_PAD_PID {
                    let steps = u16::from_le_bytes([pkt.args[2], pkt.args[3]]);
                    *self.fan_rpm_echo.lock().unwrap() = steps * 50;
                } else {
                    *self.fan_rpm_echo.lock().unwrap() = (pkt.args[2] as u16) * 100;
                }
            }
            (0x0D, 0x10) => {
                *self.fan_rpm_echo.lock().unwrap() = 0;
            }
            (0x0D, 0x81) => {
                let rpm = *self.fan_rpm_echo.lock().unwrap();
                resp.args[2] = (rpm / 100) as u8;
            }
            (0x0D, 0x02) => {
                *self.perf_mode.lock().unwrap() = pkt.args[1];
            }
            (0x0D, 0x82) => {
                resp.args[1] = *self.perf_mode.lock().unwrap();
            }
            (0x07, 0x12) => {
                *self.battery_care_pct.lock().unwrap() = pkt.args[0] & 0x7F;
            }
            (0x07, 0x92) => {
                resp.args[0] = 0x80 | *self.battery_care_pct.lock().unwrap();
            }
            (0x00, 0x81) => {
                resp.args[0] = 1;
                resp.args[1] = 10;
            }
            _ => {}
        }
        resp.crc = resp.compute_crc();
        Ok(resp)
    }

    fn get_feature_raw(&self) -> Result<RazerPacket> {
        let mut resp = RazerPacket::new(0x02, 0x0D, 0x01, &[0x01, 0x05, 0, 0]);
        let steps = (*self.fan_rpm_echo.lock().unwrap() / 50).to_le_bytes();
        resp.args[2] = steps[0];
        resp.args[3] = steps[1];
        resp.status = STATUS_SUCCESS;
        resp.crc = resp.compute_crc();
        Ok(resp)
    }

    fn device_info(&self) -> HidDeviceInfo {
        self.info.clone()
    }
}

#[cfg(windows)]
pub mod win32 {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
        SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    };
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetFeature, HidD_GetHidGuid,
        HidD_GetPreparsedData, HidD_SetFeature, HidP_GetCaps, HIDD_ATTRIBUTES, HIDP_CAPS,
        HIDP_STATUS_SUCCESS,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    pub struct WinHidTransport {
        handle: Mutex<HANDLE>,
        info: HidDeviceInfo,
    }

    // SAFETY: HANDLE is serialized behind a Mutex and closed on Drop.
    unsafe impl Send for WinHidTransport {}
    unsafe impl Sync for WinHidTransport {}

    impl Drop for WinHidTransport {
        fn drop(&mut self) {
            if let Ok(h) = self.handle.lock() {
                if *h != INVALID_HANDLE_VALUE && !h.is_null() {
                    unsafe {
                        CloseHandle(*h);
                    }
                }
            }
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    /// Enumerate all HID collections matching `vid`/`pid` with 91-byte Feature Report support.
    pub fn enumerate_razer_feature_devices(vid: u16, pid: u16) -> Vec<HidDeviceInfo> {
        let mut out = Vec::new();
        unsafe {
            let mut hid_guid = std::mem::zeroed();
            HidD_GetHidGuid(&mut hid_guid);

            let dev_info = SetupDiGetClassDevsW(
                &hid_guid,
                ptr::null(),
                ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            );
            if dev_info == INVALID_HANDLE_VALUE as isize {
                return out;
            }

            let mut idx = 0u32;
            loop {
                let mut iface_data: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
                iface_data.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
                if SetupDiEnumDeviceInterfaces(
                    dev_info,
                    ptr::null(),
                    &hid_guid,
                    idx,
                    &mut iface_data,
                ) == 0
                {
                    break;
                }
                idx += 1;

                let mut req_size = 0u32;
                SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &iface_data,
                    ptr::null_mut(),
                    0,
                    &mut req_size,
                    ptr::null_mut(),
                );
                if req_size == 0 {
                    continue;
                }

                let mut buf = vec![0u8; req_size as usize];
                let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
                (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;

                if SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &iface_data,
                    detail,
                    req_size,
                    ptr::null_mut(),
                    ptr::null_mut(),
                ) == 0
                {
                    continue;
                }

                // Extract wide device path string
                let path_ptr = (*detail).DevicePath.as_ptr();
                let mut len = 0usize;
                while *path_ptr.add(len) != 0 {
                    len += 1;
                }
                let path = String::from_utf16_lossy(std::slice::from_raw_parts(path_ptr, len));

                // Open with desiredAccess = 0 so mouse/keyboard TLCs (e.g. 02A0 MI_02) do not return ACCESS_DENIED
                let handle = CreateFileW(
                    path_ptr,
                    0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    ptr::null(),
                    OPEN_EXISTING,
                    0,
                    ptr::null_mut(),
                );
                if handle == INVALID_HANDLE_VALUE {
                    continue;
                }

                let mut attrs: HIDD_ATTRIBUTES = std::mem::zeroed();
                attrs.Size = std::mem::size_of::<HIDD_ATTRIBUTES>() as u32;
                if HidD_GetAttributes(handle, &mut attrs) != 0
                    && attrs.VendorID == vid
                    && attrs.ProductID == pid
                {
                    let mut preparsed = 0isize;
                    if HidD_GetPreparsedData(handle, &mut preparsed) != 0 {
                        let mut caps: HIDP_CAPS = std::mem::zeroed();
                        if HidP_GetCaps(preparsed, &mut caps) == HIDP_STATUS_SUCCESS
                            && caps.FeatureReportByteLength as usize == REPORT_LEN
                        {
                            out.push(HidDeviceInfo {
                                vid,
                                pid,
                                path,
                                usage_page: caps.UsagePage,
                                usage: caps.Usage,
                                feature_report_len: caps.FeatureReportByteLength,
                            });
                        }
                        HidD_FreePreparsedData(preparsed);
                    }
                }
                CloseHandle(handle);
            }

            SetupDiDestroyDeviceInfoList(dev_info);
        }
        out
    }

    impl WinHidTransport {
        pub fn open(vid: u16, pid: u16, preferred_substr: Option<&str>) -> Result<Self> {
            let candidates = enumerate_razer_feature_devices(vid, pid);
            let chosen = preferred_substr
                .and_then(|sub| {
                    let sub_l = sub.to_ascii_lowercase();
                    candidates
                        .iter()
                        .find(|d| d.path.to_ascii_lowercase().contains(&sub_l))
                })
                .or_else(|| candidates.first())
                .cloned()
                .ok_or(HidError::DeviceNotFound { vid, pid })?;

            let wide = to_wide(&chosen.path);
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    0, // Zero access works for HidD_SetFeature / HidD_GetFeature on mouse/kbd TLCs
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    ptr::null(),
                    OPEN_EXISTING,
                    0,
                    ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                let err = unsafe { GetLastError() };
                return Err(HidError::Io(format!(
                    "CreateFileW failed on {} (Win32 err={})",
                    chosen.path, err
                )));
            }

            Ok(Self {
                handle: Mutex::new(handle),
                info: chosen,
            })
        }
    }

    impl HidTransport for WinHidTransport {
        fn send_and_receive(&self, pkt: &RazerPacket, wait_ms: u64) -> Result<RazerPacket> {
            let handle = *self.handle.lock().unwrap();
            let mut out_buf = pkt.to_feature_report();

            for attempt in 0..3 {
                let ok = unsafe {
                    HidD_SetFeature(handle, out_buf.as_mut_ptr() as *const _, REPORT_LEN as u32)
                };
                if ok == 0 {
                    let err = unsafe { GetLastError() };
                    if attempt == 2 {
                        return Err(HidError::Io(format!("HidD_SetFeature failed (err={})", err)));
                    }
                    std::thread::sleep(Duration::from_millis(15));
                    continue;
                }

                std::thread::sleep(Duration::from_millis(wait_ms.max(8)));

                let mut in_buf = [0u8; REPORT_LEN];
                in_buf[0] = 0x00;
                let ok_get = unsafe {
                    HidD_GetFeature(handle, in_buf.as_mut_ptr() as *mut _, REPORT_LEN as u32)
                };
                if ok_get == 0 {
                    let err = unsafe { GetLastError() };
                    return Err(HidError::Io(format!("HidD_GetFeature failed (err={})", err)));
                }

                let resp = RazerPacket::from_feature_report(&in_buf);
                if resp.status == STATUS_BUSY {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                if resp.status != STATUS_SUCCESS && resp.status != 0x00 {
                    return Err(HidError::DeviceStatus(resp.status));
                }
                return Ok(resp);
            }

            Err(HidError::DeviceStatus(STATUS_BUSY))
        }

        fn get_feature_raw(&self) -> Result<RazerPacket> {
            let handle = *self.handle.lock().unwrap();
            let mut in_buf = [0u8; REPORT_LEN];
            in_buf[0] = 0x00;
            let ok = unsafe {
                HidD_GetFeature(handle, in_buf.as_mut_ptr() as *mut _, REPORT_LEN as u32)
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                return Err(HidError::Io(format!("HidD_GetFeature failed (err={})", err)));
            }
            Ok(RazerPacket::from_feature_report(&in_buf))
        }

        fn device_info(&self) -> HidDeviceInfo {
            self.info.clone()
        }
    }
}
