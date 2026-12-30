//! GilletteCtl CLI (`gillettectl`) for scripting, hotkeys, YASB, and live hardware probing.

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use core_engine::config::{AppMode, GilletteCtlConfig};
use core_engine::ipc::{send_ipc, IpcRequest, IpcResponse};
use razer_hid::blade18::Blade18Device;
use razer_hid::cooling_pad::CoolingPadDevice;
use razer_hid::{BLADE_18_2023_PID, COOLING_PAD_PID, RAZER_VID};
use std::sync::Arc;
use telemetry::system::TelemetryCollector;

#[derive(Parser)]
#[command(
    name = "gillettectl",
    about = "GilletteCtl — unified controller CLI for Razer Blade 18 & Cooling Pad"
)]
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
    /// Enable or disable Mobile UMD DLL lock signaling (requires gillettectl-helper --block)
    UmdBlock {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Manual fan control (`pad <rpm|off|auto>` or `blade <rpm|auto>`)
    Fan { target: String, value: String },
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
    /// Read-only live HID, PnP D-state, Battery IOCTL, Display, HDMI & UMD diagnostic probe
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
                        let gpu_line = if st.telemetry.gpu.sleeping_d3 {
                            "GPU: D3 Sleep (0 W, zero-wake)".to_string()
                        } else {
                            format!(
                                "GPU: {:.1}C {:.1}W/{:.0}W P{} ({}% util)",
                                st.telemetry.gpu.temp_c,
                                st.telemetry.gpu.power_w,
                                st.telemetry.gpu.enforced_limit_w,
                                st.telemetry.gpu.pstate,
                                st.telemetry.gpu.gpu_util_pct,
                            )
                        };
                        let batt_line = if st.telemetry.battery.available {
                            let est = st
                                .telemetry
                                .battery
                                .est_runtime_mins
                                .map(|m| format!(" ~{}h{}m", m / 60, m % 60))
                                .unwrap_or_default();
                            let rate_str = if st.telemetry.battery.discharging {
                                format!("-{:.1}W", st.telemetry.battery.rate_w.abs())
                            } else if st.telemetry.battery.charging {
                                format!("+{:.1}W chg", st.telemetry.battery.rate_w.abs())
                            } else {
                                format!("{:.1}W", st.telemetry.battery.rate_w)
                            };
                            format!(
                                "Batt: {}% ({}, {:.1}Wh, health {:.0}%, {} cyc{}) AC={}",
                                st.telemetry.battery_pct,
                                rate_str,
                                st.telemetry.battery.remaining_wh,
                                st.telemetry.battery.health_pct,
                                st.telemetry.battery.cycle_count,
                                est,
                                st.telemetry.ac_online
                            )
                        } else {
                            format!(
                                "Batt: {}% (AC={})",
                                st.telemetry.battery_pct, st.telemetry.ac_online
                            )
                        };
                        println!(
                            "CPU: {:.1}% ({:.1}C) | {} | {}",
                            st.telemetry.cpu_usage_pct, st.telemetry.cpu_temp_c, gpu_line, batt_line
                        );
                        println!(
                            "Guards: UMD-Lock={} (helper={}, wanted={}, holding={}) | ExtDisplayOnNVIDIA={}",
                            st.umd_block_enabled,
                            st.umd_block_helper_connected,
                            st.umd_block_wanted,
                            st.umd_block_active,
                            st.external_display_on_nvidia
                        );
                        if !st.stale_gpu_procs.is_empty() {
                            println!(
                                "[WARN] {} user app(s) keeping RTX 4090 awake on battery: {}",
                                st.stale_gpu_procs.len(),
                                st.stale_gpu_procs.join(", ")
                            );
                        }
                        if !st.wake_suspects.is_empty() {
                            print!("Top Battery dGPU Wake Suspects: ");
                            for (i, s) in st.wake_suspects.iter().enumerate() {
                                if i > 0 {
                                    print!(", ");
                                }
                                print!(
                                    "{} ({}/{} wakes, {:.0}%)",
                                    s.process_name,
                                    s.wakes_seen,
                                    s.total_wakes,
                                    s.confidence * 100.0
                                );
                            }
                            println!();
                        }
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
        Cmd::UmdBlock { state } => {
            let resp = send_ipc(cli.port, &IpcRequest::SetUmdBlock(state == "on"))?;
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
            let cfg = GilletteCtlConfig::load_or_create()?;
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
    println!("=== GilletteCtl Read-Only Hardware & Power Probe ===");
    #[cfg(windows)]
    {
        use razer_hid::transport::win32::WinHidTransport;
        match WinHidTransport::open(RAZER_VID, BLADE_18_2023_PID, Some("mi_02")) {
            Ok(t) => {
                let blade = Blade18Device::new(Arc::new(t));
                println!(
                    "Blade 18 (1532:02A0): {}",
                    serde_json::to_string_pretty(&blade.probe())?
                );
            }
            Err(e) => println!("Blade 18 (1532:02A0) unavailable: {}", e),
        }
        match WinHidTransport::open(RAZER_VID, COOLING_PAD_PID, Some("mi_00")) {
            Ok(t) => {
                let pad = CoolingPadDevice::new(Arc::new(t));
                println!(
                    "Cooling Pad (1532:0F43): {}",
                    serde_json::to_string_pretty(&pad.probe())?
                );
            }
            Err(e) => println!("Cooling Pad (1532:0F43) unavailable: {}", e),
        }
    }
    #[cfg(not(windows))]
    {
        use razer_hid::transport::MockTransport;
        let blade = Blade18Device::new(Arc::new(MockTransport::new(RAZER_VID, BLADE_18_2023_PID)));
        let pad = CoolingPadDevice::new(Arc::new(MockTransport::new(RAZER_VID, COOLING_PAD_PID)));
        println!(
            "(Mock) Blade 18: {}",
            serde_json::to_string_pretty(&blade.probe())?
        );
        println!(
            "(Mock) Cooling Pad: {}",
            serde_json::to_string_pretty(&pad.probe())?
        );
    }

    let pnp = win_platform::dgpu_power::read_nvidia_gpu_power_state();
    println!("dGPU PnP Power State (zero-wake): {:?}", pnp);

    let topo = win_platform::display::query_display_topology();
    println!(
        "Display Topology (zero-wake): {}",
        serde_json::to_string_pretty(&topo)?
    );

    let hdmi = win_platform::hdmi::list_nvidia_hdmi_audio_devices();
    println!(
        "NVIDIA HDMI Audio Devices ({}): {}",
        hdmi.len(),
        serde_json::to_string_pretty(&hdmi)?
    );

    let umd_dlls = win_platform::umd_block::discover_nvidia_umd_dlls();
    println!("Discovered NVIDIA UMD DLLs: {}", umd_dlls.len());

    let mut tel = TelemetryCollector::new();
    let snap = tel.poll();
    println!("Telemetry: {}", serde_json::to_string_pretty(&snap)?);
    Ok(())
}
