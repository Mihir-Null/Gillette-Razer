//! Zero-wake Plug and Play (PnP) device power-state and topology queries.
//!
//! Reads `DEVPKEY_Device_PowerData` via `CM_Locate_DevNodeW` + `CM_Get_DevNode_PropertyW`.
//! Unlike NVML, NVAPI, or DXGI, reading PnP power data from the OS Configuration Manager
//! does NOT touch the NVIDIA driver or wake the RTX 4090 from `D3cold` (RTD3).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DgpuPowerState {
    #[default]
    Unknown,
    /// `PowerDeviceD0` (1) — GPU is powered on and active.
    AwakeD0,
    /// `PowerDeviceD3` (4) — GPU is in RTD3 sleep (`D3hot` / `D3cold`).
    AsleepD3,
    /// `PowerDeviceD1` (2) or `PowerDeviceD2` (3) — intermediate low-power state.
    LowPowerOther(u32),
}

impl DgpuPowerState {
    pub fn is_awake(self) -> bool {
        matches!(self, DgpuPowerState::AwakeD0)
    }

    pub fn is_asleep_d3(self) -> bool {
        matches!(self, DgpuPowerState::AsleepD3)
    }
}

/// Parses a Windows `CM_POWER_DATA` binary blob returned by `DEVPKEY_Device_PowerData`.
///
/// Layout:
/// - offset `0..4`: `PD_Size` (`u32`)
/// - offset `4..8`: `PD_MostRecentPowerState` (`DEVICE_POWER_STATE`: 1=D0, 2=D1, 3=D2, 4=D3)
pub fn parse_cm_power_data(raw: &[u8]) -> DgpuPowerState {
    if raw.len() < 8 {
        return DgpuPowerState::Unknown;
    }
    let state = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
    match state {
        1 => DgpuPowerState::AwakeD0,
        4 => DgpuPowerState::AsleepD3,
        2 | 3 => DgpuPowerState::LowPowerOther(state),
        _ => DgpuPowerState::Unknown,
    }
}

pub fn is_nvidia_pci_id(id: &str) -> bool {
    id.to_ascii_uppercase().starts_with(r"PCI\VEN_10DE")
}

pub fn is_nvidia_hda_id(id: &str) -> bool {
    let up = id.to_ascii_uppercase();
    up.starts_with(r"HDAUDIO\FUNC_01&VEN_10DE") && !id.contains('"')
}

/// Returns the first present NVIDIA display adapter PnP instance ID (e.g. `PCI\VEN_10DE&DEV_2757...`).
pub fn find_nvidia_gpu_instance_id() -> Option<String> {
    list_class_device_ids(&GUID_DEVCLASS_DISPLAY)
        .into_iter()
        .find(|id| is_nvidia_pci_id(id))
}

/// Reads the current PnP power state of the NVIDIA display adapter without waking it.
pub fn read_nvidia_gpu_power_state() -> DgpuPowerState {
    let Some(id) = find_nvidia_gpu_instance_id() else {
        return DgpuPowerState::Unknown;
    };
    read_devnode_power_state(&id)
}

/// Reads `DEVPKEY_Device_PowerData` for any PnP device instance ID without waking the device.
pub fn read_devnode_power_state(instance_id: &str) -> DgpuPowerState {
    #[cfg(windows)]
    {
        if let Some(raw) = get_devnode_property_bytes(instance_id, &DEVPKEY_DEVICE_POWERDATA_FMTID, 32, 64) {
            return parse_cm_power_data(&raw);
        }
        DgpuPowerState::Unknown
    }
    #[cfg(not(windows))]
    {
        let _ = instance_id;
        DgpuPowerState::AwakeD0
    }
}

/// Returns all present NVIDIA HDMI/DisplayPort audio endpoint instance IDs (`HDAUDIO\FUNC_01&VEN_10DE...`).
pub fn list_nvidia_hdmi_audio_devices() -> Vec<String> {
    list_class_device_ids(&GUID_DEVCLASS_MEDIA)
        .into_iter()
        .filter(|id| is_nvidia_hda_id(id))
        .collect()
}

