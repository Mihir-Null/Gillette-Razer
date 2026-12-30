# GilletteCtl

> Unified, zero-driver Rust hardware controller for the **2023 Razer Blade 18 (`RZ09-0484UEH4`)** and **Razer Laptop Cooling Pad (`RC21-0230`)** on Windows 11 with VBS / HVCI / Secure Boot enabled.

**GilletteCtl v0.2.0** (formerly *Gillette-Razer*) replaces Razer Synapse 4, FanControl, and `razer-tray` with a single user-mode daemon, desktop GUI, CLI, and optional `SYSTEM` helper for zero-wake RTX 4090 RTD3 battery management.

## Highlights (v0.2.0)

- **Zero-Wake RTD3 dGPU Architecture**: Reads Windows PnP `DEVPKEY_Device_PowerData` (`CM_Locate_DevNodeW` + `CM_Get_DevNode_PropertyW`) before touching NVML. When the RTX 4090 is in `D3` sleep, NVML is **never** initialized or polled, eliminating the 1.5 s polling wakes that previously kept the dGPU drawing 20–30 W on battery.
- **Direct ACPI Battery Telemetry (`IOCTL_BATTERY_*`)**: Reads real-time discharge/charge wattage, remaining Wh, full-charge Wh, design Wh, battery health %, cycle count, and estimated runtime directly via `DeviceIoControl` (filters >250 W post-wake spikes and auto-recovers on tag invalidation).
- **Direct `powrprof.dll` Power & Intel HX Heterogeneous EPP/EPP2**: Zero `powercfg.exe` spawns. Configures Balanced plan DC CPU Boost (`PERFBOOSTMODE`), both P-core (`EPP`) and E-core (`EPP2`) preferences for the i9-13950HX, Windows Energy Saver (`EnergySaverAt = 100%`), Wi-Fi Max Power Saving, and Modern Standby overlay.
- **Zero-Wake Display Topology & External NVIDIA Monitor Guard**: Uses `QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS)` + `HKLM\SOFTWARE\Microsoft\DirectX` LUID matching to detect external monitors wired to the RTX 4090 (e.g. `NOPSYSINCSCEPTREZ27`) and automatically release the UMD lock when docked.
- **Opt-In `SYSTEM` Helper (`gillettectl-helper.exe`)**:
  - `--block`: Exclusive-locks discovered NVIDIA UMD DLLs (`CreateFileW(..., GENERIC_READ, 0, ...)`) after 5 s in D3 while on battery, forcing background apps to fall back to the Intel iGPU without waking the RTX 4090. Auto-releases on AC, external NVIDIA display, daemon exit, or 20 s sustained awake.
  - `--hdmi`: Disables `HDAUDIO\FUNC_01&VEN_10DE` on battery (with cold-boot parent PCI HDA controller D3 settle) and restores it on AC or external display.
- **Native Win32 Suspend/Resume & AC/DC Listener**: Hidden `HWND_MESSAGE` window handles `PBT_APMRESUMEAUTOMATIC` and `GUID_ACDC_POWER_SOURCE` so `on_system_resume()` refreshes the battery handle, re-inits NVML (only if awake), and re-asserts the active mode immediately.
- **Battery dGPU Wake Attribution**: Logs `D3 -> D0` wakes on battery and ranks recurring wake suspects using exact log-space binomial upper-tail scoring.
- **Coupled Thermal Curves, Battery Care & Chroma**: Sealed-pad + Blade internal fan hysteresis curves, 50–80% hardware charge cap with one-time 100% top-up, keyboard/logo/18-LED thermal meter RGB, global hotkeys (`Ctrl+Alt+1/2/3`), and YASB `status.json` integration.

## Workspace Layout

| Crate | Binary / Role |
|---|---|
| `crates/razer-hid` | Pure-Rust 90-byte Razer HID protocol for Blade 18 (`1532:02A0`, `mi_02`) & Cooling Pad (`1532:0F43`, `mi_00`) |
| `crates/win-platform` | Zero-wake PnP D-state, `QueryDisplayConfig`, direct `powrprof.dll`, native Win32 process closer, UMD lock, HDMI audio, Suspend/Resume listener |
| `crates/telemetry` | D3-gated lazy NVML monitor, direct `IOCTL_BATTERY_*` reader, PID-hash-diffed `sysinfo` collector |
| `crates/core-engine` | `GilletteCtlConfig` (auto-migrates v0.1 config), coupled fan curve controller, `WakeTracker`, loopback JSON-RPC IPC |
| `crates/gillettectl-daemon` | Unprivileged background tray daemon (`gillettectl-daemon.exe`) |
| `crates/gillettectl-gui` | Dark `eframe`/`egui` control panel (`gillettectl-gui.exe`) |
| `crates/gillettectl-cli` | Scriptable CLI & read-only hardware probe (`gillettectl.exe`) |
| `crates/gillettectl-helper` | Opt-in `SYSTEM` scheduled-task helper (`gillettectl-helper.exe --block \| --hdmi \| --hdmi-restore`) |

## Quick Start (Windows 11)

```powershell
# 1. Run tests & build all release binaries
cargo test --workspace
cargo build --release --workspace

# 2. Read-only hardware & zero-wake diagnostic probe (safe without daemon)
.\target\release\gillettectl.exe probe

# 3. Install user-mode binaries + logon autostart task (removes legacy GilletteRazerDaemon if present)
.\scripts\install-autostart.ps1

# 4. (Optional, Elevated PowerShell) Install opt-in SYSTEM helpers for UMD DLL lock & HDMI audio
.\scripts\install-system-helpers.ps1
```

## CLI Examples

```powershell
gillettectl status
gillettectl status --json
gillettectl mode mobile
gillettectl mode work
gillettectl mode gaming
gillettectl umd-block on
gillettectl fan pad 1800
gillettectl battery-care --limit 80
gillettectl restore-auto
```

## Paths

- Config: `%APPDATA%\GilletteCtl\config.toml` (auto-migrates from `%APPDATA%\gillette-razer\config.toml` on first launch)
- YASB Status: `%LOCALAPPDATA%\GilletteCtl\status.json`
- HDMI State (if helper installed): `%ProgramData%\GilletteCtl\hdmi-state.txt`
