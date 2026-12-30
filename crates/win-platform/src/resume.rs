//! Win32 Suspend/Resume & AC/DC Power Source event listener.
//!
//! Spawns a lightweight background thread hosting a hidden message-only window (`HWND_MESSAGE`)
//! registered with `RegisterSuspendResumeNotification` (`DEVICE_NOTIFY_WINDOW_HANDLE`) and
//! `RegisterPowerSettingNotification` for `GUID_ACDC_POWER_SOURCE`.
//!
//! This closes the v0.1 gap where `Controller::on_system_resume()` existed but was never
//! invoked after Modern Standby / S3 wake, and enables immediate reaction to AC/battery plugs.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone, Default)]
pub struct PowerEventFlags {
    resumed: Arc<AtomicBool>,
    power_source_changed: Arc<AtomicBool>,
}

impl PowerEventFlags {
    pub fn take_resumed(&self) -> bool {
        self.resumed.swap(false, Ordering::AcqRel)
    }

    pub fn take_power_source_changed(&self) -> bool {
        self.power_source_changed.swap(false, Ordering::AcqRel)
    }

    #[cfg(test)]
    pub fn trigger_for_test(&self) {
        self.resumed.store(true, Ordering::Release);
        self.power_source_changed.store(true, Ordering::Release);
    }
}

/// Start the background Win32 power-event listener thread.
/// On non-Windows platforms, returns inert flags without spawning a thread.
pub fn spawn_power_event_listener() -> PowerEventFlags {
    let flags = PowerEventFlags::default();

    #[cfg(windows)]
    {
        let thread_flags = flags.clone();
        std::thread::Builder::new()
            .name("gillettectl-power-events".to_string())
            .spawn(move || run_win32_power_loop(thread_flags))
            .ok();
    }

    flags
}

#[cfg(windows)]
fn run_win32_power_loop(flags: PowerEventFlags) {
    use std::sync::OnceLock;
    use tracing::{info, warn};
    use windows_sys::core::GUID;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Power::{
        RegisterPowerSettingNotification, RegisterSuspendResumeNotification,
    };
    const PBT_APMRESUMESUSPEND: u32 = 0x0007;
    const PBT_APMRESUMEAUTOMATIC: u32 = 0x0012;
    const PBT_POWERSETTINGCHANGE: u32 = 0x8013;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW,
        DEVICE_NOTIFY_WINDOW_HANDLE, HWND_MESSAGE, MSG, WM_POWERBROADCAST, WNDCLASSW,
    };

    static GLOBAL_FLAGS: OnceLock<PowerEventFlags> = OnceLock::new();
    let _ = GLOBAL_FLAGS.set(flags);

    // GUID_ACDC_POWER_SOURCE = 5d3e9a59-e9d5-4b00-a6bd-ff34ff516548
    const GUID_ACDC_POWER_SOURCE: GUID = GUID {
        data1: 0x5d3e9a59,
        data2: 0xe9d5,
        data3: 0x4b00,
        data4: [0xa6, 0xbd, 0xff, 0x34, 0xff, 0x51, 0x65, 0x48],
    };

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_POWERBROADCAST {
            if let Some(flags) = GLOBAL_FLAGS.get() {
                let evt = wparam as u32;
                if evt == PBT_APMRESUMEAUTOMATIC || evt == PBT_APMRESUMESUSPEND {
                    info!("WM_POWERBROADCAST: system resumed from sleep/standby");
                    flags.resumed.store(true, Ordering::Release);
                } else if evt == PBT_POWERSETTINGCHANGE {
                    flags.power_source_changed.store(true, Ordering::Release);
                }
            }
            return 1;
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class_name: Vec<u16> = "GilletteCtlPowerListener\0".encode_utf16().collect();
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            warn!("Failed to create hidden power-event window");
            return;
        }

        let _h_suspend =
            RegisterSuspendResumeNotification(hwnd as *mut _, DEVICE_NOTIFY_WINDOW_HANDLE);
        let _h_acdc = RegisterPowerSettingNotification(
            hwnd as *mut _,
            &GUID_ACDC_POWER_SOURCE,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        );
        info!("Win32 Suspend/Resume & AC/DC power listener active");

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_drain_once() {
        let f = PowerEventFlags::default();
        assert!(!f.take_resumed());
        assert!(!f.take_power_source_changed());
        f.trigger_for_test();
        assert!(f.take_resumed());
        assert!(!f.take_resumed());
        assert!(f.take_power_source_changed());
        assert!(!f.take_power_source_changed());
    }
}
