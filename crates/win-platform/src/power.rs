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
        // Set Balanced scheme active
        let _ = Command::new("powercfg")
            .args(["/setactive", BALANCED_SCHEME_GUID])
            .output();

        // Set Windows Power Mode overlay (Best Power Efficiency / Balanced / Best Performance)
        let status = Command::new("powercfg")
            .args(["/setacvalueindex", BALANCED_SCHEME_GUID, SUB_PROCESSOR, PERFBOOSTMODE, "2"])
            .output();
        if let Err(e) = status {
            warn!("powercfg AC boost update failed: {}", e);
        }

        let dc_boost = if disable_cpu_boost_on_dc { "0" } else { "2" };
        let _ = Command::new("powercfg")
            .args(["/setdcvalueindex", BALANCED_SCHEME_GUID, SUB_PROCESSOR, PERFBOOSTMODE, dc_boost])
            .output();

        // Apply overlay via powercfg /setactive overlay or PowerSetActiveOverlayScheme
        let _ = Command::new("powercfg")
            .args(["/setactive", BALANCED_SCHEME_GUID])
            .output();

        apply_overlay_scheme(overlay);
        info!("Applied Windows power overlay={:?}, dc_boost_disabled={}", overlay, disable_cpu_boost_on_dc);
    }

    #[cfg(not(windows))]
    {
        info!("(non-Windows) Would apply overlay={:?}, dc_boost_disabled={}", overlay, disable_cpu_boost_on_dc);
    }

    Ok(())
}

#[cfg(windows)]
fn apply_overlay_scheme(overlay: WindowsPowerOverlay) {
    // PowerSetActiveOverlayScheme is exported by powrprof.dll on Windows 10/11
    let _ = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "$sig = '[DllImport(\"powrprof.dll\")] public static extern uint PowerSetActiveOverlayScheme(ref Guid OverlaySchemeGuid);'; \
                 $t = Add-Type -MemberDefinition $sig -Name PowrOverlay -Namespace Gillette-Razer -PassThru; \
                 $g = [Guid]::Parse('{}'); $null = $t::PowerSetActiveOverlayScheme([ref]$g)",
                overlay.overlay_guid()
            ),
        ])
        .output();
}
