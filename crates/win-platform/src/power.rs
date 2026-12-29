//! Windows Power Plan (`Balanced`) & Power Mode Overlay (EPP) synchronization.
//!
//! Verified on host: only `381b4222-f694-41f0-9685-ff5bb260df2e` (Balanced) exists.
//! We keep Balanced active and switch Windows' Modern Standby Power Mode overlay
//! + DC processor boost policy cleanly via `powercfg`.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::process::Command;
use tracing::{info, warn};

pub const BALANCED_SCHEME_GUID: &str = "381b4222-f694-41f0-9685-ff5bb260df2e";
const SUB_PROCESSOR: &str = "54533251-82be-4824-96c1-47b60b740d00";
const PERFBOOSTMODE: &str = "be337238-0d82-4146-a960-4f3749d470c7";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowsPowerOverlay {
    BestPowerEfficiency,
    Balanced,
    BestPerformance,
}

impl WindowsPowerOverlay {
    pub fn overlay_guid(self) -> &'static str {
        match self {
            // Windows 11 standard EffectivePowerMode overlay GUIDs
            WindowsPowerOverlay::BestPowerEfficiency => "961cc777-2547-4f9d-8174-7d86181b8a7a",
            WindowsPowerOverlay::Balanced => "00000000-0000-0000-0000-000000000000",
            WindowsPowerOverlay::BestPerformance => "ded574b5-45a0-4f42-8737-46345c09c238",
        }
    }
}

pub fn apply_windows_power(
    overlay: WindowsPowerOverlay,
    disable_cpu_boost_on_dc: bool,
) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        // Set Balanced scheme active
        let _ = Command::new("powercfg")
            .args(["/setactive", BALANCED_SCHEME_GUID])
            .creation_flags(CREATE_NO_WINDOW)
            .output();

        let status = Command::new("powercfg")
            .args(["/setacvalueindex", BALANCED_SCHEME_GUID, SUB_PROCESSOR, PERFBOOSTMODE, "2"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        if let Err(e) = status {
            warn!("powercfg AC boost update failed: {}", e);
        }

        let dc_boost = if disable_cpu_boost_on_dc { "0" } else { "2" };
        let _ = Command::new("powercfg")
            .args(["/setdcvalueindex", BALANCED_SCHEME_GUID, SUB_PROCESSOR, PERFBOOSTMODE, dc_boost])
            .creation_flags(CREATE_NO_WINDOW)
            .output();

        // Re-apply Balanced so updated value indices take effect immediately
        let _ = Command::new("powercfg")
            .args(["/setactive", BALANCED_SCHEME_GUID])
            .creation_flags(CREATE_NO_WINDOW)
            .output();

        match apply_overlay_scheme_native(overlay) {
            Ok(0) => info!(
                "Applied Windows power overlay={:?}, dc_boost_disabled={}",
                overlay, disable_cpu_boost_on_dc
            ),
            Ok(code) => warn!(
                "PowerSetActiveOverlayScheme({:?}) returned status {}",
                overlay, code
            ),
            Err(e) => warn!(
                "Failed calling powrprof.dll!PowerSetActiveOverlayScheme: {}",
                e
            ),
        }
    }

    #[cfg(not(windows))]
    {
        info!("(non-Windows) Would apply overlay={:?}, dc_boost_disabled={}", overlay, disable_cpu_boost_on_dc);
    }

    Ok(())
}

#[cfg(windows)]
#[repr(C)]
struct WinGuid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[cfg(windows)]
impl WindowsPowerOverlay {
    fn to_win_guid(self) -> WinGuid {
        match self {
            // 961cc777-2547-4f9d-8174-7d86181b8a7a (Best Power Efficiency)
            WindowsPowerOverlay::BestPowerEfficiency => WinGuid {
                data1: 0x961c_c777,
                data2: 0x2547,
                data3: 0x4f9d,
                data4: [0x81, 0x74, 0x7d, 0x86, 0x18, 0x1b, 0x8a, 0x7a],
            },
            // 00000000-0000-0000-0000-000000000000 (Balanced)
            WindowsPowerOverlay::Balanced => WinGuid {
                data1: 0,
                data2: 0,
                data3: 0,
                data4: [0; 8],
            },
            // ded574b5-45a0-4f42-8737-46345c09c238 (Best Performance)
            WindowsPowerOverlay::BestPerformance => WinGuid {
                data1: 0xded5_74b5,
                data2: 0x45a0,
                data3: 0x4f42,
                data4: [0x87, 0x37, 0x46, 0x34, 0x5c, 0x09, 0xc2, 0x38],
            },
        }
    }
}

#[cfg(windows)]
fn apply_overlay_scheme_native(overlay: WindowsPowerOverlay) -> Result<u32> {
    type SetOverlayFn = unsafe extern "system" fn(*const WinGuid) -> u32;
    let lib = unsafe { libloading::Library::new("powrprof.dll")? };
    let func: libloading::Symbol<SetOverlayFn> =
        unsafe { lib.get(b"PowerSetActiveOverlayScheme\0")? };
    let guid = overlay.to_win_guid();
    let status = unsafe { func(&guid) };
    Ok(status)
}
