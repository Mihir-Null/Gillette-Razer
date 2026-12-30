//! NVIDIA HDMI Audio (`HDAUDIO\FUNC_01&VEN_10DE`) power-saving manager.
//!
//! Ported from GpuSnooze's `Hdmi.cs`:
//! - Disabling the NVIDIA HDMI Audio child function on battery stops Windows audio
//!   enumeration and media apps from waking the RTX 4090's parent PCIe HDA controller
//!   (and therefore the GPU die) when no external HDMI/DP audio sink is in use.
//! - Tracks disabled device instance IDs in `%ProgramData%\GilletteCtl\hdmi-state.txt`
//!   so `--hdmi-restore` can always bring them back cleanly.
//! - Implements the cold-boot `settle()` check: if the GPU reaches D3 for 8 seconds while
//!   the parent PCI HDA controller remains stuck in D0, cycles enable -> wait up to 20 s
//!   for D3 -> disable so the parent controller drops cleanly into D3.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
#[cfg(windows)]
use tracing::{info, warn};

pub const HDMI_STATE_REL_PATH: &str = r"GilletteCtl\hdmi-state.txt";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HdmiAudioDevice {
    pub instance_id: String,
    pub parent_id: Option<String>,
    pub disabled: bool,
}

pub fn hdmi_state_file_path() -> PathBuf {
    let base = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".to_string());
    PathBuf::from(base).join(HDMI_STATE_REL_PATH)
}

/// Enumerate all `HDAUDIO\FUNC_01&VEN_10DE*` devices via SetupAPI + CfgMgr32.
#[cfg(windows)]
pub fn list_nvidia_hdmi_audio_devices() -> Vec<HdmiAudioDevice> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
        SetupDiGetDeviceInstanceIdW, DIGCF_ALLCLASSES, DIGCF_PRESENT, SP_DEVINFO_DATA,
    };

    let mut out = Vec::new();
    let prefix = "HDAUDIO\\FUNC_01&VEN_10DE";

    unsafe {
        let hdev = SetupDiGetClassDevsW(
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            DIGCF_ALLCLASSES | DIGCF_PRESENT,
        );
        if hdev == -1isize || hdev == 0isize {
            return out;
        }

        let mut index = 0u32;
        loop {
            let mut info: SP_DEVINFO_DATA = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
            if SetupDiEnumDeviceInfo(hdev, index, &mut info) == 0 {
                break;
            }
            index += 1;

            let mut id_buf = [0u16; 512];
            let mut req_len = 0u32;
            if SetupDiGetDeviceInstanceIdW(
                hdev,
                &info,
                id_buf.as_mut_ptr(),
                id_buf.len() as u32,
                &mut req_len,
            ) == 0
            {
                continue;
            }

            let len = id_buf.iter().position(|&c| c == 0).unwrap_or(id_buf.len());
            let id = String::from_utf16_lossy(&id_buf[..len]);
            if id.to_ascii_uppercase().starts_with(prefix) {
                let parent_id = crate::dgpu_power::get_nvidia_parent_controller(&id);
                let problem = crate::dgpu_power::get_device_problem_code(&id).unwrap_or(0);
                out.push(HdmiAudioDevice {
                    instance_id: id,
                    parent_id,
                    disabled: problem == 22, // CM_PROB_DISABLED
                });
            }
        }

        SetupDiDestroyDeviceInfoList(hdev);
    }

    out
}

#[cfg(not(windows))]
pub fn list_nvidia_hdmi_audio_devices() -> Vec<HdmiAudioDevice> {
    Vec::new()
}

/// Enable or disable a PnP device via `%SystemRoot%\System32\pnputil.exe`.
#[cfg(windows)]
fn pnputil_toggle(instance_id: &str, enable: bool) -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    let action = if enable {
        "/enable-device"
    } else {
        "/disable-device"
    };
    let pnputil = format!(
        "{}\\System32\\pnputil.exe",
        std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string())
    );
    match Command::new(&pnputil)
        .args([action, instance_id])
        .creation_flags(0x0800_0000)
        .output()
    {
        Ok(o) if o.status.success() => {
            info!("pnputil {} {} succeeded", action, instance_id);
            true
        }
        Ok(o) => {
            warn!(
                "pnputil {} {} failed: {}",
                action,
                instance_id,
                String::from_utf8_lossy(&o.stderr)
            );
            false
        }
        Err(e) => {
            warn!("pnputil launch failed: {}", e);
            false
        }
    }
}

#[cfg(windows)]
fn save_disabled_ids(ids: &[String]) {
    let path = hdmi_state_file_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if ids.is_empty() {
        let _ = std::fs::remove_file(&path);
    } else {
        let _ = std::fs::write(&path, ids.join("\n"));
    }
}

