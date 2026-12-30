//! Direct `powrprof.dll` Windows Power Plan & Power Mode Overlay (EPP / EPP2) manager.
//!
//! Zero `powercfg.exe` subprocesses: calls `powrprof.dll` directly for:
//! - Balanced power plan (`381b4222-f694-41f0-9685-ff5bb260df2e`) activation
//! - DC CPU Boost (`PERFBOOSTMODE`)
//! - Heterogeneous Intel 13th-gen HX P-core + E-core Energy Performance Preference (`EPP` + `EPP2`)
//! - Windows Energy Saver threshold (`EnergySaverAt = 100%` in Mobile)
//! - Wi-Fi Power Saving mode (`3` = Max Power Saving on DC in Mobile)
//! - Modern Standby Power Mode Overlay (`PowerSetActiveOverlayScheme`)

use anyhow::Result;
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use tracing::warn;
use tracing::info;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowsPowerOverlay {
    BestPowerEfficiency,
    Balanced,
    BestPerformance,
}

#[derive(Debug, Clone, Copy)]
pub struct PowerProfileSettings {
    pub overlay: WindowsPowerOverlay,
    pub disable_cpu_boost_on_dc: bool,
    /// Energy Performance Preference (0 = max perf, 100 = max efficiency) applied to both EPP and EPP2 on DC.
    pub dc_epp_percent: u8,
    /// If true, sets Windows Energy Saver threshold to 100% on DC; otherwise restores 20%.
    pub force_energy_saver_on_dc: bool,
    /// If true, sets Wi-Fi adapter power saving to Max Power Saving (3) on DC; otherwise 0.
    pub wifi_max_power_saving_on_dc: bool,
}

impl Default for PowerProfileSettings {
    fn default() -> Self {
        Self {
            overlay: WindowsPowerOverlay::Balanced,
            disable_cpu_boost_on_dc: false,
            dc_epp_percent: 50,
            force_energy_saver_on_dc: false,
            wifi_max_power_saving_on_dc: false,
        }
    }
}

pub fn apply_windows_power_profile(settings: PowerProfileSettings) -> Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Power::{
            PowerReadDCValueIndex, PowerSetActiveScheme, PowerWriteACValueIndex,
            PowerWriteDCValueIndex,
        };

        let balanced = GUID_BALANCED;
        let sub_proc = GUID_SUB_PROCESSOR;
        let boost = GUID_PERFBOOSTMODE;
        let epp = GUID_EPP;
        let epp2 = GUID_EPP2;
        let sub_es = GUID_SUB_ENERGY_SAVER;
        let es_at = GUID_ENERGY_SAVER_AT;
        let sub_wifi = GUID_SUB_WIFI;
        let wifi_save = GUID_WIFI_POWER_SAVING;

        unsafe {
            // AC always keeps aggressive boost & max Wi-Fi performance
            let log_rc = |label: &str, rc: u32| {
                if rc != 0 {
                    warn!("{} failed with Win32 status {}", label, rc);
                }
            };
            log_rc(
                "PowerWriteACValueIndex(PERFBOOSTMODE)",
                PowerWriteACValueIndex(std::ptr::null_mut(), &balanced, &sub_proc, &boost, 2),
            );
            log_rc(
                "PowerWriteACValueIndex(WIFI_POWER_SAVING)",
                PowerWriteACValueIndex(std::ptr::null_mut(), &balanced, &sub_wifi, &wifi_save, 0),
            );

            // DC boost policy
            let dc_boost = if settings.disable_cpu_boost_on_dc { 0 } else { 2 };
            log_rc(
                "PowerWriteDCValueIndex(PERFBOOSTMODE)",
                PowerWriteDCValueIndex(std::ptr::null_mut(), &balanced, &sub_proc, &boost, dc_boost),
            );

            // Heterogeneous Intel 13th-gen HX P-core (EPP) + E-core (EPP2) preference on DC
            let epp_val = settings.dc_epp_percent.min(100) as u32;
            log_rc(
                "PowerWriteDCValueIndex(PERFEPP)",
                PowerWriteDCValueIndex(std::ptr::null_mut(), &balanced, &sub_proc, &epp, epp_val),
            );
            let mut probe = 0u32;
            if PowerReadDCValueIndex(std::ptr::null_mut(), &balanced, &sub_proc, &epp2, &mut probe) == 0 {
                log_rc(
                    "PowerWriteDCValueIndex(PERFEPP1/EPP2)",
                    PowerWriteDCValueIndex(std::ptr::null_mut(), &balanced, &sub_proc, &epp2, epp_val),
                );
            }

            // Windows Energy Saver threshold on DC
            let es_val = if settings.force_energy_saver_on_dc { 100 } else { 20 };
            log_rc(
                "PowerWriteDCValueIndex(ESBATTTHRESHOLD)",
                PowerWriteDCValueIndex(std::ptr::null_mut(), &balanced, &sub_es, &es_at, es_val),
            );

            // Wi-Fi adapter power saving on DC
            let wifi_val = if settings.wifi_max_power_saving_on_dc { 3 } else { 0 };
            log_rc(
                "PowerWriteDCValueIndex(WIFI_POWER_SAVING)",
                PowerWriteDCValueIndex(std::ptr::null_mut(), &balanced, &sub_wifi, &wifi_save, wifi_val),
            );

            // Activate Balanced so Windows picks up all updated DC/AC indices immediately
            let rc = PowerSetActiveScheme(std::ptr::null_mut(), &balanced);
            if rc != 0 {
                warn!("PowerSetActiveScheme(Balanced) returned {}", rc);
            }
        }

        match apply_overlay_scheme_native(settings.overlay) {
            Ok(0) => info!(
                "Applied Windows power overlay={:?}, dc_boost_off={}, dc_epp={}%, energy_saver={}, wifi_save={}",
                settings.overlay,
                settings.disable_cpu_boost_on_dc,
                settings.dc_epp_percent,
                settings.force_energy_saver_on_dc,
                settings.wifi_max_power_saving_on_dc,
            ),
            Ok(code) => warn!(
                "PowerSetActiveOverlayScheme({:?}) returned status {}",
                settings.overlay, code
            ),
            Err(e) => warn!(
                "Failed calling powrprof.dll!PowerSetActiveOverlayScheme: {}",
                e
            ),
        }
    }

    #[cfg(not(windows))]
    {
        info!("(non-Windows) Would apply power profile: {:?}", settings);
    }

    Ok(())
}

