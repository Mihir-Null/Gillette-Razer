//! Gillette-Razer Background Daemon
//!
//! Owns the USB HID handles (`1532:02A0` + `1532:0F43`) exclusively, runs the coupled
//! thermal loop & auto-switcher, serves loopback JSON-RPC IPC for GUI/CLI, registers
//! global hotkeys (`Ctrl+Alt+1/2/3`), and executes the mandatory failsafe on exit.

use anyhow::Result;
use core_engine::config::{AppMode, GilletteRazerConfig};
use core_engine::controller::BladeController;
use core_engine::ipc::{DaemonStatus, IpcRequest, IpcResponse};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager};
use razer_hid::blade18::Blade18Device;
use razer_hid::transport::HidTransport;
use std::sync::atomic::{AtomicBool, Ordering};
use razer_hid::cooling_pad::CoolingPadDevice;
use razer_hid::{BLADE_18_2023_PID, COOLING_PAD_PID, RAZER_VID};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{info, warn};

fn open_hardware() -> (Option<Blade18Device>, Option<CoolingPadDevice>) {
    #[cfg(windows)]
    {
        use razer_hid::transport::win32::WinHidTransport;
        let blade = match WinHidTransport::open(RAZER_VID, BLADE_18_2023_PID, Some("mi_02")) {
            Ok(t) => {
                info!("Connected Blade 18 (1532:02A0) at {}", t.device_info().path);
                Some(Blade18Device::new(Arc::new(t)))
            }
            Err(e) => {
                warn!("Blade 18 (1532:02A0) not connected: {}", e);
                None
            }
        };
        let pad = match WinHidTransport::open(RAZER_VID, COOLING_PAD_PID, Some("mi_00")) {
            Ok(t) => {
                info!("Connected Cooling Pad (1532:0F43) at {}", t.device_info().path);
                Some(CoolingPadDevice::new(Arc::new(t)))
            }
            Err(e) => {
                warn!("Cooling Pad (1532:0F43) not connected: {}", e);
                None
            }
        };
        (blade, pad)
    }
    #[cfg(not(windows))]
    {
        use razer_hid::transport::MockTransport;
        info!("Non-Windows host detected: running daemon with MockTransport");
        (
            Some(Blade18Device::new(Arc::new(MockTransport::new(RAZER_VID, BLADE_18_2023_PID)))),
            Some(CoolingPadDevice::new(Arc::new(MockTransport::new(RAZER_VID, COOLING_PAD_PID)))),
        )
    }
}

