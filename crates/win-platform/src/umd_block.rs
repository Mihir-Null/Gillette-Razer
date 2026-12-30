//! Zero-wake NVIDIA User-Mode Driver (UMD) DLL exclusive file-lock subsystem.
//!
//! Ported and adapted from GpuSnooze's `Block.cs` / `Helper.cs` mechanism:
//! - Discovers the exact NVIDIA UMD DLLs (`UserModeDriverName`, `OpenGLDriverName`,
//!   `OpenCLDriverName`, `VulkanDriverName`, plus `*Wow` 32-bit variants and `nvcuda.dll`)
//!   from `HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}`.
//! - An opt-in `SYSTEM` scheduled task (`gillettectl-helper.exe --block`) waits until the
//!   unprivileged daemon signals `Global\GilletteCtlBlockGpuWant` AND the RTX 4090 has been
//!   in RTD3 D3 sleep for `ASLEEP_SECS` (5 s), then opens those DLLs with
//!   `CreateFileW(..., GENERIC_READ, 0 /* FILE_SHARE_NONE */, ...)`.
//! - Any background app (Electron, browser helper, telemetry probe) that tries to load the
//!   NVIDIA UMD gets `ERROR_SHARING_VIOLATION` and falls back to the Intel iGPU without ever
//!   waking the RTX 4090 from D3.
//! - Releases immediately when AC is plugged in, an external display is connected on the dGPU,
//!   the daemon clears `Want`, or the GPU stays awake for `AWAKE_RELEASE_SECS` (20 s).

use std::time::{Duration, Instant};

pub const WANT_EVENT_NAME: &str = r"Global\GilletteCtlBlockGpuWant";
pub const NUDGE_EVENT_NAME: &str = r"Global\GilletteCtlBlockGpuNudge";
pub const HOLDING_EVENT_NAME: &str = r"Global\GilletteCtlBlockGpuHolding";

pub const ASLEEP_SECS: u64 = 5;
pub const AWAKE_RELEASE_SECS: u64 = 20;

/// Pure decision state machine for the UMD lock helper, testable on any OS.
#[derive(Debug, Clone)]
pub struct BlockRules {
    pub asleep_since: Option<Instant>,
    pub awake_since: Option<Instant>,
    pub holding: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockAction {
    None,
    AcquireLock,
    ReleaseLock,
}

impl BlockRules {
    pub fn new() -> Self {
        Self {
            asleep_since: None,
            awake_since: None,
            holding: false,
        }
    }

    /// Evaluate the next action given current conditions.
    ///
    /// - `want`: true when daemon has signaled `Global\GilletteCtlBlockGpuWant`
    /// - `on_battery`: true when system is on DC power (independent safety check)
    /// - `gpu_asleep`: true when PnP `DEVPKEY_Device_PowerData` reports D3
    pub fn evaluate(
        &mut self,
        want: bool,
        on_battery: bool,
        gpu_asleep: bool,
        now: Instant,
    ) -> BlockAction {
        if !want || !on_battery {
            self.asleep_since = None;
            self.awake_since = None;
            if self.holding {
                self.holding = false;
                return BlockAction::ReleaseLock;
            }
            return BlockAction::None;
        }

        if gpu_asleep {
            self.awake_since = None;
            let since = *self.asleep_since.get_or_insert(now);
            if !self.holding && now.duration_since(since) >= Duration::from_secs(ASLEEP_SECS) {
                self.holding = true;
                return BlockAction::AcquireLock;
            }
        } else {
            self.asleep_since = None;
            if self.holding {
                let since = *self.awake_since.get_or_insert(now);
                if now.duration_since(since) >= Duration::from_secs(AWAKE_RELEASE_SECS) {
                    self.holding = false;
                    self.awake_since = None;
                    return BlockAction::ReleaseLock;
                }
            } else {
                self.awake_since = None;
            }
        }

        BlockAction::None
    }
}

impl Default for BlockRules {
    fn default() -> Self {
        Self::new()
    }
}

/// Client used by the unprivileged `gillettectl-daemon` to signal the `SYSTEM` helper.
pub struct UmdBlockClient {
    #[cfg(windows)]
    want_event: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(windows)]
    nudge_event: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(windows)]
    holding_event: Option<windows_sys::Win32::Foundation::HANDLE>,
    last_want: Option<bool>,
}

// SAFETY: Win32 event HANDLEs are thread-safe kernel objects.
unsafe impl Send for UmdBlockClient {}

impl UmdBlockClient {
    /// Attempt to open the `SYSTEM` helper's global named events.
    /// Returns `Ok(client)` if the helper is installed and running, or `None` if absent.
    pub fn connect() -> Option<Self> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Threading::{OpenEventW, EVENT_MODIFY_STATE};
            const SYNCHRONIZE: u32 = 0x0010_0000;

