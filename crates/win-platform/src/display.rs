//! Zero-wake display topology detection (`QueryDisplayConfig`) and internal panel
//! refresh rate switching (60 Hz / 240 Hz).
//!
//! - Uses `QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS)` to identify the internal eDP panel
//!   by output technology rather than hardcoding resolution, AND to detect whether any
//!   active external display is wired to an NVIDIA LUID (without waking the dGPU).
//! - Falls back to matching 2560x1600 only if `QueryDisplayConfig` is unavailable.

use anyhow::Result;
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use tracing::warn;
use tracing::info;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveDisplayInfo {
    pub device_name: String,
    pub is_internal: bool,
    pub on_nvidia: bool,
    pub kind: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DisplayTopology {
    pub internal_device: Option<String>,
    pub any_external_connected: bool,
    pub any_display_on_nvidia: bool,
    pub displays: Vec<ActiveDisplayInfo>,
}

/// Reads active display topology and which GPU drives each screen without waking the dGPU.
pub fn query_display_topology() -> DisplayTopology {
    #[cfg(windows)]
    {
        use std::ptr;
        use windows_sys::Win32::Devices::Display::{
            DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
            DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_MODE_INFO,
            DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
        };
        use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};

        let nvidia_luids = read_nvidia_adapter_luids();
        let mut topo = DisplayTopology::default();

        for _attempt in 0..3 {
            let mut num_paths = 0u32;
            let mut num_modes = 0u32;
            let rc = unsafe {
                GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, &mut num_modes)
            };
            if rc != ERROR_SUCCESS {
                return topo;
            }
            let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> =
                vec![unsafe { std::mem::zeroed() }; num_paths as usize];
            let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> =
                vec![unsafe { std::mem::zeroed() }; num_modes as usize];
            let rc = unsafe {
                QueryDisplayConfig(
                    QDC_ONLY_ACTIVE_PATHS,
                    &mut num_paths,
                    paths.as_mut_ptr(),
                    &mut num_modes,
                    modes.as_mut_ptr(),
                    ptr::null_mut(),
                )
            };
            if rc == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            if rc != ERROR_SUCCESS {
                return topo;
            }

            for path in paths.iter().take(num_paths as usize) {
                let target_luid = ((path.targetInfo.adapterId.HighPart as i64) << 32)
                    | (path.targetInfo.adapterId.LowPart as u32 as i64);
                let tech = path.targetInfo.outputTechnology as u32;
                // INTERNAL = 0x80000000, LVDS = 6, DISPLAYPORT_EMBEDDED = 11, UDI_EMBEDDED = 13
                let is_internal = tech == 0x8000_0000 || tech == 11 || tech == 6 || tech == 13;
                let on_nvidia = nvidia_luids.contains(&target_luid);
                let kind = if is_internal {
                    "Internal Panel"
                } else if tech == 5 {
                    "HDMI"
                } else if tech == 10 {
                    "DisplayPort / USB-C"
                } else {
                    "External Display"
                }
                .to_string();

                let mut src_name: DISPLAYCONFIG_SOURCE_DEVICE_NAME = unsafe { std::mem::zeroed() };
                src_name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
                src_name.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
                src_name.header.adapterId = path.sourceInfo.adapterId;
                src_name.header.id = path.sourceInfo.id;

                let device_name = unsafe {
                    if DisplayConfigGetDeviceInfo(&mut src_name.header) == 0 {
                        let len = src_name
                            .viewGdiDeviceName
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(src_name.viewGdiDeviceName.len());
                        String::from_utf16_lossy(&src_name.viewGdiDeviceName[..len])
                    } else {
                        String::new()
                    }
                };

                if is_internal && topo.internal_device.is_none() && !device_name.is_empty() {
                    topo.internal_device = Some(device_name.clone());
                }
                if !is_internal {
                    topo.any_external_connected = true;
                }
                if on_nvidia {
                    topo.any_display_on_nvidia = true;
                }

                topo.displays.push(ActiveDisplayInfo {
                    device_name,
                    is_internal,
                    on_nvidia,
                    kind,
                });
            }
            return topo;
        }
        topo
    }
    #[cfg(not(windows))]
    {
        DisplayTopology {
            internal_device: Some(r"\\.\DISPLAY1".into()),
            any_external_connected: false,
            any_display_on_nvidia: false,
            displays: vec![ActiveDisplayInfo {
                device_name: r"\\.\DISPLAY1".into(),
                is_internal: true,
                on_nvidia: false,
                kind: "Internal Panel".into(),
            }],
        }
    }
}

