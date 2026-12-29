pub mod blade18;
pub mod cooling_pad;
pub mod packet;
pub mod transport;

pub const RAZER_VID: u16 = 0x1532;
pub const BLADE_18_2023_PID: u16 = 0x02A0;
pub const COOLING_PAD_PID: u16 = 0x0F43;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum HidError {
    #[error("device not found (VID={vid:#06x}, PID={pid:#06x})")]
    DeviceNotFound { vid: u16, pid: u16 },
    #[error("HID I/O error: {0}")]
    Io(String),
    #[error("device returned error status {0:#04x}")]
    DeviceStatus(u8),
    #[error("invalid response CRC (expected {expected:#04x}, got {actual:#04x})")]
    BadCrc { expected: u8, actual: u8 },
    #[error("invalid parameter: {0}")]
    InvalidParam(String),
}

pub type Result<T> = std::result::Result<T, HidError>;