            let want_w: Vec<u16> = WANT_EVENT_NAME.encode_utf16().chain(Some(0)).collect();
            let nudge_w: Vec<u16> = NUDGE_EVENT_NAME.encode_utf16().chain(Some(0)).collect();
            let hold_w: Vec<u16> = HOLDING_EVENT_NAME.encode_utf16().chain(Some(0)).collect();

            unsafe {
                let want = OpenEventW(EVENT_MODIFY_STATE, 0, want_w.as_ptr());
                if want.is_null() {
                    return None;
                }
                let nudge = OpenEventW(EVENT_MODIFY_STATE, 0, nudge_w.as_ptr());
                if nudge.is_null() {
                    CloseHandle(want);
                    return None;
                }
                let holding = OpenEventW(SYNCHRONIZE, 0, hold_w.as_ptr());
                let holding_event = if holding.is_null() {
                    None
                } else {
                    Some(holding)
                };
                Some(Self {
                    want_event: want,
                    nudge_event: nudge,
                    holding_event,
                    last_want: None,
                })
            }
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    /// Set or clear the desired UMD lock state and nudge the helper immediately.
    pub fn set_want(&mut self, want: bool) -> bool {
        if self.last_want == Some(want) {
            return true;
        }
        self.last_want = Some(want);

        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{ResetEvent, SetEvent};
            unsafe {
                let ok = if want {
                    SetEvent(self.want_event) != 0
                } else {
                    ResetEvent(self.want_event) != 0
                };
                SetEvent(self.nudge_event);
                ok
            }
        }
        #[cfg(not(windows))]
        {
            let _ = want;
            false
        }
    }

    pub fn is_wanting(&self) -> bool {
        self.last_want.unwrap_or(false)
    }

    /// Returns true if the `SYSTEM` helper is currently holding exclusive DLL locks.
    /// Falls back to `false` if connected to an older helper that doesn't expose the holding event.
    pub fn is_holding(&self) -> bool {
        #[cfg(windows)]
        {
            if let Some(h) = self.holding_event {
                use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
                use windows_sys::Win32::System::Threading::WaitForSingleObject;
                return unsafe { WaitForSingleObject(h, 0) == WAIT_OBJECT_0 };
            }
        }
        false
    }
}

#[cfg(windows)]
impl Drop for UmdBlockClient {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{ResetEvent, SetEvent};
        unsafe {
            // Release lock on daemon exit so the GPU is never left locked.
            ResetEvent(self.want_event);
            SetEvent(self.nudge_event);
            if let Some(h) = self.holding_event.take() {
                CloseHandle(h);
            }
            CloseHandle(self.want_event);
            CloseHandle(self.nudge_event);
        }
    }
}

