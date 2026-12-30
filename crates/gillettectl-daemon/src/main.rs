#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! GilletteCtl Background Daemon (`gillettectl-daemon.exe`)
//!
//! Owns the USB HID handles (`1532:02A0` + `1532:0F43`) exclusively, runs the coupled
//! thermal loop & auto-switcher, monitors Win32 Suspend/Resume & AC/DC power events,
//! hosts the Windows system tray icon + context menu, serves loopback JSON-RPC IPC for
//! GUI/CLI, registers global hotkeys (`Ctrl+Alt+1/2/3`), and executes the mandatory
//! failsafe on exit.

use anyhow::Result;
use core_engine::config::{AppMode, GilletteCtlConfig};
use core_engine::controller::BladeController;
use core_engine::ipc::{DaemonStatus, IpcRequest, IpcResponse};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager};
use razer_hid::blade18::Blade18Device;
use razer_hid::cooling_pad::CoolingPadDevice;
use razer_hid::transport::HidTransport;
use razer_hid::{BLADE_18_2023_PID, COOLING_PAD_PID, RAZER_VID};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{info, warn};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, TrayIconBuilder, TrayIconEvent};
use win_platform::resume::spawn_power_event_listener;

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
            Some(Blade18Device::new(Arc::new(MockTransport::new(
                RAZER_VID,
                BLADE_18_2023_PID,
            )))),
            Some(CoolingPadDevice::new(Arc::new(MockTransport::new(
                RAZER_VID,
                COOLING_PAD_PID,
            )))),
        )
    }
}

fn load_tray_icon(bytes: &[u8]) -> Result<Icon> {
    let img = image::load_from_memory(bytes)?.to_rgba8();
    let (w, h) = img.dimensions();
    Ok(Icon::from_rgba(img.into_raw(), w, h)?)
}

fn launch_gui_with_args(args: &[&str]) {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let gui = dir.join("gillettectl-gui.exe");
            if gui.exists() {
                let _ = Command::new(gui).args(args).spawn();
                return;
            }
        }
    }
    let _ = Command::new("gillettectl-gui.exe").args(args).spawn();
}

fn launch_gui() {
    launch_gui_with_args(&[]);
}

#[cfg(windows)]
fn pump_win32_messages() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
    };
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(not(windows))]
fn pump_win32_messages() {}

