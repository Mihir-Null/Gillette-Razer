//! Option C Mobile dGPU Manager for RTX 4090 Laptop (`PCI\VEN_10DE&DEV_2757&SUBSYS_30071A58`).
//!
//! - Soft Layer (default, zero admin needed): Stops configured dGPU-waking background apps
//!   (such as `wallpaper64.exe` which pins the 4090 in P4 / 32W) on entering Mobile mode,
//!   and relaunches Wallpaper Engine when returning to Work/Gaming.
//! - Hard Layer (opt-in, requires elevated daemon/CLI): Disables/re-enables the RTX 4090
//!   PCIe device node via `pnputil` for guaranteed 0 W draw on battery.

use anyhow::Result;
use std::process::Command;
use tracing::{info, warn};

pub const RTX_4090_HWID_MATCH: &str = r"PCI\VEN_10DE&DEV_2757&SUBSYS_30071A58";

/// Stop known dGPU-waking background processes so the RTX 4090 enters RTD3 sleep (~0 W).
pub fn stop_dgpu_wakers(blocklist: &[String]) -> Vec<String> {
    let mut stopped = Vec::new();
    #[cfg(windows)]
    {
        for proc_name in blocklist {
            let out = Command::new("taskkill")
                .args(["/IM", proc_name, "/F"])
                .output();
            if let Ok(o) = out {
                if o.status.success() {
                    info!("Stopped dGPU-waking process for Mobile mode: {}", proc_name);
                    stopped.push(proc_name.clone());
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        for p in blocklist {
            stopped.push(p.clone());
        }
    }
    stopped
}

/// Hard-disable or re-enable the RTX 4090 PCIe device (Option C strict toggle, requires elevation).
pub fn set_dgpu_pcie_enabled(enable: bool) -> Result<bool> {
    #[cfg(windows)]
    {
        let action = if enable { "/enable-device" } else { "/disable-device" };
        // Query exact instance ID first so we never touch another device
        let ps = format!(
            "$dev = Get-PnpDevice -Class Display | Where-Object {{ $_.InstanceId -like '{}*' }} | Select-Object -First 1; \
             if ($dev) {{ pnputil {} $dev.InstanceId; exit $LASTEXITCODE }} else {{ exit 2 }}",
            RTX_4090_HWID_MATCH, action
        );
        let out = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .output()?;

        if out.status.success() {
            info!("RTX 4090 PCIe device {} succeeded", action);
            Ok(true)
        } else {
            let stderr = String::from_utf8_lossy(&out.stderr);
            warn!(
                "RTX 4090 PCIe {} failed (requires Administrator elevation): {}",
                action, stderr
            );
            Ok(false)
        }
    }

    #[cfg(not(windows))]
    {
        info!("(non-Windows) Would set RTX 4090 PCIe enabled={}", enable);
        Ok(true)
    }
}
