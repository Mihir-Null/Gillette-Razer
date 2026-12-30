//! Loopback JSON-RPC protocol between `gillettectl-daemon` and GUI/CLI,
//! plus atomic `%LOCALAPPDATA%\GilletteCtl\status.json` writer for YASB.

use crate::config::{status_json_path, AppMode, GilletteCtlConfig};
use crate::wakes::{WakeEvent, WakeSuspect};
use anyhow::Result;
use razer_hid::blade18::KeyboardEffect;
use razer_hid::cooling_pad::PadRgbEffect;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;
use telemetry::SystemTelemetry;
use win_platform::conflicts::ConflictWarning;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub active_mode: AppMode,
    pub auto_switch_enabled: bool,
    pub manual_override_locked: bool,
    pub blade_connected: bool,
    pub pad_connected: bool,
    pub blade_fan_rpm: u16,
    pub pad_fan_rpm: u16,
    pub battery_care_enabled: bool,
    pub battery_care_limit: u8,
    pub one_time_full_charge: bool,
    pub hard_disable_dgpu: bool,
    #[serde(default)]
    pub umd_block_enabled: bool,
    #[serde(default)]
    pub umd_block_helper_connected: bool,
    #[serde(default)]
    pub umd_block_wanted: bool,
    #[serde(default)]
    pub umd_block_active: bool,
    #[serde(default)]
    pub external_display_on_nvidia: bool,
    #[serde(default)]
    pub recent_wakes: Vec<WakeEvent>,
    #[serde(default)]
    pub wake_suspects: Vec<WakeSuspect>,
    #[serde(default)]
    pub stale_gpu_procs: Vec<String>,
    pub telemetry: SystemTelemetry,
    pub conflicts: Vec<ConflictWarning>,
    pub last_event: String,
    pub updated_at_iso: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcRequest {
    GetStatus,
    GetConfig,
    SetMode {
        mode: AppMode,
        lock_override: bool,
    },
    SetAutoSwitch(bool),
    SetPadManualRpm(Option<u16>),
    SetBladeManualRpm(Option<u16>),
    RestoreAutoFans,
    SetBatteryCare {
        enabled: bool,
        limit_percent: u8,
        one_time_full: bool,
    },
    SetUmdBlock(bool),
    SetHardDisableDgpu(bool),
    CloseGpuProcesses {
        names: Vec<String>,
    },
    SetLighting {
        kb_brightness: u8,
        kb_effect: KeyboardEffect,
        kb_color: [u8; 3],
        logo_on: bool,
        pad_effect: PadRgbEffect,
        pad_color: [u8; 3],
        pad_brightness: u8,
    },
    UpdateConfig(Box<GilletteCtlConfig>),
    Ping,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcResponse {
    Status(Box<DaemonStatus>),
    Config(Box<GilletteCtlConfig>),
    Ok(String),
    Error(String),
}

pub fn send_ipc(port: u16, req: &IpcRequest) -> Result<IpcResponse> {
    let mut stream = TcpStream::connect_timeout(
        &format!("127.0.0.1:{}", port).parse()?,
        Duration::from_millis(800),
    )?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;

    let mut line = serde_json::to_string(req)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line)?;
    Ok(serde_json::from_str(&resp_line)?)
}

/// Write `status.json` atomically for YASB status bar consumption.
pub fn write_yasb_status(status: &DaemonStatus) -> Result<()> {
    let path = status_json_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(status)?;
    std::fs::write(&tmp, json)?;
    let _ = std::fs::rename(&tmp, &path);
    Ok(())
}