#[cfg(windows)]
fn load_disabled_ids() -> Vec<String> {
    let path = hdmi_state_file_path();
    match std::fs::read_to_string(&path) {
        Ok(s) => s
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Restore any NVIDIA HDMI Audio devices previously disabled by `gillettectl-helper`.
pub fn restore_hdmi_audio() -> Result<usize> {
    #[cfg(windows)]
    {
        let mut ids = load_disabled_ids();
        // Also check any currently disabled VEN_10DE HDMI audio devices
        for dev in list_nvidia_hdmi_audio_devices() {
            if dev.disabled && !ids.iter().any(|x| x.eq_ignore_ascii_case(&dev.instance_id)) {
                ids.push(dev.instance_id);
            }
        }
        let mut restored = 0usize;
        for id in &ids {
            if pnputil_toggle(id, true) {
                restored += 1;
            }
        }
        save_disabled_ids(&[]);
        info!("Restored {} NVIDIA HDMI audio device(s)", restored);
        Ok(restored)
    }
    #[cfg(not(windows))]
    {
        Ok(0)
    }
}

/// Long-lived `SYSTEM` helper (`gillettectl-helper.exe --hdmi`) that disables NVIDIA HDMI
/// audio on battery when no external NVIDIA display is active, and re-enables it on AC or
/// when an external NVIDIA display is plugged in. Includes cold-boot parent HDA settle.
#[cfg(windows)]
pub fn run_hdmi_helper_loop() -> Result<()> {
    use std::time::{Duration, Instant};

    info!("gillettectl-helper --hdmi started");
    let mut gpu_d3_since: Option<Instant> = None;
    let mut settled_this_boot = false;

    loop {
        let on_battery = crate::dgpu_power::is_on_battery();
        let topo = crate::display::query_display_topology();
        let want_disabled = on_battery && !topo.any_display_on_nvidia;
        let devices = list_nvidia_hdmi_audio_devices();

        if want_disabled {
            let mut disabled_ids = load_disabled_ids();
            let mut changed = false;
            for dev in &devices {
                if !dev.disabled && pnputil_toggle(&dev.instance_id, false) {
                    if !disabled_ids
                        .iter()
                        .any(|x| x.eq_ignore_ascii_case(&dev.instance_id))
                    {
                        disabled_ids.push(dev.instance_id.clone());
                        changed = true;
                    }
                }
            }
            if changed {
                save_disabled_ids(&disabled_ids);
            }

            // Cold-boot settle: if GPU is in D3 for >= 8s while parent HDA PCI controller
            // is stuck in D0, cycle enable -> wait up to 20s for parent D3 -> disable.
            if !settled_this_boot && !devices.is_empty() {
                let gpu_asleep = crate::dgpu_power::read_nvidia_gpu_power_state().is_asleep_d3();
                if gpu_asleep {
                    let since = *gpu_d3_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= Duration::from_secs(8) {
                        for dev in &devices {
                            if let Some(parent_id) = &dev.parent_id {
                                let parent_state =
                                    crate::dgpu_power::read_devnode_power_state(parent_id);
                                if parent_state.is_awake() {
                                    info!(
                                        "Parent HDA controller {} stuck in D0 while GPU is D3; running cold-boot settle",
                                        parent_id
                                    );
                                    pnputil_toggle(&dev.instance_id, true);
                                    let deadline = Instant::now() + Duration::from_secs(20);
                                    let mut aborted_for_ac_or_display = false;
                                    while Instant::now() < deadline {
                                        if !crate::dgpu_power::is_on_battery()
                                            || crate::display::query_display_topology()
                                                .any_display_on_nvidia
                                        {
                                            info!(
                                                "Aborting HDMI cold-boot settle — AC or external NVIDIA display connected"
                                            );
                                            aborted_for_ac_or_display = true;
                                            break;
                                        }
                                        if crate::dgpu_power::read_devnode_power_state(parent_id)
                                            .is_asleep_d3()
                                        {
                                            info!("Parent HDA controller {} settled into D3", parent_id);
                                            break;
                                        }
                                        std::thread::sleep(Duration::from_secs(1));
                                    }
                                    if !aborted_for_ac_or_display {
                                        pnputil_toggle(&dev.instance_id, false);
                                    }
                                }
                            }
                        }
                        settled_this_boot = true;
                    }
                } else {
                    gpu_d3_since = None;
                }
            }
        } else {
            gpu_d3_since = None;
            let any_disabled = devices.iter().any(|d| d.disabled);
            if any_disabled || !load_disabled_ids().is_empty() {
                let _ = restore_hdmi_audio();
            }
        }

        std::thread::sleep(Duration::from_secs(3));
    }
}

#[cfg(not(windows))]
pub fn run_hdmi_helper_loop() -> Result<()> {
    anyhow::bail!("gillettectl-helper --hdmi is only supported on Windows")
}