/// Convenience wrapper preserving the v0.1 signature.
pub fn apply_windows_power(
    overlay: WindowsPowerOverlay,
    disable_cpu_boost_on_dc: bool,
) -> Result<()> {
    apply_windows_power_profile(PowerProfileSettings {
        overlay,
        disable_cpu_boost_on_dc,
        dc_epp_percent: if disable_cpu_boost_on_dc { 85 } else { 50 },
        force_energy_saver_on_dc: disable_cpu_boost_on_dc,
        wifi_max_power_saving_on_dc: disable_cpu_boost_on_dc,
    })
}

#[cfg(windows)]
const GUID_BALANCED: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0x381b_4222,
    data2: 0xf694,
    data3: 0x41f0,
    data4: [0x96, 0x85, 0xff, 0x5b, 0xb2, 0x60, 0xdf, 0x2e],
};

#[cfg(windows)]
const GUID_SUB_PROCESSOR: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0x5453_3251,
    data2: 0x82be,
    data3: 0x4824,
    data4: [0x96, 0xc1, 0x47, 0xb6, 0x0b, 0x74, 0x0d, 0x00],
};

#[cfg(windows)]
const GUID_PERFBOOSTMODE: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0xbe33_7238,
    data2: 0x0d82,
    data3: 0x4146,
    data4: [0xa9, 0x60, 0x4f, 0x37, 0x49, 0xd4, 0x70, 0xc7],
};

#[cfg(windows)]
const GUID_EPP: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0x3668_7f9e,
    data2: 0xe3a5,
    data3: 0x4dbf,
    data4: [0xb1, 0xdc, 0x15, 0xeb, 0x38, 0x1c, 0x68, 0x63],
};

#[cfg(windows)]
const GUID_EPP2: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0x3668_7f9e,
    data2: 0xe3a5,
    data3: 0x4dbf,
    data4: [0xb1, 0xdc, 0x15, 0xeb, 0x38, 0x1c, 0x68, 0x64],
};

#[cfg(windows)]
const GUID_SUB_ENERGY_SAVER: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0xde83_0923,
    data2: 0xa562,
    data3: 0x41af,
    data4: [0xa0, 0x86, 0xe3, 0xa2, 0xc6, 0xba, 0xd2, 0xda],
};

#[cfg(windows)]
const GUID_ENERGY_SAVER_AT: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0xe696_53ca,
    data2: 0xcf7f,
    data3: 0x4f05,
    data4: [0xaa, 0x73, 0xcb, 0x83, 0x3f, 0xa9, 0x0a, 0xd4],
};

#[cfg(windows)]
const GUID_SUB_WIFI: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0x19cb_b8fa,
    data2: 0x5279,
    data3: 0x450e,
    data4: [0x9f, 0xac, 0x8a, 0x3d, 0x5f, 0xed, 0xd0, 0xc1],
};

#[cfg(windows)]
const GUID_WIFI_POWER_SAVING: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0x12bb_ebe6,
    data2: 0x58d6,
    data3: 0x4636,
    data4: [0x95, 0xbb, 0x32, 0x17, 0xef, 0x86, 0x7c, 0x1a],
};

#[cfg(windows)]
impl WindowsPowerOverlay {
    fn to_win_guid(self) -> windows_sys::core::GUID {
        match self {
            WindowsPowerOverlay::BestPowerEfficiency => windows_sys::core::GUID {
                data1: 0x961c_c777,
                data2: 0x2547,
                data3: 0x4f9d,
                data4: [0x81, 0x74, 0x7d, 0x86, 0x18, 0x1b, 0x8a, 0x7a],
            },
            WindowsPowerOverlay::Balanced => windows_sys::core::GUID {
                data1: 0,
                data2: 0,
                data3: 0,
                data4: [0; 8],
            },
            WindowsPowerOverlay::BestPerformance => windows_sys::core::GUID {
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
    type SetOverlayFn = unsafe extern "system" fn(*const windows_sys::core::GUID) -> u32;
    let lib = unsafe { libloading::Library::new("powrprof.dll")? };
    let func: libloading::Symbol<SetOverlayFn> =
        unsafe { lib.get(b"PowerSetActiveOverlayScheme\0")? };
    let guid = overlay.to_win_guid();
    let status = unsafe { func(&guid) };
    Ok(status)
}