fn handle_request(
    ctrl: &mut BladeController,
    latest_status: &mut DaemonStatus,
    req: IpcRequest,
) -> IpcResponse {
    match req {
        IpcRequest::Ping => IpcResponse::Ok("pong".into()),
        IpcRequest::GetStatus => IpcResponse::Status(Box::new(latest_status.clone())),
        IpcRequest::GetConfig => IpcResponse::Config(Box::new(ctrl.config.clone())),
        IpcRequest::SetMode { mode, lock_override } => {
            ctrl.apply_mode(mode, lock_override);
            *latest_status = ctrl.tick();
            IpcResponse::Status(Box::new(latest_status.clone()))
        }
        IpcRequest::SetAutoSwitch(enabled) => {
            ctrl.config.auto_switch_enabled = enabled;
            if enabled {
                ctrl.manual_override_locked = false;
                ctrl.failsafe_hold = false;
            }
            let _ = ctrl.config.save();
            *latest_status = ctrl.tick();
            IpcResponse::Status(Box::new(latest_status.clone()))
        }
        IpcRequest::SetPadManualRpm(rpm) => {
            if rpm.is_some() {
                ctrl.failsafe_hold = false;
            }
            ctrl.pad_manual_override = rpm;
            *latest_status = ctrl.tick();
            IpcResponse::Status(Box::new(latest_status.clone()))
        }
        IpcRequest::SetBladeManualRpm(rpm) => {
            if rpm.is_some() {
                ctrl.failsafe_hold = false;
            }
            ctrl.blade_manual_override = rpm;
            *latest_status = ctrl.tick();
            IpcResponse::Status(Box::new(latest_status.clone()))
        }
        IpcRequest::RestoreAutoFans => {
            ctrl.enter_failsafe_hold();
            *latest_status = ctrl.tick();
            IpcResponse::Status(Box::new(latest_status.clone()))
        }
        IpcRequest::SetBatteryCare {
            enabled,
            limit_percent,
            one_time_full,
        } => {
            ctrl.config.battery_care.enabled = enabled;
            ctrl.config.battery_care.limit_percent = limit_percent.clamp(50, 80);
            ctrl.config.battery_care.one_time_full_charge = one_time_full;
            ctrl.apply_battery_care();
            let _ = ctrl.config.save();
            *latest_status = ctrl.tick();
            IpcResponse::Status(Box::new(latest_status.clone()))
        }
        IpcRequest::SetHardDisableDgpu(enabled) => {
            ctrl.config.mobile.hard_disable_dgpu = enabled;
            let _ = ctrl.config.save();
            *latest_status = ctrl.tick();
            IpcResponse::Status(Box::new(latest_status.clone()))
        }
        IpcRequest::SetLighting {
            kb_brightness,
            kb_effect,
            kb_color,
            logo_on,
            pad_effect,
            pad_color,
            pad_brightness,
        } => {
            ctrl.set_lighting_direct(
                kb_brightness,
                kb_effect,
                kb_color,
                logo_on,
                pad_effect,
                pad_color,
                pad_brightness,
            );
            IpcResponse::Ok("lighting updated".into())
        }
        IpcRequest::UpdateConfig(new_cfg) => {
            ctrl.config = *new_cfg;
            let _ = ctrl.config.save();
            *latest_status = ctrl.tick();
            IpcResponse::Status(Box::new(latest_status.clone()))
        }
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let cfg = GilletteRazerConfig::load_or_create()?;
    let port = cfg.ipc_port;
    let poll_ms = cfg.poll_interval_ms.max(500);
    let initial_mode = cfg.active_mode;

    let (blade, pad) = open_hardware();
    let mut controller = BladeController::new(cfg, blade, pad);
    controller.apply_mode(initial_mode, false);
    let initial_status = controller.tick();

    let state = Arc::new(Mutex::new((controller, initial_status)));

    // Register global hotkeys: Ctrl+Alt+1 (Mobile), Ctrl+Alt+2 (Work), Ctrl+Alt+3 (Gaming)
    let _hk_mgr = GlobalHotKeyManager::new().ok();
    let hk_mobile = HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::Digit1);
    let hk_work = HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::Digit2);
    let hk_gaming = HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::Digit3);
    if let Some(mgr) = &_hk_mgr {
        let _ = mgr.register(hk_mobile);
        let _ = mgr.register(hk_work);
        let _ = mgr.register(hk_gaming);
        info!("Registered global hotkeys: Ctrl+Alt+1 (Mobile), Ctrl+Alt+2 (Work), Ctrl+Alt+3 (Gaming)");
    }

    // IPC TCP loopback server thread
    let ipc_state = Arc::clone(&state);
    std::thread::spawn(move || {
        let addr = format!("127.0.0.1:{}", port);
        match TcpListener::bind(&addr) {
            Ok(listener) => {
                info!("Gillette-Razer IPC listening on {}", addr);
                for stream in listener.incoming().flatten() {
                    let mut reader = BufReader::new(&stream);
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_ok() && !line.trim().is_empty() {
                        let resp = match serde_json::from_str::<IpcRequest>(&line) {
                            Ok(req) => {
                                let mut guard = ipc_state.lock().unwrap();
                                let (ref mut ctrl, ref mut st) = *guard;
                                handle_request(ctrl, st, req)
                            }
                            Err(e) => IpcResponse::Error(format!("invalid request: {}", e)),
                        };
                        if let Ok(mut out) = serde_json::to_string(&resp) {
                            out.push('\n');
                            let mut w = &stream;
                            let _ = w.write_all(out.as_bytes());
                            let _ = w.flush();
                        }
                    }
                }
            }
            Err(e) => warn!("Failed to bind IPC {}: {}", addr, e),
        }
    });

    let running = Arc::new(AtomicBool::new(true));
    let r_flag = Arc::clone(&running);
    let _ = ctrlc::set_handler(move || {
        r_flag.store(false, Ordering::SeqCst);
    });

    info!("Gillette-Razer daemon active (poll={}ms). Press Ctrl+C to restore Auto fans and exit.", poll_ms);

    let hk_rx = GlobalHotKeyEvent::receiver();
    while running.load(Ordering::SeqCst) {
        if let Ok(ev) = hk_rx.try_recv() {
            let mut guard = state.lock().unwrap();
            let (ref mut ctrl, ref mut st) = *guard;
            if ev.id == hk_mobile.id() {
                ctrl.apply_mode(AppMode::Mobile, true);
                *st = ctrl.tick();
            } else if ev.id == hk_work.id() {
                ctrl.apply_mode(AppMode::Work, true);
                *st = ctrl.tick();
            } else if ev.id == hk_gaming.id() {
                ctrl.apply_mode(AppMode::Gaming, true);
                *st = ctrl.tick();
            }
        }

        {
            let mut guard = state.lock().unwrap();
            let (ref mut ctrl, ref mut st) = *guard;
            *st = ctrl.tick();
        }

        std::thread::sleep(Duration::from_millis(poll_ms));
    }

    info!("Shutting down Gillette-Razer daemon — restoring Auto fans and stopping Cooling Pad...");
    if let Ok(mut guard) = state.lock() {
        guard.0.failsafe_restore();
    }
    Ok(())
}
