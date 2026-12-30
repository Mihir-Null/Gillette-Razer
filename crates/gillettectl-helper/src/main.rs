#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! GilletteCtl Opt-In Privileged Helper (`gillettectl-helper.exe`)
//!
//! Runs as an optional Windows `SYSTEM` Scheduled Task (`scripts/install-system-helpers.ps1`)
//! while the main `gillettectl-daemon.exe` stays 100% unprivileged user-mode.
//!
//! Subcommands:
//!   --block         Exclusive-locks NVIDIA UMD DLLs while on battery & dGPU is in RTD3 D3
//!                   when signaled by `gillettectl-daemon` via `Global\GilletteCtlBlockGpuWant`.
//!   --hdmi          Disables `HDAUDIO\FUNC_01&VEN_10DE` on battery (when no external NVIDIA
//!                   display is active) with cold-boot parent PCI HDA controller D3 settle.
//!   --hdmi-restore  Re-enables any NVIDIA HDMI Audio devices disabled by `--hdmi`.

use anyhow::Result;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--block") => win_platform::umd_block::run_helper_loop(),
        Some("--hdmi") => win_platform::hdmi::run_hdmi_helper_loop(),
        Some("--hdmi-restore") => {
            let n = win_platform::hdmi::restore_hdmi_audio()?;
            println!("Restored {} NVIDIA HDMI audio device(s).", n);
            Ok(())
        }
        _ => {
            eprintln!(
                "Usage: gillettectl-helper <--block | --hdmi | --hdmi-restore>\n\
                 Install via scripts/install-system-helpers.ps1 as an opt-in SYSTEM scheduled task."
            );
            std::process::exit(2);
        }
    }
}
