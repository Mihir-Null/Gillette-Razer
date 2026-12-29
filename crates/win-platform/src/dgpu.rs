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

pub struct StoppedWaker {
    pub name: String,
    pub exe_path: Option<String>,
}

/// Stop known dGPU-waking background processes so the RTX 4090 enters RTD3 sleep (~0 W).
/// Captures executable paths beforehand so they can be relaunched on leaving Mobile mode.
pub fn stop_dgpu_wakers(blocklist: &[String]) -> Vec<StoppedWaker> {
    let mut stopped = Vec::new();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        for proc_name in blocklist {
            let stem = proc_name.strip_suffix(".exe").unwrap_or(proc_name);
            let exe_path = Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    &format!(
                        "(Get-Process -Name '{}' -ErrorAction SilentlyContinue | Select-Object -First 1).Path",
                        stem.replace('\'', "''")
                    ),
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .ok()
                .and_then(|o| {
                    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    if s.is_empty() { None } else { Some(s) }
                });

            // Try graceful close (WM_CLOSE) first so apps like Wallpaper Engine
            // don't show an "unclean shutdown" warning on relaunch.
            let mut stopped_ok = false;
            if let Ok(o) = Command::new("taskkill")
                .args(["/IM", proc_name])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            {
                if o.status.success() {
                    stopped_ok = true;
                    std::thread::sleep(std::time::Duration::from_millis(800));
                }
            }

            // Fall back to force kill only if the process didn't exit cleanly.
            let still_running = Command::new("tasklist")
                .args(["/FI", &format!("IMAGENAME eq {}", proc_name), "/NH"])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .to_ascii_lowercase()
                        .contains(&proc_name.to_ascii_lowercase())
                })
                .unwrap_or(false);

            if still_running {
                if let Ok(o) = Command::new("taskkill")
                    .args(["/IM", proc_name, "/F"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output()
                {
                    if o.status.success() {
                        stopped_ok = true;
                    }
                }
            }

            if stopped_ok {
                info!("Stopped dGPU-waking process for Mobile mode: {}", proc_name);
                stopped.push(StoppedWaker {
                    name: proc_name.clone(),
                    exe_path,
                });
            }
        }
    }
    #[cfg(not(windows))]
    {
        for p in blocklist {
            stopped.push(StoppedWaker {
                name: p.clone(),
                exe_path: None,
            });
        }
    }
    stopped
}

/// Relaunch previously stopped dGPU-waking executables when returning to Work/Gaming.
pub fn relaunch_dgpu_wakers(paths: &[String]) -> Vec<String> {
    let mut relaunched = Vec::new();
    #[cfg(windows)]
    {
        for path in paths {
            if std::path::Path::new(path).exists() {
                match Command::new(path).spawn() {
                    Ok(_) => {
                        info!("Relaunched process after leaving Mobile mode: {}", path);
                        relaunched.push(path.clone());
                    }
                    Err(e) => warn!("Failed to relaunch {}: {}", path, e),
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        for p in paths {
            relaunched.push(p.clone());
        }
    }
    relaunched
}

/// Hard-disable or re-enable the RTX 4090 PCIe device (Option C strict toggle, requires elevation).
pub fn set_dgpu_pcie_enabled(enable: bool) -> Result<bool> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let action = if enable { "/enable-device" } else { "/disable-device" };
        // Query exact instance ID first so we never touch another device
        let ps = format!(
            "$dev = Get-PnpDevice -Class Display | Where-Object {{ $_.InstanceId -like '{}*' }} | Select-Object -First 1; \
             if ($dev) {{ pnputil {} $dev.InstanceId; exit $LASTEXITCODE }} else {{ exit 2 }}",
            RTX_4090_HWID_MATCH, action
        );
        let out = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .creation_flags(0x0800_0000)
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
