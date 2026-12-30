# GilletteCtl v0.2.0 — Local Testing, Bring-Up & Deployment Handoff

This document is the step-by-step runbook for building, validating, deploying, and pushing **GilletteCtl v0.2.0** (renamed from `Gillette-Razer`) on the target **2023 Razer Blade 18 (`RZ09-0484UEH4`) + Razer Laptop Cooling Pad (`RC21-0230`)** Windows 11 host (with VBS/HVCI/Secure Boot enabled).

---

## 1. What Changed in v0.2.0 (Architecture Summary)

1. **Project & Binary Rename (`Gillette-Razer` → `GilletteCtl`)**
   - Binaries: `gillettectl-daemon.exe`, `gillettectl-gui.exe`, `gillettectl.exe`, `gillettectl-helper.exe`.
   - Config path: `%APPDATA%\GilletteCtl\config.toml` (automatically migrates `%APPDATA%\gillette-razer\config.toml` on first launch).
   - YASB status path: `%LOCALAPPDATA%\GilletteCtl\status.json`.
   - `scripts/install-autostart.ps1` automatically unregisters the legacy `GilletteRazerDaemon` scheduled task if present.
2. **Zero-Wake RTD3 dGPU Telemetry (`dgpu_power.rs`, `nvml.rs`, `system.rs`)**
   - Reads `DEVPKEY_Device_PowerData` (`{a45c254e-df1c-4efd-8020-67d146a850e0}`, pid `32`) via `CM_Locate_DevNodeW` / `CM_Get_DevNode_PropertyW`.
   - `NvmlMonitor` is now lazy-initialized and **strictly gated** on `!pnp.is_asleep_d3()`. Zero NVML calls are ever issued when the RTX 4090 is in D3.
   - `TelemetryCollector::poll()` hashes PIDs via `K32EnumProcesses` before invoking `sysinfo::System::refresh_processes()`, cutting idle CPU overhead on battery.
3. **Direct ACPI Battery Telemetry (`battery.rs`)**
   - Uses `SetupDiEnumDeviceInterfaces(GUID_DEVCLASS_BATTERY)` + `IOCTL_BATTERY_QUERY_TAG` / `INFORMATION` / `STATUS` for real-time discharge/charge wattage, remaining Wh, health %, cycle count, and estimated runtime.
   - Filters >250 W post-wake spikes and auto-reopens the handle on tag invalidation.
4. **Direct `powrprof.dll` + Intel i9-13950HX Heterogeneous EPP/EPP2 (`power.rs`)**
   - Eliminates `powercfg.exe` spawns. Configures Balanced plan `PERFBOOSTMODE`, both `EPP` (P-cores) and `EPP2` (E-cores, default `80%` on DC in Mobile), `EnergySaverAt = 100%`, `WifiSaving = 3`, and `PowerSetActiveOverlayScheme`.
5. **Zero-Wake Display Topology & Native Process Closer (`display.rs`, `dgpu.rs`)**
   - Uses `QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS)` + `HKLM\SOFTWARE\Microsoft\DirectX` NVIDIA LUID matching to detect external monitors driven by the RTX 4090 without waking it.
   - Replaces PowerShell/`taskkill` spawns in `dgpu.rs` with native `K32EnumProcesses` + `QueryFullProcessImageNameW` + `EnumWindows` / `WM_CLOSE`.
   - Deprecates legacy `hard_disable_dgpu` (`pnputil /disable-device`), which removes NVIDIA RTD3 `_PR3` management and can draw +15–25 W.
6. **Opt-In `SYSTEM` Helper (`gillettectl-helper.exe`, `umd_block.rs`, `hdmi.rs`)**
   - `--block`: Exclusive-locks discovered NVIDIA UMD DLLs after 5 s in D3 on battery when signaled by `gillettectl-daemon` via `Global\GilletteCtlBlockGpuWant`. Releases immediately on AC, external NVIDIA display, daemon exit, or 20 s sustained awake.
   - `--hdmi`: Disables `HDAUDIO\FUNC_01&VEN_10DE` on battery when no external NVIDIA display is active, with cold-boot parent PCI HDA controller settle.
7. **Wired Win32 Suspend/Resume & AC/DC Listener (`resume.rs`, `gillettectl-daemon`)**
   - Background `HWND_MESSAGE` window listens for `PBT_APMRESUMEAUTOMATIC` / `PBT_APMRESUMESUSPEND` and `GUID_ACDC_POWER_SOURCE`, invoking `BladeController::on_system_resume()` and breaking the poll sleep within 250 ms.
8. **Battery dGPU Wake Attribution (`wakes.rs`)**
   - Logs every `D3 -> D0` wake on battery and scores recurring suspect processes with an exact log-space binomial upper-tail test, surfaced in both CLI and GUI.

---

## 2. Remote Verification Already Completed

Verified on Rust `1.101.0` before packaging:
- `cargo test -p razer-hid -p win-platform -p telemetry -p core-engine -p gillettectl-cli -p gillettectl-helper`: **13 / 13 unit tests passed**, 0 warnings.
- `cargo check --workspace --target x86_64-pc-windows-gnu`: **all 8 crates compiled cleanly** for `x86_64-pc-windows-gnu`, 0 warnings, 0 errors.

---

## 3. Local Build & Verification Runbook (Windows 11 + MSVC)