/// Discover all NVIDIA User-Mode Driver DLL paths from the Display adapter class registry key.
pub fn discover_nvidia_umd_dlls() -> Vec<String> {
    #[cfg(windows)]
    {
        discover_nvidia_umd_dlls_win()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(windows)]
fn discover_nvidia_umd_dlls_win() -> Vec<String> {
    use std::collections::BTreeSet;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
        KEY_READ, REG_EXPAND_SZ, REG_MULTI_SZ, REG_SZ,
    };

    let mut paths = BTreeSet::new();
    let base_key = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let base_w: Vec<u16> = base_key.encode_utf16().chain(Some(0)).collect();

    let value_names = [
        "UserModeDriverName",
        "UserModeDriverNameWow",
        "OpenGLDriverName",
        "OpenGLDriverNameWow",
        "OpenCLDriverName",
        "OpenCLDriverNameWow",
        "VulkanDriverName",
        "VulkanDriverNameWow",
    ];

    unsafe {
        let mut h_base: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            base_w.as_ptr(),
            0,
            KEY_READ,
            &mut h_base,
        ) != ERROR_SUCCESS
        {
            return Vec::new();
        }

        let mut idx = 0u32;
        loop {
            let mut sub_name = [0u16; 128];
            let mut sub_len = sub_name.len() as u32;
            let rc = RegEnumKeyExW(
                h_base,
                idx,
                sub_name.as_mut_ptr(),
                &mut sub_len,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            if rc != ERROR_SUCCESS {
                break;
            }
            idx += 1;

            let mut h_sub: HKEY = std::ptr::null_mut();
            if RegOpenKeyExW(h_base, sub_name.as_ptr(), 0, KEY_READ, &mut h_sub) != ERROR_SUCCESS {
                continue;
            }

            // Check DriverDesc contains "NVIDIA"
            let desc = read_reg_strings(h_sub, "DriverDesc");
            let is_nvidia = desc
                .iter()
                .any(|s| s.to_ascii_uppercase().contains("NVIDIA"));

            if is_nvidia {
                for vname in &value_names {
                    for entry in read_reg_strings(h_sub, vname) {
                        let trimmed = entry.trim();
                        if !trimmed.is_empty() && std::path::Path::new(trimmed).exists() {
                            paths.insert(trimmed.to_string());
                        }
                    }
                }
            }

            RegCloseKey(h_sub);
        }

        RegCloseKey(h_base);
    }

    // Also include CUDA driver DLLs if present
    let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    for extra in [
        format!(r"{}\System32\nvcuda.dll", sys_root),
        format!(r"{}\SysWOW64\nvcuda.dll", sys_root),
    ] {
        if std::path::Path::new(&extra).exists() {
            paths.insert(extra);
        }
    }

    // Helper: read REG_SZ / REG_EXPAND_SZ / REG_MULTI_SZ
    unsafe fn read_reg_strings(hkey: HKEY, name: &str) -> Vec<String> {
        let name_w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let mut reg_type = 0u32;
        let mut byte_len = 0u32;
        let rc = RegQueryValueExW(
            hkey,
            name_w.as_ptr(),
            std::ptr::null(),
            &mut reg_type,
            std::ptr::null_mut(),
            &mut byte_len,
        );
        if rc != ERROR_SUCCESS || byte_len == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; byte_len as usize];
        let rc = RegQueryValueExW(
            hkey,
            name_w.as_ptr(),
            std::ptr::null(),
            &mut reg_type,
            buf.as_mut_ptr(),
            &mut byte_len,
        );
        if rc != ERROR_SUCCESS {
            return Vec::new();
        }
        let wide: Vec<u16> = buf
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        match reg_type {
            REG_SZ | REG_EXPAND_SZ => {
                let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
                vec![String::from_utf16_lossy(&wide[..end])]
            }
            REG_MULTI_SZ => wide
                .split(|&c| c == 0)
                .filter(|s| !s.is_empty())
                .map(String::from_utf16_lossy)
                .collect(),
            _ => Vec::new(),
        }
    }

    paths.into_iter().collect()
}