fn format_tooltip(st: &DaemonStatus) -> String {
    let gpu_str = if st.telemetry.gpu.sleeping_d3 {
        "GPU D3 Sleep (0W)".to_string()
    } else {
        format!(
            "GPU {:.0}°C ({:.0}W)",
            st.telemetry.gpu.temp_c, st.telemetry.gpu.enforced_limit_w
        )
    };
    let batt_str = if st.telemetry.battery.available && st.telemetry.battery.discharging {
        format!(" · -{:.1}W", st.telemetry.battery.rate_w)
    } else {
        String::new()
    };
    format!(
        "GilletteCtl · {}{}\nCPU {:.0}°C · {} · Pad {} RPM",
        st.active_mode, batt_str, st.telemetry.cpu_temp_c, gpu_str, st.pad_fan_rpm
    )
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
        IpcRequest::SetMode {
            mode,
            lock_override,
        } => {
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
        IpcRequest::SetUmdBlock(enabled) => {
            ctrl.config.mobile.enable_umd_block = enabled;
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
        IpcRequest::CloseGpuProcesses { names } => {
            let signaled = ctrl.close_gpu_processes(&names);
            *latest_status = ctrl.tick();
            IpcResponse::Ok(if signaled.is_empty() {
                "No closeable user apps matched".into()
            } else {
                format!("Sent WM_CLOSE to: {}", signaled.join(", "))
            })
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

fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{
            GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS,
        };
        use windows_sys::Win32::System::Threading::CreateMutexW;

        let name: Vec<u16> = "Local\\GilletteCtlDaemonSingleInstance\0"
            .encode_utf16()
            .collect();
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
            let err = GetLastError();
            if h.is_null() {
                if err == ERROR_ACCESS_DENIED {
                    return None;
                }
                return Some(SingleInstanceGuard { handle: h });
            }
            if err == ERROR_ALREADY_EXISTS {
                windows_sys::Win32::Foundation::CloseHandle(h);
                return None;
            }
            Some(SingleInstanceGuard { handle: h })
        }
    }
    #[cfg(not(windows))]
    {
        Some(SingleInstanceGuard {})
    }
}

struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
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

    let Some(_instance_guard) = acquire_single_instance() else {
        warn!("Another gillettectl-daemon.exe instance is already running in this session; exiting cleanly.");
        return Ok(());
    };

    let cfg = GilletteCtlConfig::load_or_create()?;
    let port = cfg.ipc_port;
    let poll_ms = cfg.poll_interval_ms.max(500);
    let initial_mode = cfg.active_mode;
    let initial_auto = cfg.auto_switch_enabled;

    let (blade, pad) = open_hardware();
    let mut controller = BladeController::new(cfg, blade, pad);
    controller.apply_mode(initial_mode, false);
    let initial_status = controller.tick();

    let state = Arc::new(Mutex::new((controller, initial_status.clone())));
    let power_events = spawn_power_event_listener();

    // Preload per-mode 32x32 RGBA tray icons from icon pack
    let icon_mobile =
        load_tray_icon(include_bytes!("../../../assets/icons/tray/tray-32-mobile.png")).ok();
    let icon_work =
        load_tray_icon(include_bytes!("../../../assets/icons/tray/tray-32-work.png")).ok();
    let icon_gaming =
        load_tray_icon(include_bytes!("../../../assets/icons/tray/tray-32-gaming.png")).ok();
    let icon_default =
        load_tray_icon(include_bytes!("../../../assets/icons/tray/tray-32.png")).ok();

    let mode_icon = |mode: AppMode| -> Option<Icon> {
        match mode {
            AppMode::Mobile => icon_mobile.clone(),
            AppMode::Work => icon_work.clone(),
            AppMode::Gaming => icon_gaming.clone(),
        }
        .or_else(|| icon_default.clone())
    };

    // Build native Windows system tray menu & icon on main thread
    let menu = Menu::new();
    let mi_open = MenuItem::new("Open GilletteCtl", true, None);
    let mi_stale_gpu = MenuItem::new("⚠ Apps keeping RTX 4090 awake...", true, None);
    let mi_mobile = MenuItem::new("Mobile (Battery / Quiet)", true, None);
    let mi_work = MenuItem::new("Work (Balanced / 240 Hz)", true, None);
    let mi_gaming = MenuItem::new("Gaming (HyperBoost / 175 W)", true, None);
    let mi_auto = CheckMenuItem::new("Auto-Switch Modes", true, initial_auto, None);
    let mi_failsafe = MenuItem::new("Restore Auto Fans (Failsafe)", true, None);
    let mi_exit = MenuItem::new("Exit (Restore Auto Fans)", true, None);

    let _ = menu.append(&mi_open);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&mi_mobile);
    let _ = menu.append(&mi_work);
    let _ = menu.append(&mi_gaming);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&mi_auto);
    let _ = menu.append(&mi_failsafe);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&mi_exit);

    let tray = if let Some(init_icon) = mode_icon(initial_mode) {
        match TrayIconBuilder::new()
            .with_menu(Box::new(menu.clone()))
            .with_tooltip(format_tooltip(&initial_status))
            .with_icon(init_icon)
            .build()
        {
            Ok(t) => {
                info!("Windows system tray icon initialized");
                Some(t)
            }
            Err(e) => {
                warn!("Failed to create tray icon: {}", e);
                None
            }
        }
    } else {
        warn!("Failed to decode embedded tray icon assets");
        None
    };

    // Register global hotkeys on main thread (receives WM_HOTKEY via pump_win32_messages)
    let _hk_mgr = GlobalHotKeyManager::new().ok();
    let hk_mobile = HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::Digit1);
    let hk_work = HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::Digit2);
    let hk_gaming = HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::Digit3);
    if let Some(mgr) = &_hk_mgr {
        let _ = mgr.register(hk_mobile);
        let _ = mgr.register(hk_work);
        let _ = mgr.register(hk_gaming);
        info!(
            "Registered global hotkeys: Ctrl+Alt+1 (Mobile), Ctrl+Alt+2 (Work), Ctrl+Alt+3 (Gaming)"
        );
    }

    let running = Arc::new(AtomicBool::new(true));

    // IPC TCP loopback server thread
    let ipc_state = Arc::clone(&state);
    std::thread::spawn(move || {
        let addr = format!("127.0.0.1:{}", port);
        match TcpListener::bind(&addr) {
            Ok(listener) => {
                info!("GilletteCtl IPC listening on {}", addr);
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

    // Background thermal / telemetry / power-resume control loop thread
    let worker_state = Arc::clone(&state);
    let worker_running = Arc::clone(&running);
    let worker_power = power_events.clone();
    std::thread::spawn(move || {
        while worker_running.load(Ordering::SeqCst) {
            // Sleep in short slices so AC/DC or resume events react within ~250ms
            let mut elapsed = 0u64;
            while elapsed < poll_ms && worker_running.load(Ordering::SeqCst) {
                if worker_power.take_resumed() {
                    if let Ok(mut guard) = worker_state.lock() {
                        let (ref mut ctrl, ref mut st) = *guard;
                        ctrl.on_system_resume();
                        *st = ctrl.tick();
                    }
                    elapsed = 0;
                    continue;
                }
                if worker_power.take_power_source_changed() {
                    break;
                }
                let step = (poll_ms - elapsed).min(250);
                std::thread::sleep(Duration::from_millis(step));
                elapsed += step;
            }
            if !worker_running.load(Ordering::SeqCst) {
                break;
            }
            if let Ok(mut guard) = worker_state.lock() {
                let (ref mut ctrl, ref mut st) = *guard;
                *st = ctrl.tick();
            }
        }
    });

    let r_flag = Arc::clone(&running);
    let _ = ctrlc::set_handler(move || {
        r_flag.store(false, Ordering::SeqCst);
    });

    info!(
        "GilletteCtl daemon active (poll={}ms, tray={}).",
        poll_ms,
        tray.is_some()
    );

    let hk_rx = GlobalHotKeyEvent::receiver();
    let menu_rx = MenuEvent::receiver();
    let tray_rx = TrayIconEvent::receiver();

    let mut last_mode = initial_mode;
    let mut last_auto = initial_auto;
    let mut last_tooltip = format_tooltip(&initial_status);
    let mut last_stale_count: usize = 0;

    // Main thread Win32 message & tray event loop
    while running.load(Ordering::SeqCst) {
        pump_win32_messages();

        // Global hotkeys
        while let Ok(ev) = hk_rx.try_recv() {
            let mode = if ev.id == hk_mobile.id() {
                Some(AppMode::Mobile)
            } else if ev.id == hk_work.id() {
                Some(AppMode::Work)
            } else if ev.id == hk_gaming.id() {
                Some(AppMode::Gaming)
            } else {
                None
            };
            if let Some(m) = mode {
                let st_clone = Arc::clone(&state);
                std::thread::spawn(move || {
                    if let Ok(mut guard) = st_clone.lock() {
                        let (ref mut ctrl, ref mut st) = *guard;
                        ctrl.apply_mode(m, true);
                        *st = ctrl.tick();
                    }
                });
            }
        }

        // Tray right-click menu actions
        while let Ok(ev) = menu_rx.try_recv() {
            if ev.id == mi_open.id() {
                launch_gui();
            } else if ev.id == mi_stale_gpu.id() {
                launch_gui_with_args(&["--wake-inspector"]);
            } else if ev.id == mi_mobile.id() {
                let st_clone = Arc::clone(&state);
                std::thread::spawn(move || {
                    if let Ok(mut guard) = st_clone.lock() {
                        let (ref mut ctrl, ref mut st) = *guard;
                        ctrl.apply_mode(AppMode::Mobile, true);
                        *st = ctrl.tick();
                    }
                });
            } else if ev.id == mi_work.id() {
                let st_clone = Arc::clone(&state);
                std::thread::spawn(move || {
                    if let Ok(mut guard) = st_clone.lock() {
                        let (ref mut ctrl, ref mut st) = *guard;
                        ctrl.apply_mode(AppMode::Work, true);
                        *st = ctrl.tick();
                    }
                });
            } else if ev.id == mi_gaming.id() {
                let st_clone = Arc::clone(&state);
                std::thread::spawn(move || {
                    if let Ok(mut guard) = st_clone.lock() {
                        let (ref mut ctrl, ref mut st) = *guard;
                        ctrl.apply_mode(AppMode::Gaming, true);
                        *st = ctrl.tick();
                    }
                });
            } else if ev.id == mi_auto.id() {
                let checked = mi_auto.is_checked();
                let st_clone = Arc::clone(&state);
                std::thread::spawn(move || {
                    if let Ok(mut guard) = st_clone.lock() {
                        let (ref mut ctrl, ref mut st) = *guard;
                        ctrl.config.auto_switch_enabled = checked;
                        if checked {
                            ctrl.manual_override_locked = false;
                            ctrl.failsafe_hold = false;
                        }
                        let _ = ctrl.config.save();
                        *st = ctrl.tick();
                    }
                });
            } else if ev.id == mi_failsafe.id() {
                let st_clone = Arc::clone(&state);
                std::thread::spawn(move || {
                    if let Ok(mut guard) = st_clone.lock() {
                        let (ref mut ctrl, ref mut st) = *guard;
                        ctrl.enter_failsafe_hold();
                        *st = ctrl.tick();
                    }
                });
            } else if ev.id == mi_exit.id() {
                running.store(false, Ordering::SeqCst);
            }
        }

        // Tray left double-click opens Control Panel
        while let Ok(ev) = tray_rx.try_recv() {
            if let TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } = ev
            {
                launch_gui();
            }
        }

        // Keep tray icon badge, tooltip, and auto-switch checkmark in sync
        if let Some(t) = &tray {
            if let Ok(guard) = state.try_lock() {
                let st = &guard.1;
                if st.active_mode != last_mode {
                    last_mode = st.active_mode;
                    if let Some(ic) = mode_icon(last_mode) {
                        let _ = t.set_icon(Some(ic));
                    }
                }
                if st.auto_switch_enabled != last_auto {
                    last_auto = st.auto_switch_enabled;
                    mi_auto.set_checked(last_auto);
                }
                let tip = format_tooltip(st);
                if tip != last_tooltip {
                    last_tooltip = tip;
                    let _ = t.set_tooltip(Some(last_tooltip.clone()));
                }
                let stale_count = st.stale_gpu_procs.len();
                if stale_count != last_stale_count {
                    if stale_count > 0 {
                        let label = format!(
                            "⚠ {} app{} keeping RTX 4090 awake (Wake Inspector)",
                            stale_count,
                            if stale_count == 1 { "" } else { "s" }
                        );
                        mi_stale_gpu.set_text(label);
                        if last_stale_count == 0 {
                            let _ = menu.insert(&mi_stale_gpu, 1);
                        }
                    } else if last_stale_count > 0 {
                        let _ = menu.remove(&mi_stale_gpu);
                    }
                    last_stale_count = stale_count;
                }
            }
        }

        std::thread::sleep(Duration::from_millis(40));
    }

    info!("Shutting down GilletteCtl daemon — restoring Auto fans and stopping Cooling Pad...");
    if let Ok(mut guard) = state.lock() {
        guard.0.failsafe_restore();
    }
    Ok(())
}
