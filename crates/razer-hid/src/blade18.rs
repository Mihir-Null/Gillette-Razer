//! Razer Blade 18 (2023, RZ09-0484, VID 1532 / PID 02A0) EC HID Driver.
//!
//! Protocol based on community-verified `razer-ctl` / `blade-helper` / `Razer-Linux`
//! 90-byte feature report command tables (transaction ID `0x1F` for Blade EC).

use crate::packet::RazerPacket;
use crate::transport::HidTransport;
use crate::{HidError, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const BLADE_TX_ID: u8 = 0x1F;
const BLADE_WAIT_MS: u64 = 15;

pub const BLADE_MIN_MANUAL_RPM: u16 = 3200;
pub const BLADE_MAX_MANUAL_RPM: u16 = 5300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PerfMode {
    Balanced,
    Gaming,
    Creator,
    Custom,
    Silent,
}

impl PerfMode {
    pub fn to_wire(self) -> u8 {
        match self {
            PerfMode::Balanced => 0x00,
            PerfMode::Gaming => 0x01,
            PerfMode::Creator => 0x02,
            PerfMode::Custom => 0x04,
            PerfMode::Silent => 0x05,
        }
    }

    pub fn from_wire(v: u8) -> Option<Self> {
        match v {
            0x00 => Some(PerfMode::Balanced),
            0x01 => Some(PerfMode::Gaming),
            0x02 => Some(PerfMode::Creator),
            0x04 => Some(PerfMode::Custom),
            0x05 => Some(PerfMode::Silent),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CpuBoost {
    Low = 0,
    Medium = 1,
    High = 2,
    Boost = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GpuBoost {
    Low = 0,
    Medium = 1,
    High = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyboardEffect {
    Off,
    Static,
    Breathing,
    Spectrum,
    Wave,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BladeProbeReport {
    pub device_path: String,
    pub perf_mode_raw: Option<u8>,
    pub fan_rpm: Option<u16>,
    pub battery_care_enabled: Option<bool>,
    pub battery_care_limit: Option<u8>,
    pub keyboard_brightness: Option<u8>,
}

pub struct Blade18Device {
    transport: Arc<dyn HidTransport>,
}

impl Blade18Device {
    pub fn new(transport: Arc<dyn HidTransport>) -> Self {
        Self { transport }
    }

    /// Set Blade 18 EC performance mode (class 0x0D, cmd 0x02).
    /// `fan_manual`: false = Auto fan curve, true = Manual RPM override.
    pub fn set_perf_mode(&self, mode: PerfMode, fan_manual: bool) -> Result<()> {
        let fan_flag = if fan_manual { 0x01 } else { 0x00 };
        let pkt = RazerPacket::new(BLADE_TX_ID, 0x0D, 0x02, &[0x00, 0x01, mode.to_wire(), fan_flag]);
        self.transport.send_and_receive(&pkt, BLADE_WAIT_MS)?;
        Ok(())
    }

    pub fn get_perf_mode(&self) -> Result<u8> {
        let pkt = RazerPacket::new(BLADE_TX_ID, 0x0D, 0x82, &[0x00, 0x01, 0x00, 0x00]);
        let resp = self.transport.send_and_receive(&pkt, BLADE_WAIT_MS)?;
        Ok(resp.args[2])
    }

    /// Set Custom-mode CPU boost tier (class 0x0D, cmd 0x07, id 0x01).
    pub fn set_cpu_boost(&self, boost: CpuBoost) -> Result<()> {
        let pkt = RazerPacket::new(BLADE_TX_ID, 0x0D, 0x07, &[0x00, 0x01, boost as u8]);
        self.transport.send_and_receive(&pkt, BLADE_WAIT_MS)?;
        Ok(())
    }

    /// Set Custom-mode GPU boost tier (class 0x0D, cmd 0x07, id 0x02).
    pub fn set_gpu_boost(&self, boost: GpuBoost) -> Result<()> {
        let pkt = RazerPacket::new(BLADE_TX_ID, 0x0D, 0x07, &[0x00, 0x02, boost as u8]);
        self.transport.send_and_receive(&pkt, BLADE_WAIT_MS)?;
        Ok(())
    }

    /// Set manual fan RPM (clamped to 3200..=5300 RPM, encoded in 100-RPM steps on class 0x0D, cmd 0x01).
    pub fn set_fan_rpm(&self, rpm: u16) -> Result<u16> {
        let clamped = rpm.clamp(BLADE_MIN_MANUAL_RPM, BLADE_MAX_MANUAL_RPM);
        let step = (clamped / 100) as u8;
        // Fan 1 (CPU/left) & Fan 2 (GPU/right)
        let pkt1 = RazerPacket::new(BLADE_TX_ID, 0x0D, 0x01, &[0x00, 0x01, step]);
        self.transport.send_and_receive(&pkt1, BLADE_WAIT_MS)?;
        let pkt2 = RazerPacket::new(BLADE_TX_ID, 0x0D, 0x01, &[0x00, 0x02, step]);
        let _ = self.transport.send_and_receive(&pkt2, BLADE_WAIT_MS);
        Ok(step as u16 * 100)
    }

    pub fn get_fan_rpm(&self) -> Result<u16> {
        let pkt = RazerPacket::new(BLADE_TX_ID, 0x0D, 0x81, &[0x00, 0x01, 0x00]);
        let resp = self.transport.send_and_receive(&pkt, BLADE_WAIT_MS)?;
        Ok(resp.args[2] as u16 * 100)
    }

    /// Restore EC automatic fan management (mandatory failsafe).
    pub fn restore_auto_fans(&self) -> Result<()> {
        self.set_perf_mode(PerfMode::Balanced, false)
    }

    /// Set Battery Care charge limit (50..=80% in 5% increments, class 0x07, cmd 0x12).
    /// Bit 7 (0x80) enables battery health optimizer; bits 0..6 hold percentage.
    pub fn set_battery_care(&self, enabled: bool, limit_percent: u8) -> Result<()> {
        if enabled && !(50..=80).contains(&limit_percent) {
            return Err(HidError::InvalidParam(format!(
                "battery care limit must be 50..=80, got {}",
                limit_percent
            )));
        }
        let val = if enabled { 0x80 | limit_percent } else { 0x00 };
        let pkt = RazerPacket::new(BLADE_TX_ID, 0x07, 0x12, &[val]);
        self.transport.send_and_receive(&pkt, BLADE_WAIT_MS)?;
        Ok(())
    }

    pub fn get_battery_care(&self) -> Result<(bool, u8)> {
        let pkt = RazerPacket::new(BLADE_TX_ID, 0x07, 0x92, &[0x00]);
        let resp = self.transport.send_and_receive(&pkt, BLADE_WAIT_MS)?;
        let raw = resp.args[0];
        Ok(((raw & 0x80) != 0, raw & 0x7F))
    }

    /// Set keyboard backlight brightness (0..=255, class 0x0E, cmd 0x04).
    pub fn set_keyboard_brightness(&self, brightness: u8) -> Result<()> {
        let pkt = RazerPacket::new(BLADE_TX_ID, 0x0E, 0x04, &[0x01, brightness]);
        self.transport.send_and_receive(&pkt, BLADE_WAIT_MS)?;
        Ok(())
    }

    pub fn get_keyboard_brightness(&self) -> Result<u8> {
        let pkt = RazerPacket::new(BLADE_TX_ID, 0x0E, 0x84, &[0x01, 0x00]);
        let resp = self.transport.send_and_receive(&pkt, BLADE_WAIT_MS)?;
        Ok(resp.args[1])
    }

    /// Set keyboard Chroma matrix effect (class 0x0F, cmd 0x02).
    pub fn set_keyboard_effect(&self, effect: KeyboardEffect, rgb: [u8; 3]) -> Result<()> {
        let args: Vec<u8> = match effect {
            KeyboardEffect::Off => vec![0x01, 0x05, 0x00, 0x00, 0x00, 0x00],
            KeyboardEffect::Static => vec![0x01, 0x05, 0x01, 0x00, 0x00, 0x01, rgb[0], rgb[1], rgb[2]],
            KeyboardEffect::Breathing => vec![0x01, 0x05, 0x02, 0x01, 0x00, 0x01, rgb[0], rgb[1], rgb[2]],
            KeyboardEffect::Spectrum => vec![0x01, 0x05, 0x03, 0x00, 0x00, 0x00],
            KeyboardEffect::Wave => vec![0x01, 0x05, 0x04, 0x01, 0x28, 0x00],
        };
        let pkt = RazerPacket::new(BLADE_TX_ID, 0x0F, 0x02, &args);
        self.transport.send_and_receive(&pkt, BLADE_WAIT_MS)?;
        Ok(())
    }

    /// Toggle lid logo LED (class 0x03, cmd 0x00, LED 0x04).
    pub fn set_logo_on(&self, on: bool) -> Result<()> {
        let state = if on { 0x01 } else { 0x00 };
        let pkt = RazerPacket::new(BLADE_TX_ID, 0x03, 0x00, &[0x01, 0x04, state]);
        self.transport.send_and_receive(&pkt, BLADE_WAIT_MS)?;
        Ok(())
    }

    /// Read-only hardware diagnostic probe.
    pub fn probe(&self) -> BladeProbeReport {
        let bc = self.get_battery_care().ok();
        BladeProbeReport {
            device_path: self.transport.device_info().path,
            perf_mode_raw: self.get_perf_mode().ok(),
            fan_rpm: self.get_fan_rpm().ok(),
            battery_care_enabled: bc.map(|(e, _)| e),
            battery_care_limit: bc.map(|(_, l)| l),
            keyboard_brightness: self.get_keyboard_brightness().ok(),
        }
    }
}
