# Gillette-Razer

A unified, bloat-free, strictly user-mode replacement for **Razer Synapse 4**, **`razer-tray`**, and **`FanControl`** engineered specifically for:
- **Razer Blade 18 (2023)** (`RZ09-0484UEH4`, i9-13950HX, RTX 4090 Laptop 16 GB, USB HID `1532:02A0`)
- **Razer Laptop Cooling Pad** (`RC21-0230`, USB HID `1532:0F43`)

Fully compatible with **Windows 11 VBS, HVCI (Memory Integrity), and UEFI Secure Boot**—uses zero unsigned kernel drivers.

## Architecture

| Crate | Responsibility |
| :--- | :--- |
| `razer-hid` | 91-byte Razer HID feature-report transport (`desiredAccess = 0` for `02A0 MI_02`, shared/zero for `0F43 MI_00`), XOR CRC, Blade 18 EC commands, Cooling Pad fan (`500–3200 RPM`) + 18-LED Chroma commands, and mock transport. |
| `telemetry` | Dynamic `nvml.dll` loader (GPU temp, W, enforced `115 W`/`175 W` limit, P-state, throttle reason bitmasks, active processes, auto-reinit after sleep) + CPU/battery telemetry. |
| `win-platform` | Windows Power Plan / EPP overlay sync, internal AUO panel `60 Hz`/`240 Hz` switching, Option-C Mobile dGPU manager (soft blocklist + opt-in hard PCIe disable), conflict detector (`RazerAppEngine`, `razer-tray`, `FanControl`, `XTU3SERVICE`). |
| `core-engine` | 3-mode orchestrator (`Mobile`, `Work`, `Gaming`), coupled dual-fan curve engine with hysteresis & rate-limiting, toggleable auto-switcher, mandatory failsafe watchdog, TOML config, TCP loopback IPC, and atomic YASB `status.json`. |
| `gillette-daemon` | Single-writer background daemon owning HID handles, IPC server (`127.0.0.1:48490`), system tray, global hotkeys, and sleep/shutdown hooks. |
| `gillette-gui` | Full OpenBlade-inspired dark desktop GUI (`eframe`/`egui` + `egui_plot`): Dashboard, Live Thermal & Fan Curves, Power & Battery Care, Lighting (RGB), and Automation/Diagnostics. |
| `gillette-cli` | Scriptable CLI (`status`, `mode`, `auto`, `fan`, `battery-care`, `rgb`, `probe`, `yasb`). |

## Quick Start (Windows 11 + Rust MSVC)

```powershell
# 1. Build all binaries (daemon, GUI, CLI)
cargo build --release

# 2. Run unit tests (mock hardware — safe without touching HID)
cargo test

# 3. Stop razer-tray.exe and FanControl before live hardware probing
Stop-Process -Name razer-tray -ErrorAction SilentlyContinue

# 4. Run read-only live HID probe on 02A0 and 0F43
.\target\release\gillette-cli.exe probe

# 5. Start the background daemon (owns HID + tray + hotkeys + YASB status.json)
Start-Process .\target\release\gillette-daemon.exe

# 6. Launch the full GUI
Start-Process .\target\release\gillette-gui.exe
```

See `AGENT_HANDOFF.md` for the complete step-by-step bring-up, live verification checklist, and deployment playbook for your local agent.