/// Runs the long-lived `SYSTEM` UMD lock helper loop (`gillettectl-helper.exe --block`).
#[cfg(windows)]
pub fn run_helper_loop() -> anyhow::Result<()> {
    use tracing::{info, warn};
    use windows_sys::Win32::Foundation::{
        CloseHandle, LocalFree, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, WaitForSingleObject,
    };

    // Allow Authenticated Users (AU) to signal/reset Want/Nudge (EVENT_MODIFY_STATE + SYNCHRONIZE)
    // and read-only SYNCHRONIZE on Holding while SYSTEM retains full control.
    const SDDL: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x00100002;;;AU)";
    const SDDL_RO: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x00100000;;;AU)";
    let sddl_w: Vec<u16> = SDDL.encode_utf16().chain(Some(0)).collect();
    let sddl_ro_w: Vec<u16> = SDDL_RO.encode_utf16().chain(Some(0)).collect();
    let mut sd_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let mut sd_ro_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_w.as_ptr(),
            1, // SDDL_REVISION_1
            &mut sd_ptr,
            std::ptr::null_mut(),
        )
    };
    let ok_ro = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_ro_w.as_ptr(),
            1, // SDDL_REVISION_1
            &mut sd_ro_ptr,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || sd_ptr.is_null() {
        if !sd_ro_ptr.is_null() {
            unsafe {
                LocalFree(sd_ro_ptr);
            }
        }
        anyhow::bail!("ConvertStringSecurityDescriptorToSecurityDescriptorW failed");
    }

    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd_ptr,
        bInheritHandle: 0,
    };
    let sa_ro = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd_ro_ptr,
        bInheritHandle: 0,
    };

    let want_w: Vec<u16> = WANT_EVENT_NAME.encode_utf16().chain(Some(0)).collect();
    let nudge_w: Vec<u16> = NUDGE_EVENT_NAME.encode_utf16().chain(Some(0)).collect();
    let hold_w: Vec<u16> = HOLDING_EVENT_NAME.encode_utf16().chain(Some(0)).collect();

    let want_ev = unsafe { CreateEventW(&sa, 1 /* manual reset */, 0, want_w.as_ptr()) };
    let nudge_ev = unsafe { CreateEventW(&sa, 0 /* auto reset */, 0, nudge_w.as_ptr()) };
    let hold_ev = if ok_ro != 0 && !sd_ro_ptr.is_null() {
        unsafe { CreateEventW(&sa_ro, 1 /* manual reset */, 0, hold_w.as_ptr()) }
    } else {
        std::ptr::null_mut()
    };
    unsafe {
        LocalFree(sd_ptr);
        if !sd_ro_ptr.is_null() {
            LocalFree(sd_ro_ptr);
        }
    }

    if want_ev.is_null() || nudge_ev.is_null() {
        anyhow::bail!("Failed to create global UMD block events");
    }

    let mut rules = BlockRules::new();
    let mut locked_handles: Vec<HANDLE> = Vec::new();
    let dlls = discover_nvidia_umd_dlls();
    info!(
        "gillettectl-helper --block started (discovered {} NVIDIA UMD DLLs)",
        dlls.len()
    );

    loop {
        let want = unsafe { WaitForSingleObject(want_ev, 0) == WAIT_OBJECT_0 };
        let on_battery = crate::dgpu_power::is_on_battery();
        let gpu_asleep = crate::dgpu_power::read_nvidia_gpu_power_state().is_asleep_d3();

        match rules.evaluate(want, on_battery, gpu_asleep, Instant::now()) {
            BlockAction::AcquireLock => {
                let current_dlls = discover_nvidia_umd_dlls();
                let mut acquired = 0usize;
                for path in &current_dlls {
                    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
                    let h = unsafe {
                        CreateFileW(
                            wide.as_ptr(),
                            GENERIC_READ,
                            0, // FILE_SHARE_NONE — exclusive lock
                            std::ptr::null(),
                            OPEN_EXISTING,
                            FILE_ATTRIBUTE_NORMAL,
                            std::ptr::null_mut(),
                        )
                    };
                    if h != INVALID_HANDLE_VALUE && !h.is_null() {
                        locked_handles.push(h);
                        acquired += 1;
                    }
                }
                if acquired > 0 {
                    if !hold_ev.is_null() {
                        unsafe {
                            windows_sys::Win32::System::Threading::SetEvent(hold_ev);
                        }
                    }
                    info!(
                        "Acquired exclusive UMD lock on {}/{} NVIDIA DLLs",
                        acquired,
                        current_dlls.len()
                    );
                } else {
                    if !hold_ev.is_null() {
                        unsafe {
                            windows_sys::Win32::System::Threading::ResetEvent(hold_ev);
                        }
                    }
                    warn!("UMD lock requested, but 0 DLL handles could be opened exclusively");
                    rules.holding = false;
                }
            }
            BlockAction::ReleaseLock => {
                let count = locked_handles.len();
                for h in locked_handles.drain(..) {
                    unsafe {
                        CloseHandle(h);
                    }
                }
                if !hold_ev.is_null() {
                    unsafe {
                        windows_sys::Win32::System::Threading::ResetEvent(hold_ev);
                    }
                }
                info!("Released exclusive UMD lock ({} handles closed)", count);
            }
            BlockAction::None => {}
        }

        // Wait up to 2 s or wake immediately on daemon nudge
        unsafe {
            WaitForSingleObject(nudge_ev, 2000);
        }
    }
}

#[cfg(not(windows))]
pub fn run_helper_loop() -> anyhow::Result<()> {
    anyhow::bail!("gillettectl-helper --block is only supported on Windows")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acquires_after_asleep_threshold_and_releases_on_ac() {
        let mut rules = BlockRules::new();
        let t0 = Instant::now();

        assert_eq!(rules.evaluate(true, true, true, t0), BlockAction::None);
        assert_eq!(
            rules.evaluate(true, true, true, t0 + Duration::from_secs(ASLEEP_SECS - 1)),
            BlockAction::None
        );
        assert_eq!(
            rules.evaluate(true, true, true, t0 + Duration::from_secs(ASLEEP_SECS)),
            BlockAction::AcquireLock
        );
        assert!(rules.holding);

        // AC plugged in -> immediate release
        assert_eq!(
            rules.evaluate(true, false, true, t0 + Duration::from_secs(ASLEEP_SECS + 1)),
            BlockAction::ReleaseLock
        );
        assert!(!rules.holding);
    }

    #[test]
    fn releases_after_sustained_awake_while_holding() {
        let mut rules = BlockRules::new();
        let t0 = Instant::now();
        rules.evaluate(true, true, true, t0);
        assert_eq!(
            rules.evaluate(true, true, true, t0 + Duration::from_secs(ASLEEP_SECS)),
            BlockAction::AcquireLock
        );

        let t_wake = t0 + Duration::from_secs(10);
        assert_eq!(rules.evaluate(true, true, false, t_wake), BlockAction::None);
        assert_eq!(
            rules.evaluate(
                true,
                true,
                false,
                t_wake + Duration::from_secs(AWAKE_RELEASE_SECS - 1)
            ),
            BlockAction::None
        );
        assert_eq!(
            rules.evaluate(
                true,
                true,
                false,
                t_wake + Duration::from_secs(AWAKE_RELEASE_SECS)
            ),
            BlockAction::ReleaseLock
        );
        assert!(!rules.holding);
    }
}