/// Returns the parent PCI device instance ID (`DEVPKEY_Device_Parent`) for a given device if it is an NVIDIA PCI device.
pub fn get_nvidia_parent_controller(device_id: &str) -> Option<String> {
    let parent = get_devnode_property_string(device_id, &DEVPKEY_DEVICE_PARENT_FMTID, 8)?;
    if is_nvidia_pci_id(&parent) {
        Some(parent)
    } else {
        None
    }
}

/// Returns the PnP problem code (`DEVPKEY_Device_ProblemCode`): `22` = disabled, `0` = OK, `None` = missing/unreadable.
pub fn get_device_problem_code(instance_id: &str) -> Option<u32> {
    #[cfg(windows)]
    {
        let raw = get_devnode_property_bytes(instance_id, &DEVPKEY_DEVICE_PARENT_FMTID, 3, 8)?;
        if raw.len() >= 4 {
            Some(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
        } else {
            None
        }
    }
    #[cfg(not(windows))]
    {
        let _ = instance_id;
        Some(0)
    }
}

/// Returns true if the system is currently running on DC (battery) power.
pub fn is_on_battery() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
        unsafe {
            let mut sps: SYSTEM_POWER_STATUS = std::mem::zeroed();
            if GetSystemPowerStatus(&mut sps) != 0 {
                return sps.ACLineStatus == 0;
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RawGuid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

// {4d36e968-e325-11ce-bfc1-08002be10318}
pub const GUID_DEVCLASS_DISPLAY: RawGuid = RawGuid {
    data1: 0x4d36_e968,
    data2: 0xe325,
    data3: 0x11ce,
    data4: [0xbf, 0xc1, 0x08, 0x00, 0x2b, 0xe1, 0x03, 0x18],
};

// {4d36e96c-e325-11ce-bfc1-08002be10318}
pub const GUID_DEVCLASS_MEDIA: RawGuid = RawGuid {
    data1: 0x4d36_e96c,
    data2: 0xe325,
    data3: 0x11ce,
    data4: [0xbf, 0xc1, 0x08, 0x00, 0x2b, 0xe1, 0x03, 0x18],
};

// {a45c254e-df1c-4efd-8020-67d146a850e0} (DEVPKEY_Device_PowerData, pid=32)
#[cfg(windows)]
const DEVPKEY_DEVICE_POWERDATA_FMTID: RawGuid = RawGuid {
    data1: 0xa45c_254e,
    data2: 0xdf1c,
    data3: 0x4efd,
    data4: [0x80, 0x20, 0x67, 0xd1, 0x46, 0xa8, 0x50, 0xe0],
};

// {4340a6c5-93fa-4706-972c-7b648008a5a7} (DEVPKEY_Device_Parent pid=8, ProblemCode pid=3)
const DEVPKEY_DEVICE_PARENT_FMTID: RawGuid = RawGuid {
    data1: 0x4340_a6c5,
    data2: 0x93fa,
    data3: 0x4706,
    data4: [0x97, 0x2c, 0x7b, 0x64, 0x80, 0x08, 0xa5, 0xa7],
};

#[cfg(windows)]
fn to_win_guid(g: &RawGuid) -> windows_sys::core::GUID {
    windows_sys::core::GUID {
        data1: g.data1,
        data2: g.data2,
        data3: g.data3,
        data4: g.data4,
    }
}

pub fn list_class_device_ids(class_guid: &RawGuid) -> Vec<String> {
    #[cfg(windows)]
    {
        use std::ptr;
        use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
            SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
            SetupDiGetDeviceInstanceIdW, DIGCF_PRESENT, SP_DEVINFO_DATA,
        };

        let mut ids = Vec::new();
        let guid = to_win_guid(class_guid);
        unsafe {
            let set = SetupDiGetClassDevsW(&guid, ptr::null(), ptr::null_mut(), DIGCF_PRESENT);
            if set == -1isize || set == 0isize {
                return ids;
            }
            let mut idx = 0u32;
            loop {
                let mut info: SP_DEVINFO_DATA = std::mem::zeroed();
                info.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
                if SetupDiEnumDeviceInfo(set, idx, &mut info) == 0 {
                    break;
                }
                idx += 1;

                let mut buf = [0u16; 512];
                let mut req = 0u32;
                if SetupDiGetDeviceInstanceIdW(
                    set,
                    &info,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut req,
                ) != 0
                {
                    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                    ids.push(String::from_utf16_lossy(&buf[..len]));
                }
            }
            SetupDiDestroyDeviceInfoList(set);
        }
        ids
    }
    #[cfg(not(windows))]
    {
        let _ = class_guid;
        Vec::new()
    }
}

#[cfg(windows)]
fn get_devnode_property_bytes(
    instance_id: &str,
    fmtid: &RawGuid,
    pid: u32,
    max_size: usize,
) -> Option<Vec<u8>> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_DevNode_PropertyW, CM_Locate_DevNodeW, CM_LOCATE_DEVNODE_NORMAL, CR_SUCCESS,
    };
    use windows_sys::Win32::Devices::Properties::DEVPROPKEY;

    let mut wide: Vec<u16> = instance_id.encode_utf16().collect();
    wide.push(0);

    unsafe {
        let mut dev_inst: u32 = 0;
        if CM_Locate_DevNodeW(&mut dev_inst, wide.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS {
            return None;
        }
        let key = DEVPROPKEY {
            fmtid: to_win_guid(fmtid),
            pid,
        };
        let mut prop_type: u32 = 0;
        let mut size = max_size as u32;
        let mut buf = vec![0u8; max_size];
        let cr = CM_Get_DevNode_PropertyW(
            dev_inst,
            &key,
            &mut prop_type,
            buf.as_mut_ptr(),
            &mut size,
            0,
        );
        if cr != CR_SUCCESS {
            return None;
        }
        buf.truncate(size as usize);
        Some(buf)
    }
}

fn get_devnode_property_string(instance_id: &str, fmtid: &RawGuid, pid: u32) -> Option<String> {
    #[cfg(windows)]
    {
        let raw = get_devnode_property_bytes(instance_id, fmtid, pid, 2048)?;
        if raw.len() < 2 {
            return None;
        }
        let u16s: Vec<u16> = raw
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let len = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
        Some(String::from_utf16_lossy(&u16s[..len]))
    }
    #[cfg(not(windows))]
    {
        let _ = (instance_id, fmtid, pid);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cm_power_data_states() {
        let mut d0 = [0u8; 56];
        d0[0..4].copy_from_slice(&56u32.to_le_bytes());
        d0[4..8].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(parse_cm_power_data(&d0), DgpuPowerState::AwakeD0);
        assert!(parse_cm_power_data(&d0).is_awake());

        let mut d3 = [0u8; 56];
        d3[4..8].copy_from_slice(&4u32.to_le_bytes());
        assert_eq!(parse_cm_power_data(&d3), DgpuPowerState::AsleepD3);
        assert!(parse_cm_power_data(&d3).is_asleep_d3());

        assert_eq!(parse_cm_power_data(&[1, 2, 3]), DgpuPowerState::Unknown);
    }

    #[test]
    fn matches_nvidia_ids() {
        assert!(is_nvidia_pci_id(r"PCI\VEN_10DE&DEV_2757&SUBSYS_30071A58\4&1234"));
        assert!(!is_nvidia_pci_id(r"PCI\VEN_8086&DEV_A788\3&11583659"));
        assert!(is_nvidia_hda_id(r"HDAUDIO\FUNC_01&VEN_10DE&DEV_00A4&SUBSYS_00000000\5&123"));
        assert!(!is_nvidia_hda_id("HDAUDIO\\FUNC_01&VEN_10DE\"injected"));
    }
}
