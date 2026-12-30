//! Mobile dGPU Waker Manager for RTX 4090 Laptop (`PCI\VEN_10DE&DEV_2757&SUBSYS_30071A58`).
//!
//! - Soft Layer (default, zero admin needed): Uses native Win32 APIs (`K32EnumProcesses`,
//!   `QueryFullProcessImageNameW`, `EnumWindows` + `WM_CLOSE`, and optional Restart Manager /
//!   `TerminateProcess`) to gracefully close configured dGPU-waking background apps (such as
//!   `wallpaper64.exe`) on entering Mobile mode, and relaunch them on returning to Work/Gaming.
//!   Never spawns PowerShell or `tasklist`/`taskkill` subshells.
//! - Legacy Hard Layer (deprecated, opt-in, requires elevation): Disables/re-enables the RTX 4090
//!   PCIe device node via `pnputil`. NOTE: Disabling the NVIDIA display node removes the driver's
//!   RTD3 `_PR3` power management and can *increase* idle draw by 15–25 W on Razer Blades; prefer
//!   the zero-wake UMD lock (`umd_block`) + soft waker closer instead.

use anyhow::Result;
#[cfg(windows)]
use tracing::warn;
use tracing::info;

pub const RTX_4090_HWID_MATCH: &str = r"PCI\VEN_10DE&DEV_2757&SUBSYS_30071A58";

#[derive(Debug, Clone)]
pub struct StoppedWaker {
    pub name: String,
    pub exe_path: Option<String>,
}

/// Fast, allocation-light PID enumeration using `K32EnumProcesses`.
/// Used by `telemetry` to detect process list changes before triggering an expensive
/// `sysinfo::System::refresh_processes()` sweep.
#[cfg(windows)]
pub fn enumerate_pids() -> Vec<u32> {
    use windows_sys::Win32::System::ProcessStatus::K32EnumProcesses;

    let mut pids = vec![0u32; 1024];
    loop {
        let mut bytes_returned: u32 = 0;
        let cap_bytes = (pids.len() * std::mem::size_of::<u32>()) as u32;
        let ok = unsafe { K32EnumProcesses(pids.as_mut_ptr(), cap_bytes, &mut bytes_returned) };
        if ok == 0 {
            return Vec::new();
        }
        let count = (bytes_returned as usize) / std::mem::size_of::<u32>();
        if count < pids.len() {
            pids.truncate(count);
            return pids;
        }
        pids.resize(pids.len() * 2, 0);
        if pids.len() > 65536 {
            pids.truncate(count);
            return pids;
        }
    }
}

#[cfg(not(windows))]
pub fn enumerate_pids() -> Vec<u32> {
    Vec::new()
}

/// Resolve the full executable path of a PID via `QueryFullProcessImageNameW`.
#[cfg(windows)]
pub fn query_process_image_path(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        if ok != 0 && len > 0 {
            Some(String::from_utf16_lossy(&buf[..len as usize]))
        } else {
            None
        }
    }
}

#[cfg(windows)]
fn post_wm_close_to_pid(target_pid: u32) -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
    };

    struct Ctx {
        pid: u32,
        posted: AtomicBool,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &*(lparam as *const Ctx);
        let mut win_pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut win_pid);
        if win_pid == ctx.pid {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
            ctx.posted.store(true, Ordering::Relaxed);
        }
        1
    }

    let ctx = Ctx {
        pid: target_pid,
        posted: AtomicBool::new(false),
    };
    unsafe {
        EnumWindows(Some(enum_cb), &ctx as *const Ctx as LPARAM);
    }
    ctx.posted.load(Ordering::Relaxed)
}

#[cfg(windows)]
fn wait_for_pid_exit(pid: u32, timeout_ms: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return true; // already exited
        }
        let res = WaitForSingleObject(handle, timeout_ms);
        CloseHandle(handle);
        res == WAIT_OBJECT_0
    }
}

