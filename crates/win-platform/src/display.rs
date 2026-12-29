//! Internal AUO panel (2560x1600) 60 Hz / 240 Hz refresh rate switcher.
//! Leaves external monitors untouched by matching the internal panel resolution.

use anyhow::Result;
use tracing::{info, warn};

pub fn set_internal_panel_refresh_hz(target_hz: u32) -> Result<bool> {
    #[cfg(windows)]
    {
        use std::ptr;
        use windows_sys::Win32::Graphics::Gdi::{
            ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW,
            CDS_UPDATEREGISTRY, DEVMODEW, DISP_CHANGE_SUCCESSFUL, DISPLAY_DEVICEW,
            DM_DISPLAYFREQUENCY, ENUM_CURRENT_SETTINGS,
        };

        unsafe {
            let mut dev_idx = 0u32;
            loop {
                let mut dd: DISPLAY_DEVICEW = std::mem::zeroed();
                dd.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
                if EnumDisplayDevicesW(ptr::null(), dev_idx, &mut dd, 0) == 0 {
                    break;
                }
                dev_idx += 1;

                // Skip disconnected/mirror display device entries
                if (dd.StateFlags & 0x0000_0001) == 0 {
                    continue;
                }

                let mut dm: DEVMODEW = std::mem::zeroed();
                dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
                if EnumDisplaySettingsW(dd.DeviceName.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) == 0 {
                    continue;
                }

                // Target Razer Blade 18 internal AUO panel (2560x1600)
                if dm.dmPelsWidth == 2560 && dm.dmPelsHeight == 1600 {
                    if dm.dmDisplayFrequency == target_hz {
                        return Ok(true);
                    }
                    dm.dmDisplayFrequency = target_hz;
                    dm.dmFields = DM_DISPLAYFREQUENCY;
                    let res = ChangeDisplaySettingsExW(
                        dd.DeviceName.as_ptr(),
                        &dm,
                        ptr::null_mut(),
                        CDS_UPDATEREGISTRY,
                        ptr::null(),
                    );
                    if res == DISP_CHANGE_SUCCESSFUL {
                        info!("Switched internal 2560x1600 panel to {} Hz", target_hz);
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
