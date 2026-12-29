//! Gillette-Razer CLI (`gillette-cli`) for scripting, hotkeys, YASB, and live HID probing.

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use core_engine::config::{AppMode, GilletteRazerConfig};
use core_engine::ipc::{send_ipc, IpcRequest, IpcResponse};
use razer_hid::blade18::Blade18Device;
use razer_hid::transport::HidTransport;
use std::sync::atomic::{AtomicBool, Ordering};
use razer_hid::cooling_pad::CoolingPadDevice;
use razer_hid::{BLADE_18_2023_PID, COOLING_PAD_PID, RAZER_VID};
use std::sync::Arc;
use telemetry::system::TelemetryCollector;

#[derive(Parser)]
#[command(name = "gillette-cli", about = "Razer The Best a Blade Can Get unified controller CLI")]
struct Cli {
    #[arg(long, default_value_t = 48490)]
    port: u16,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Copy, Clone, ValueEnum)]
enum ModeArg {
    Mobile,
    Work,
    Gaming,
}

impl From<ModeArg> for AppMode {
    fn from(m: ModeArg) -> Self {
        match m {
            ModeArg::Mobile => AppMode::Mobile,
            ModeArg::Work => AppMode::Work,
            ModeArg::Gaming => AppMode::Gaming,
        }
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Print current daemon status & live telemetry
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Switch active laptop mode (locks manual override unless --unlock is passed)
    Mode {
        mode: ModeArg,
        #[arg(long)]
        unlock: bool,
    },
    /// Enable or disable automatic mode switching
    Auto {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Manual fan control (`pad <rpm|off|auto>` or `blade <rpm|auto>`)
    Fan {
        target: String,
        value: String,
    },
    /// Configure Battery Care charge limit (50-80%) or one-time 100% top-up
    BatteryCare {
        #[arg(long)]
        limit: Option<u8>,
        #[arg(long)]
        topup: bool,
        #[arg(long)]
        disable: bool,
    },
    /// Emergency restore: Blade Auto fans + Cooling Pad Off
    RestoreAuto,
    /// Read-only live HID & NVML diagnostic probe (safe to run without daemon)
    Probe,
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.cmd {
        Cmd::Probe => run_probe(),
        Cmd::Status { json } => {
            let resp = send_ipc(cli.port, &IpcRequest::GetStatus)?;
            match resp {
                IpcResponse::Status(st) => {
                    if json {
                        println!("{}", serde_json::to_string_pretty(&st)?);
                    } else {
                        println!(
                            "Mode: {} (auto={}, locked={}) | Blade: {} ({} RPM) | Pad: {} ({} RPM)",
                            st.active_mode,
                            st.auto_switch_enabled,
                            st.manual_override_locked,
                            if st.blade_connected { "OK" } else { "OFFLINE" },
                            st.blade_fan_rpm,
                            if st.pad_connected { "OK" } else { "OFFLINE" },
                            st.pad_fan_rpm,
                        );
                        println!(
                            "CPU: {:.1}% ({:.1}C) | GPU: {:.1}C {:.1}W/{:.0}W P{} ({}% util) | Batt: {}% (AC={})",
                            st.telemetry.cpu_usage_pct,
                            st.telemetry.cpu_temp_c,
                            st.telemetry.gpu.temp_c,
                            st.telemetry.gpu.power_w,
                            st.telemetry.gpu.enforced_limit_w,
                            st.telemetry.gpu.pstate,
                            st.telemetry.gpu.gpu_util_pct,
                            st.telemetry.battery_pct,
                            st.telemetry.ac_online,
                        );
                        if st.telemetry.gpu.throttle.sw_thermal_slowdown
                            || st.telemetry.gpu.throttle.sw_power_cap
                        {
                            println!(
                                "GPU Throttle Active: SW_Thermal={} SW_PowerCap={}",
                                st.telemetry.gpu.throttle.sw_thermal_slowdown,
                                st.telemetry.gpu.throttle.sw_power_cap
                            );
                        }
                        if !st.conflicts.is_empty() {
                            for c in &st.conflicts {
                                println!("[{}] {}: {}", c.severity, c.name, c.advice);
                            }
                        }
                    }
                }
                other => println!("{:?}", other),
            }
            Ok(())
        }
        Cmd::Mode { mode, unlock } => {
            let resp = send_ipc(
                cli.port,
                &IpcRequest::SetMode {
                    mode: mode.into(),
                    lock_override: !unlock,
                },
            )?;
            println!("{:?}", resp);
            Ok(())
        }
        Cmd::Auto { state } => {
            let resp = send_ipc(cli.port, &IpcRequest::SetAutoSwitch(state == "on"))?;
            println!("{:?}", resp);
            Ok(())
        }
        Cmd::Fan { target, value } => {
            let req = match target.as_str() {
                "pad" => match value.as_str() {
                    "auto" => IpcRequest::SetPadManualRpm(None),
                    "off" => IpcRequest::SetPadManualRpm(Some(0)),
                    v => IpcRequest::SetPadManualRpm(Some(v.parse()?)),
                },
                "blade" => match value.as_str() {
                    "auto" => IpcRequest::SetBladeManualRpm(None),
                    v => IpcRequest::SetBladeManualRpm(Some(v.parse()?)),
                },
                _ => anyhow::bail!("target must be 'pad' or 'blade'"),
            };
            let resp = send_ipc(cli.port, &req)?;
            println!("{:?}", resp);
            Ok(())
        }
        Cmd::BatteryCare {
            limit,
            topup,
            disable,
        } => {
            let cfg = GilletteRazerConfig::load_or_create()?;
            let req = IpcRequest::SetBatteryCare {
                enabled: !disable,
                limit_percent: limit.unwrap_or(cfg.battery_care.limit_percent),
                one_time_full: topup,
            };
            let resp = send_ipc(cli.port, &req)?;
            println!("{:?}", resp);
            Ok(())
        }
        Cmd::RestoreAuto => {
            let resp = send_ipc(cli.port, &IpcRequest::RestoreAutoFans)?;
            println!("{:?}", resp);
            Ok(())
        }
    }
}

fn run_probe() -> Result<()> {
    println!("=== Gillette-Razer Read-Only Hardware Probe ===");
    #[cfg(windows)]
    {
        use razer_hid::transport::win32::WinHidTransport;
        match WinHidTransport::open(RAZER_VID, BLADE_18_2023_PID, Some("mi_02")) {
            Ok(t) => {
                let blade = Blade18Device::new(Arc::new(t));
                println!("Blade 18 (1532:02A0): {}", serde_json::to_string_pretty(&blade.probe())?);
            }
            Err(e) => println!("Blade 18 (1532:02A0) unavailable: {}", e),
        }
        match WinHidTransport::open(RAZER_VID, COOLING_PAD_PID, Some("mi_00")) {
            Ok(t) => {
                let pad = CoolingPadDevice::new(Arc::new(t));
                println!("Cooling Pad (1532:0F43): {}", serde_json::to_string_pretty(&pad.probe())?);
            }
            Err(e) => println!("Cooling Pad (1532:0F43) unavailable: {}", e),
        }
    }
    #[cfg(not(windows))]
    {
        use razer_hid::transport::MockTransport;
        let blade = Blade18Device::new(Arc::new(MockTransport::new(RAZER_VID, BLADE_18_2023_PID)));
        let pad = CoolingPadDevice::new(Arc::new(MockTransport::new(RAZER_VID, COOLING_PAD_PID)));
        println!("(Mock) Blade 18: {}", serde_json::to_string_pretty(&blade.probe())?);
        println!("(Mock) Cooling Pad: {}", serde_json::to_string_pretty(&pad.probe())?);
    }

    let mut tel = TelemetryCollector::new();
    let snap = tel.poll();
    println!("Telemetry: {}", serde_json::to_string_pretty(&snap)?);
    Ok(())
}
