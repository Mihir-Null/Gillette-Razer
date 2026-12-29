# Gillette-Razer Icon Pack — Agent Integration Guide

Copy this folder into `assets/icons/` inside your `Gillette-Razer` repository.

## Included Files
- `app.ico` — Multi-resolution Windows executable/taskbar icon (16, 24, 32, 48, 64, 128, 256 px RGBA).
- `gui/logo-{128,256,512,1024}.png` — Transparent RGBA PNGs for `eframe` window icon, `egui` sidebar header, and README.
- `tray/tray-{16,24,32,48,64}.png` — Crisp transparent PNGs for Windows 100%–200% DPI system trays.
- `tray/tray-32-{mobile,work,gaming}.png` — Optional 32×32 tray icons with mode status badges (cyan/green/red-orange).

## Rust Integration Snippets

### 1. `eframe` Window Icon (`gillette-gui`)
Add `image = { version = "0.25", default-features = false, features = ["png"] }` to `gillette-gui/Cargo.toml`:
```rust
let icon_bytes = include_bytes!("../../../assets/icons/gui/logo-256.png");
let img = image::load_from_memory(icon_bytes).unwrap().to_rgba8();
let (w, h) = img.dimensions();
let icon = egui::IconData { rgba: img.into_raw(), width: w, height: h };
let viewport = egui::ViewportBuilder::default().with_icon(std::sync::Arc::new(icon));
```

### 2. `tray-icon` System Tray (`gillette-daemon`)
```rust
let bytes = include_bytes!("../../../assets/icons/tray/tray-32.png");
let img = image::load_from_memory(bytes)?.to_rgba8();
let (w, h) = img.dimensions();
let tray_icon = tray_icon::Icon::from_rgba(img.into_raw(), w, h)?;
```

### 3. Windows `.exe` Icon via `winres` (`build.rs`)
Add `winres = "0.1"` under `[build-dependencies]` and in `build.rs`:
```rust
#[cfg(windows)]
fn main() {
    let mut res = winres::WindowsResource::new();
    res.set_icon("../../assets/icons/app.ico");
    res.compile().unwrap();
}
```