### Step 1 — Unpack / Sync & Build
Extract the delivered repository archive (or pull into your local checkout) and run from PowerShell in the repo root:

```powershell
cargo test --workspace
cargo build --release --workspace
```

Confirm all 4 release binaries exist under `target\release\`:
- `gillettectl-daemon.exe`
- `gillettectl-gui.exe`
- `gillettectl.exe`
- `gillettectl-helper.exe`

### Step 2 — Read-Only Diagnostic Probe (Before Starting Daemon)
Run the probe both **on AC** and **on Battery** (unplugged, internal display only, wait ~15 s after unplugging):

```powershell
.\target\release\gillettectl.exe probe
```

Verify the JSON/console output shows:
1. `Blade 18 (1532:02A0)` and `Cooling Pad (1532:0F43)` HID probes succeed (if connected).
2. `dGPU PnP Power State (zero-wake)`: `AwakeD0` when plugged in / driving external monitor, and `AsleepD3` when on battery after idle.
3. `Display Topology`: correctly identifies `internal_device` (`2560x1600`) and `any_display_on_nvidia: true` when `NOPSYSINCSCEPTREZ27` is plugged into the RTX 4090, and `false` when unplugged.
4. `NVIDIA HDMI Audio Devices`: lists `HDAUDIO\FUNC_01&VEN_10DE...` with its parent PCI controller ID.
5. `Discovered NVIDIA UMD DLLs`: non-zero count (typically 8–16 DLLs).
6. `Telemetry.battery`: `available: true`, plausible `rate_w` (e.g., 10–25 W on battery), `health_pct`, `cycle_count`, `est_runtime_mins`.

### Step 3 — User-Mode Daemon & GUI Smoke Test
1. Stop any running v0.1 `gillette-daemon.exe` instance first.
2. Start `.\target\release\gillettectl-daemon.exe` and `.\target\release\gillettectl-gui.exe`.
3. In Windows **Settings → System → Display → Graphics**, add `gillettectl-gui.exe` and set it to **Power saving (Intel UHD Graphics)** so opening the GUI never wakes the RTX 4090.
4. Test CLI commands:
   ```powershell
   .\target\release\gillettectl.exe status
   .\target\release\gillettectl.exe mode mobile
   .\target\release\gillettectl.exe mode work
   .\target\release\gillettectl.exe auto on
   ```
5. Verify **Zero-Wake Battery Test** (unplugged, Mobile mode, wait 20 s):
   - `gillettectl status` shows `GPU: D3 Sleep (0 W, zero-wake)`.
   - Battery drain drops steadily (target ~10–16 W at low screen brightness on i9-13950HX + 18" IPS).
   - Tray tooltip displays `GilletteCtl · Mobile · -XX.XW | CPU XX°C · GPU D3 Sleep (0W) · Pad 0 RPM`.
6. Verify **Modern Standby Resume Test**:
   - Put the laptop to sleep for 15 s, wake it, and confirm `gillettectl-daemon` logs `WM_POWERBROADCAST: system resumed from sleep/standby`, refreshes the battery handle, and re-asserts the active mode without waking a sleeping GPU.

### Step 4 — Optional `SYSTEM` Helper Bring-Up (Elevated PowerShell)
Only install if you want the zero-wake NVIDIA UMD DLL exclusive lock and/or battery HDMI audio toggle:

```powershell
# Install both --block and --hdmi SYSTEM tasks
.\scripts\install-system-helpers.ps1

# Verify both tasks are Running
Get-ScheduledTask -TaskName "GilletteCtl*" | Select-Object TaskName, State
```

Verify in `gillettectl status` and the GUI **Power & Battery** tab:
- `HELPER CONNECTED` badge turns emerald green.
- On battery (Mobile mode, no external NVIDIA monitor): after 5 s in D3, `umd_block_active` becomes `true`, and launching an Electron/browser app does NOT wake the RTX 4090.
- Plugging in AC or plugging in the external monitor immediately releases the lock (`umd_block_active: false`) with zero display flicker or driver error.
- To roll back completely at any time:
  ```powershell
  .\scripts\install-system-helpers.ps1 -Uninstall
  ```

### Step 5 — Install Autostart & Update YASB
```powershell
.\scripts\install-autostart.ps1
```
Update your YASB `config.yaml` widget path from `%LOCALAPPDATA%\gillette-razer\status.json` to `%LOCALAPPDATA%\GilletteCtl\status.json` (see `scripts/yasb-widget-snippet.yaml`).

---

## 4. GitHub Repository Rename & Push Checklist

1. On GitHub (`https://github.com/Mihir-Null/Gillette-Razer/settings`), rename the repository from **`Gillette-Razer`** to **`GilletteCtl`** (GitHub automatically redirects old URLs).
2. Update your local remote and push:
   ```powershell
   git remote set-url origin https://github.com/Mihir-Null/GilletteCtl.git
   git push -u origin main
   git tag -a v0.2.0 -m "GilletteCtl v0.2.0 — Zero-wake RTD3, Battery IOCTL, powrprof EPP/EPP2, UMD Lock & HDMI helpers"
   git push origin v0.2.0
   ```
3. (Optional) Build the updated WiX MSI installer:
   ```powershell
   .\scripts\build-msi.ps1
   ```
