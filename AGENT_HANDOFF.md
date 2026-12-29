# Local Agent (`agy`) Bring-Up, GitHub Publish & Deployment Playbook

## Phase 0 — Publish to GitHub (`Gillette-Razer`)

This archive is already a pre-initialized Git repository on branch `main`. To create and push it to your GitHub account:
```powershell
.\scripts\publish-github.ps1 -Visibility private   # or -Visibility public
```


This document is the step-by-step checklist for a local agent running on the target **Razer Blade 18 (2023, `RZ09-0484UEH4`)** with **Rust 1.101.0 (`x86_64-pc-windows-msvc`)** and **MSVC Build Tools 2022**.

---

## Phase 1 — Compile & Unit Test (Offline / Zero Hardware Risk)

1. Ensure MSVC linker is on `PATH` (or run inside `VsDevCmd.bat` / `vcvars64.bat` if `link.exe` is not auto-discovered by Cargo):
   ```powershell
   $vsPath = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
   cmd /c "`"$vsPath`" && cargo test"
   cmd /c "`"$vsPath`" && cargo build --release"
   ```
2. Verify all unit tests pass:
   - `razer-hid`: 91-byte packet framing, XOR CRC, Cooling Pad `RPM/50` encoding (`500..=3200`), Fan Off frame, Blade 18 EC command frames.
   - `core-engine`: Piece-wise linear fan curve interpolation, hysteresis up/down deadband, rate limiting, mode transitions on `MockTransport`, failsafe restore.
3. Fix any minor `windows-sys 0.59` or `egui 0.29` / `tray-icon` compiler warnings or API adjustments if Cargo resolves slightly different minor versions.

---

## Phase 2 — Read-Only Live Hardware Probe (`02A0` + `0F43`)

**Before touching live HID, pause `razer-tray.exe` and `FanControl.exe` so only one process talks to `02A0` and `0F43`.**

```powershell
.\target\release\gillette-cli.exe probe
```

Verify the probe output reports:
1. **Blade 18 (`1532:02A0`, `MI_02`)**: Opened with `desiredAccess = 0` (`NO_ACCESS`), `HidP_GetCaps` reports `FeatureReportByteLength = 91`.
   - Confirm `GET_PERF_MODE` (`0x0d/0x82`), `GET_FAN_RPM` (`0x0d/0x81`), `GET_BATTERY_CARE` (`0x07/0x92`), and `GET_KB_BRIGHTNESS` (`0x0e/0x84`) return status `0x02` (OK).
   - **Protocol verification note:** If any Blade 18 EC command returns status `0x03` (Failure) or `0x05` (Not Supported) on BIOS `2.05` / EC `1.7`, cross-check the exact command class/id/tx_id against `blauzim/razer-ctl` or `izacus/blade-helper` (`librazer/src/command.rs`) and patch the constant in `crates/razer-hid/src/blade18.rs`.
2. **Cooling Pad (`1532:0F43`, `MI_00`)**: Opened cleanly, `FeatureReportByteLength = 91`.
   - Confirm `GET_FIRMWARE` (`0x00/0x81`) and `GET_FAN_RPM` readback succeed.
3. **NVML (`nvml.dll`)**: Confirm GPU temperature, power draw, enforced limit (`115 W` vs `175 W`), P-state, throttle reason bitmasks, and active processes (`wallpaper64.exe`, etc.) populate cleanly.

---

## Phase 3 — Live Mode Verification (Safe Incremental Tests)

Start the daemon in foreground with debug logging first:
```powershell
$env:RUST_LOG = "info,razer_hid=debug,core_engine=debug"
.\target\release\gillette-daemon.exe
```

In a second terminal, test each mode via CLI:
1. **Cooling Pad test**:
   ```powershell
   .\target\release\gillette-cli.exe fan pad 1200
   Start-Sleep 3
   .\target\release\gillette-cli.exe fan pad off
   ```
   Confirm the pad spins up audibly and shuts completely off.
2. **Work mode**:
   ```powershell
   .\target\release\gillette-cli.exe mode work
   .\target\release\gillette-cli.exe status
   ```
   Verify Blade 18 switches out of Silent (`115 W` cap lifted), Cooling Pad runs at quiet baseline, internal panel is `240 Hz`.
3. **Gaming mode (HyperBoost emulation)**:
   ```powershell
   .\target\release\gillette-cli.exe mode gaming
   .\target\release\gillette-cli.exe status
   ```
   Verify EC enters `Custom (CPU Boost + GPU High)`, Windows Power Overlay switches to `Best Performance`, Cooling Pad ramps toward `3200 RPM` under load, and NVML reports enforced limit up to `175 W` under GPU load.
4. **Mobile mode**:
   ```powershell
   .\target\release\gillette-cli.exe mode mobile
   .\target\release\gillette-cli.exe status
   ```
   Verify internal panel switches to `60 Hz`, `wallpaper64.exe` is stopped (and restarted when returning to `Work`), keyboard backlight dims to `0%`, and RTX 4090 drops toward `P8` / RTD3.
   *(If testing Option C Hard PCIe Disable, run the elevated toggle test only when no external monitor is wired exclusively to the 4090.)*
5. **Failsafe & Sleep test**:
   - Press `Ctrl+C` in the daemon terminal → verify Blade 18 fans revert to `Auto` and Cooling Pad receives `Fan Off`.
   - Test Modern Standby sleep/resume → verify NVML re-initializes cleanly without `NVAPI_API_NOT_INITIALIZED`-style crashes and the active mode re-asserts.

---

## Phase 4 — GUI, YASB & Autostart Deployment

1. Launch `.\target\release\gillette-gui.exe` and verify all 5 tabs render smoothly (Dashboard, Thermal & Curves, Power & Battery, Lighting, Automation & Diagnostics).
2. Check `%LOCALAPPDATA%\gillette-razer\status.json` is updating atomically every 2 seconds, and optionally merge `scripts/yasb-widget-snippet.yaml` into the user's YASB config.
3. Disable `razer-tray.exe` startup and `FanControl` startup (keep `XTU3SERVICE` noted or disabled only if user approves).
4. Run `.\scripts\install-autostart.ps1` to install binaries to `%LOCALAPPDATA%\Gillette-Razer\` and register a logon Scheduled Task for `gillette-daemon.exe`.
