//! Razer Laptop Cooling Pad (RC21-0230, VID 1532 / PID 0F43) HID Driver.
//!
//! Wire protocol replicated byte-for-byte from `FanControl.RazerCoolingPadPlugin`,
//! `padctl` (`hbmartin/razer-cooling-pad-mac`), and OpenRazer `razerchromacommon.c`:
//! - Fan set:  tx=0x02, class=0x0D, cmd=0x01, args=[0x01, 0x05, lo, hi] where u16 LE = RPM / 50 (500..=3200)
//! - Fan off:  tx=0x02, class=0x0D, cmd=0x10, args=[0x00, 0x06]
//! - Fan read: plain GetFeature -> RPM/50 at packet bytes 10..=11 (args[2..=3])
//! - RGB:      tx=0x1F, class=0x0F, cmd=0x02 (effects) / 0x03 (18-LED custom frame) / 0x04 (brightness)

use crate::packet::RazerPacket;
use crate::transport::HidTransport;
use crate::Result;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const PAD_FAN_TX: u8 = 0x02;
const PAD_RGB_TX: u8 = 0x1F;
const PAD_WAIT_MS: u64 = 12;

pub const PAD_MIN_RPM: u16 = 500;
pub const PAD_MAX_RPM: u16 = 3200;
pub const PAD_RPM_STEP: u16 = 50;
pub const PAD_LED_COUNT: usize = 18;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PadRgbEffect {
    Off,
    Static,
    Breathing,
    Spectrum,
    Wave,
    /// Dynamic 18-LED thermal gauge (green -> amber -> red based on live temp)
    ThermalMeter,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoolingPadProbeReport {
    pub device_path: String,
    pub firmware_version: Option<String>,
    pub last_commanded_rpm: Option<u16>,
}

pub struct CoolingPadDevice {
    transport: Arc<dyn HidTransport>,
}

impl CoolingPadDevice {
    pub fn new(transport: Arc<dyn HidTransport>) -> Self {
        Self { transport }
    }

    /// Quantize requested RPM to 0 (off) or 500..=3200 in 50-RPM steps.
    pub fn quantize_rpm(rpm: u16) -> u16 {
        if rpm < PAD_MIN_RPM / 2 {
            return 0;
        }
        let clamped = rpm.clamp(PAD_MIN_RPM, PAD_MAX_RPM);
        ((clamped + PAD_RPM_STEP / 2) / PAD_RPM_STEP) * PAD_RPM_STEP
    }

    /// Command exact RPM (0 turns fan completely off; 500..=3200 rounded to nearest 50 RPM).
    pub fn set_rpm(&self, rpm: u16) -> Result<u16> {
        let q = Self::quantize_rpm(rpm);
        if q == 0 {
            self.set_fan_off()?;
            return Ok(0);
        }
        let step_val = (q / PAD_RPM_STEP).to_le_bytes();
        let pkt = RazerPacket::new(PAD_FAN_TX, 0x0D, 0x01, &[0x01, 0x05, step_val[0], step_val[1]]);
        self.transport.send_and_receive(&pkt, PAD_WAIT_MS)?;
        Ok(q)
    }

    /// Shut the cooling pad blower completely off (`0x0D/0x10`, args `[0x00, 0x06]`).
    pub fn set_fan_off(&self) -> Result<()> {
        let pkt = RazerPacket::new(PAD_FAN_TX, 0x0D, 0x10, &[0x00, 0x06]);
        self.transport.send_and_receive(&pkt, PAD_WAIT_MS)?;
        Ok(())
    }

    /// Read back last commanded RPM (note: hardware has no physical tachometer).
    pub fn get_rpm(&self) -> Result<u16> {
        let resp = self.transport.get_feature_raw()?;
        let steps = u16::from_le_bytes([resp.args[2], resp.args[3]]);
        Ok(steps.saturating_mul(PAD_RPM_STEP))
    }

    pub fn set_brightness(&self, brightness: u8) -> Result<()> {
        let pkt = RazerPacket::new(PAD_RGB_TX, 0x0F, 0x04, &[0x01, 0x00, brightness]);
        self.transport.send_and_receive(&pkt, PAD_WAIT_MS)?;
        Ok(())
    }

    pub fn set_effect(&self, effect: PadRgbEffect, rgb: [u8; 3]) -> Result<()> {
        let args: Vec<u8> = match effect {
            PadRgbEffect::Off => vec![0x01, 0x00, 0x00, 0x00, 0x00, 0x00],
            PadRgbEffect::Static => vec![0x01, 0x00, 0x01, 0x00, 0x00, 0x01, rgb[0], rgb[1], rgb[2]],
            PadRgbEffect::Breathing => vec![0x01, 0x00, 0x02, 0x01, 0x00, 0x01, rgb[0], rgb[1], rgb[2]],
            PadRgbEffect::Spectrum => vec![0x01, 0x00, 0x03, 0x00, 0x00, 0x00],
            PadRgbEffect::Wave => vec![0x01, 0x00, 0x04, 0x01, 0x28, 0x00],
            PadRgbEffect::ThermalMeter => return self.render_thermal_meter(50.0),
        };
        let pkt = RazerPacket::new(PAD_RGB_TX, 0x0F, 0x02, &args);
        self.transport.send_and_receive(&pkt, PAD_WAIT_MS)?;
        Ok(())
    }

    /// Render a live 18-LED thermal gauge across the Cooling Pad strip (40°C = cool green, 90°C = full red).
    pub fn render_thermal_meter(&self, temp_c: f32) -> Result<()> {
        let frac = ((temp_c - 40.0) / 50.0).clamp(0.0, 1.0);
        let lit = ((frac * PAD_LED_COUNT as f32).round() as usize).clamp(1, PAD_LED_COUNT);

        // Custom frame store: class 0x0F, cmd 0x03, args [0x00, 0x00, row=0, start=0, stop=17, rgb...]
        let mut args = Vec::with_capacity(5 + PAD_LED_COUNT * 3);
        args.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, (PAD_LED_COUNT - 1) as u8]);
        for i in 0..PAD_LED_COUNT {
            if i < lit {
                let t = i as f32 / (PAD_LED_COUNT - 1) as f32;
                let r = (t * 255.0) as u8;
                let g = ((1.0 - t) * 220.0) as u8;
                let b = 20u8;
                args.extend_from_slice(&[r, g, b]);
            } else {
                args.extend_from_slice(&[0, 0, 0]);
            }
        }
        let store = RazerPacket::new(PAD_RGB_TX, 0x0F, 0x03, &args);
        self.transport.send_and_receive(&store, PAD_WAIT_MS)?;

        let apply = RazerPacket::new(PAD_RGB_TX, 0x0F, 0x02, &[0x00, 0x00, 0x08]).with_data_size(0x0C);
        self.transport.send_and_receive(&apply, PAD_WAIT_MS)?;
        Ok(())
    }

    pub fn get_firmware_version(&self) -> Result<String> {
        let pkt = RazerPacket::new(PAD_RGB_TX, 0x00, 0x81, &[0x00, 0x00]);
        let resp = self.transport.send_and_receive(&pkt, PAD_WAIT_MS)?;
        Ok(format!("v{}.{:02}", resp.args[0], resp.args[1]))
    }

    pub fn probe(&self) -> CoolingPadProbeReport {
        CoolingPadProbeReport {
            device_path: self.transport.device_info().path,
            firmware_version: self.get_firmware_version().ok(),
            last_commanded_rpm: self.get_rpm().ok(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::MockTransport;
    use crate::{COOLING_PAD_PID, RAZER_VID};

    #[test]
    fn quantizes_and_encodes_rpm_correctly() {
        assert_eq!(CoolingPadDevice::quantize_rpm(0), 0);
        assert_eq!(CoolingPadDevice::quantize_rpm(200), 0);
        assert_eq!(CoolingPadDevice::quantize_rpm(500), 500);
        assert_eq!(CoolingPadDevice::quantize_rpm(1524), 1500);
        assert_eq!(CoolingPadDevice::quantize_rpm(1526), 1550);
        assert_eq!(CoolingPadDevice::quantize_rpm(4000), 3200);

        let mock = Arc::new(MockTransport::new(RAZER_VID, COOLING_PAD_PID));
        let pad = CoolingPadDevice::new(mock.clone());
        assert_eq!(pad.set_rpm(3200).unwrap(), 3200);
        let pkt = mock.last_packet().unwrap();
        assert_eq!(pkt.command_class, 0x0D);
        assert_eq!(pkt.command_id, 0x01);
        assert_eq!(&pkt.args[..4], &[0x01, 0x05, 64, 0]);

        pad.set_fan_off().unwrap();
        let off_pkt = mock.last_packet().unwrap();
        assert_eq!(off_pkt.command_class, 0x0D);
        assert_eq!(off_pkt.command_id, 0x10);
        assert_eq!(&off_pkt.args[..2], &[0x00, 0x06]);
    }
}