/// Reads NVIDIA (`VendorId == 0x10DE`) DirectX `AdapterLuid` values from `HKLM\SOFTWARE\Microsoft\DirectX`,
/// cached for 60 s to avoid re-enumerating the registry on every 5 s topology poll on battery.
#[cfg(windows)]
fn read_nvidia_adapter_luids() -> Vec<i64> {
    use std::ptr;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
        KEY_READ, REG_DWORD, REG_QWORD,
    };

    static CACHE: OnceLock<Mutex<Option<(Instant, Vec<i64>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((ts, ref cached)) = *guard {
            if ts.elapsed() < Duration::from_secs(60) {
                return cached.clone();
            }
        }
    }

    let mut luids = Vec::new();
    let root_path: Vec<u16> = "SOFTWARE\\Microsoft\\DirectX\0".encode_utf16().collect();
    unsafe {
        let mut root_key: HKEY = ptr::null_mut();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, root_path.as_ptr(), 0, KEY_READ, &mut root_key)
            != ERROR_SUCCESS
        {
            return luids;
        }

        let mut idx = 0u32;
        loop {
            let mut sub_buf = [0u16; 256];
            let mut sub_len = sub_buf.len() as u32;
            let rc = RegEnumKeyExW(
                root_key,
                idx,
                sub_buf.as_mut_ptr(),
                &mut sub_len,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            if rc != ERROR_SUCCESS {
                break;
            }
            idx += 1;

            let mut sub_key: HKEY = ptr::null_mut();
            if RegOpenKeyExW(root_key, sub_buf.as_ptr(), 0, KEY_READ, &mut sub_key) == ERROR_SUCCESS {
                let mut vendor = 0u32;
                let mut v_type = 0u32;
                let mut v_size = 4u32;
                let vendor_name: Vec<u16> = "VendorId\0".encode_utf16().collect();
                let ok_v = RegQueryValueExW(
                    sub_key,
                    vendor_name.as_ptr(),
                    ptr::null_mut(),
                    &mut v_type,
                    &mut vendor as *mut u32 as *mut u8,
                    &mut v_size,
                ) == ERROR_SUCCESS
                    && v_type == REG_DWORD
                    && vendor == 0x10DE;

                if ok_v {
                    let mut luid = 0i64;
                    let mut l_type = 0u32;
                    let mut l_size = 8u32;
                    let luid_name: Vec<u16> = "AdapterLuid\0".encode_utf16().collect();
                    if RegQueryValueExW(
                        sub_key,
                        luid_name.as_ptr(),
                        ptr::null_mut(),
                        &mut l_type,
                        &mut luid as *mut i64 as *mut u8,
                        &mut l_size,
                    ) == ERROR_SUCCESS
                        && l_type == REG_QWORD
                        && !luids.contains(&luid)
                    {
                        luids.push(luid);
                    }
                }
                RegCloseKey(sub_key);
            }
        }
        RegCloseKey(root_key);
    }
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((Instant::now(), luids.clone()));
    }
    luids
}

/// Switches the laptop's internal panel refresh rate (leaving external monitors untouched).
pub fn set_internal_panel_refresh_hz(target_hz: u32) -> Result<bool> {
    #[cfg(windows)]
    {
        use std::ptr;
        use windows_sys::Win32::Graphics::Gdi::{
            ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW,
            CDS_UPDATEREGISTRY, DEVMODEW, DISP_CHANGE_SUCCESSFUL, DISPLAY_DEVICEW,
            DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS,
        };

        // Prefer zero-wake QueryDisplayConfig internal eDP device name
        if let Some(internal_dev) = query_display_topology().internal_device {
            let mut wide: Vec<u16> = internal_dev.encode_utf16().collect();
            wide.push(0);
            unsafe {
                let mut dm: DEVMODEW = std::mem::zeroed();
                dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
                if EnumDisplaySettingsW(wide.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) != 0 {
                    if dm.dmDisplayFrequency == target_hz {
                        return Ok(true);
                    }
                    dm.dmDisplayFrequency = target_hz;
                    dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
                    let res = ChangeDisplaySettingsExW(
                        wide.as_ptr(),
                        &dm,
                        ptr::null_mut(),
                        CDS_UPDATEREGISTRY,
                        ptr::null(),
                    );
                    if res == DISP_CHANGE_SUCCESSFUL {
                        info!("Switched internal panel ({}) to {} Hz", internal_dev, target_hz);
                        return Ok(true);
                    } else {
                        warn!(
                            "ChangeDisplaySettingsExW({}, {} Hz) returned {}",
                            internal_dev, target_hz, res
                        );
                    }
                }
            }
        }

        // Fallback: match Blade 18 internal AUO resolution (2560x1600)
        unsafe {
            let mut dev_idx = 0u32;
            loop {
                let mut dd: DISPLAY_DEVICEW = std::mem::zeroed();
                dd.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
                if EnumDisplayDevicesW(ptr::null(), dev_idx, &mut dd, 0) == 0 {
                    break;
                }
                dev_idx += 1;

                if (dd.StateFlags & 0x0000_0001) == 0 {
                    continue;
                }

                let mut dm: DEVMODEW = std::mem::zeroed();
                dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
                if EnumDisplaySettingsW(dd.DeviceName.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) == 0 {
                    continue;
                }

                if dm.dmPelsWidth == 2560 && dm.dmPelsHeight == 1600 {
                    if dm.dmDisplayFrequency == target_hz {
                        return Ok(true);
                    }
                    dm.dmDisplayFrequency = target_hz;
                    dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
                    let res = ChangeDisplaySettingsExW(
                        dd.DeviceName.as_ptr(),
                        &dm,
                        ptr::null_mut(),
                        CDS_UPDATEREGISTRY,
                        ptr::null(),
                    );
                    if res == DISP_CHANGE_SUCCESSFUL {
                        info!("Switched internal 2560x1600 panel to {} Hz (fallback)", target_hz);
                        return Ok(true);
                    } else {
                        warn!("ChangeDisplaySettingsExW returned {} for {} Hz", res, target_hz);
                        return Ok(false);
                    }
                }
            }
        }
        Ok(false)
    }

    #[cfg(not(windows))]
    {
        info!("(non-Windows) Would switch internal panel to {} Hz", target_hz);
        Ok(true)
    }
}