#[cfg(windows)]
fn terminate_pid(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};

    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let ok = TerminateProcess(handle, 0) != 0;
        CloseHandle(handle);
        ok
    }
}

/// Stop known dGPU-waking background processes so the RTX 4090 enters RTD3 sleep (~0 W).
/// Captures executable paths beforehand so they can be relaunched on leaving Mobile mode.
/// Uses native Win32 `WM_CLOSE` first, waiting up to 1.5 s before optional force termination.
pub fn stop_dgpu_wakers(blocklist: &[String]) -> Vec<StoppedWaker> {
    let mut stopped = Vec::new();
    #[cfg(windows)]
    {
        if blocklist.is_empty() {
            return stopped;
        }

        let targets: Vec<String> = blocklist.iter().map(|s| s.to_ascii_lowercase()).collect();
        let pids = enumerate_pids();

        // Map matched processes: (pid, lower_name, full_path)
        let mut matched: Vec<(u32, String, String)> = Vec::new();
        for pid in pids {
            if let Some(path) = query_process_image_path(pid) {
                if let Some(file_name) = std::path::Path::new(&path)
                    .file_name()
                    .and_then(|n| n.to_str())
                {
                    let lower = file_name.to_ascii_lowercase();
                    if targets.iter().any(|t| t == &lower) {
                        matched.push((pid, file_name.to_string(), path));
                    }
                }
            }
        }

        // Phase 1: send WM_CLOSE to all matching PIDs simultaneously
        for (pid, _, _) in &matched {
            post_wm_close_to_pid(*pid);
        }

        // Phase 2: wait briefly for clean exit, then fall back to TerminateProcess
        let mut recorded_names = std::collections::HashSet::new();
        for (pid, name, path) in matched {
            let exited_cleanly = wait_for_pid_exit(pid, 1500);
            let stopped_ok = if exited_cleanly {
                true
            } else {
                terminate_pid(pid)
            };
            if stopped_ok {
                info!(
                    "Stopped dGPU-waking process for Mobile mode: {} (pid={}, clean={})",
                    name, pid, exited_cleanly
                );
                if recorded_names.insert(name.to_ascii_lowercase()) {
                    stopped.push(StoppedWaker {
                        name,
                        exe_path: Some(path),
                    });
                }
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
                match std::process::Command::new(path).spawn() {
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

/// Legacy hard-disable / re-enable of the RTX 4090 PCIe device (deprecated, requires elevation).
///
/// WARNING: Disabling the NVIDIA display device removes the driver's RTD3 `_PR3` management and
/// has been observed to *increase* idle battery draw by 15–25 W on Razer Blades. Prefer the
/// opt-in UMD DLL lock (`umd_block`) and soft waker manager instead.
pub fn set_dgpu_pcie_enabled(enable: bool) -> Result<bool> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        let Some(instance_id) = crate::dgpu_power::find_nvidia_gpu_instance_id() else {
            warn!("No NVIDIA GPU PnP instance found for legacy PCIe toggle");
            return Ok(false);
        };

        let action = if enable {
            "/enable-device"
        } else {
            "/disable-device"
        };
        let pnputil = format!(
            "{}\\System32\\pnputil.exe",
            std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string())
        );

        let out = Command::new(&pnputil)
            .args([action, &instance_id])
            .creation_flags(0x0800_0000)
            .output()?;

        if out.status.success() {
            info!(
                "RTX 4090 PCIe device {} succeeded ({})",
                action, instance_id
            );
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

/// Returns true for Windows compositor/shell/OS processes and GilletteCtl binaries that
/// should never be offered for closing in the Wake Inspector.
pub fn is_protected_system_gpu_process(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "system"
            | "idle"
            | "registry"
            | "smss.exe"
            | "csrss.exe"
            | "wininit.exe"
            | "winlogon.exe"
            | "services.exe"
            | "lsass.exe"
            | "svchost.exe"
            | "dwm.exe"
            | "explorer.exe"
            | "shellhost.exe"
            | "shellexperiencehost.exe"
            | "startmenuexperiencehost.exe"
            | "searchhost.exe"
            | "textinputhost.exe"
            | "tabtip.exe"
            | "lockapp.exe"
            | "applicationframehost.exe"
            | "systemsettings.exe"
            | "widgetboard.exe"
            | "crossdeviceresume.exe"
            | "fontdrvhost.exe"
            | "msedgewebview2.exe"
            | "intelgraphicssoftware.exe"
            | "gillettectl-daemon.exe"
            | "gillettectl-gui.exe"
            | "gillettectl-helper.exe"
            | "gillettectl.exe"
    )
}

/// Gracefully requests matching non-protected processes to close via `WM_CLOSE` ONLY
/// (never force-terminates, so unsaved work triggers normal Save prompts).
pub fn request_graceful_close_processes(names: &[String]) -> Vec<String> {
    let mut signaled = Vec::new();
    #[cfg(windows)]
    {
        let targets: std::collections::HashSet<String> = names
            .iter()
            .filter(|n| !is_protected_system_gpu_process(n))
            .map(|n| n.to_ascii_lowercase())
            .collect();
        if targets.is_empty() {
            return signaled;
        }

        let mut seen = std::collections::HashSet::new();
        for pid in enumerate_pids() {
            if let Some(path) = query_process_image_path(pid) {
                if let Some(file_name) = std::path::Path::new(&path)
                    .file_name()
                    .and_then(|n| n.to_str())
                {
                    let lower = file_name.to_ascii_lowercase();
                    if targets.contains(&lower) && post_wm_close_to_pid(pid) {
                        info!("Sent WM_CLOSE to stale GPU process: {} (pid={})", file_name, pid);
                        if seen.insert(lower) {
                            signaled.push(file_name.to_string());
                        }
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        for n in names {
            if !is_protected_system_gpu_process(n) {
                signaled.push(n.clone());
            }
        }
    }
    signaled
}

/// Escapes XML special characters for Windows toast notification payloads.
pub fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Fires a one-shot native Windows toast notification (detached, `CREATE_NO_WINDOW`).
/// Only intended for rare state-transition alerts (e.g. once per unplug cycle when stale
/// apps keep the RTX 4090 awake on battery).
pub fn send_windows_toast(title: &str, body: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        let t = escape_xml(title);
        let b = escape_xml(body);
        let ps = format!(
            "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null; \
             [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] > $null; \
             $xml = New-Object Windows.Data.Xml.Dom.XmlDocument; \
             $xml.LoadXml('<toast><visual><binding template=\"ToastGeneric\"><text>{t}</text><text>{b}</text></binding></visual></toast>'); \
             $toast = [Windows.UI.Notifications.ToastNotification]::new($xml); \
             [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}}\\WindowsPowerShell\\v1.0\\powershell.exe').Show($toast)"
        );
        let _ = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &ps])
            .creation_flags(0x0800_0000)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        info!("(non-Windows toast) {} — {}", title, body);
    }
}

/// Opens Windows Settings -> System -> Display -> Graphics so users can pin persistent
/// apps to Power saving (Intel UHD) to prevent stale RTX 4090 contexts.
pub fn open_windows_graphics_settings() {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        let _ = Command::new("explorer.exe")
            .arg("ms-settings:display-advancedgraphics")
            .creation_flags(0x0800_0000)
            .spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_shell_and_gillette_processes() {
        assert!(is_protected_system_gpu_process("dwm.exe"));
        assert!(is_protected_system_gpu_process("Explorer.EXE"));
        assert!(is_protected_system_gpu_process("gillettectl-gui.exe"));
        assert!(!is_protected_system_gpu_process("chrome.exe"));
        assert!(!is_protected_system_gpu_process("Beeper.exe"));
    }

    #[test]
    fn escapes_xml_payloads() {
        assert_eq!(escape_xml("A & <B> \"C\""), "A &amp; &lt;B&gt; &quot;C&quot;");
    }
}
