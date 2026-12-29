//! Detects competing Razer / FanControl / XTU processes and services.

use serde::{Deserialize, Serialize};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictWarning {
    pub name: String,
    pub severity: String,
    pub advice: String,
}

pub fn detect_conflicts(running_processes: &[String]) -> Vec<ConflictWarning> {
    let mut warnings = Vec::new();
    let lower: Vec<String> = running_processes
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let checks = [
        (
            "razerappengine.exe",
            "HIGH",
            "Razer Synapse 4 is running and will overwrite EC modes, fan curves, and cooling pad RPM.",
        ),
        (
            "razer-tray.exe",
            "HIGH",
            "razer-tray.exe is running and will fight Gillette-Razer over 1532:02A0 HID commands.",
        ),
        (
            "fancontrol.exe",
            "MEDIUM",
            "FanControl is running; close it if FanControl.RazerCoolingPad.dll is active.",
        ),
    ];

    for (proc_name, sev, advice) in checks {
        if lower.iter().any(|p| p == proc_name) {
            warnings.push(ConflictWarning {
                name: proc_name.to_string(),
                severity: sev.to_string(),
                advice: advice.to_string(),
            });
        }
    }

    #[cfg(windows)]
    {
        if let Ok(out) = Command::new("sc").args(["query", "XTU3SERVICE"]).output() {
            let txt = String::from_utf8_lossy(&out.stdout);
            if txt.contains("RUNNING") {
                warnings.push(ConflictWarning {
                    name: "XTU3SERVICE".to_string(),
                    severity: "INFO".to_string(),
                    advice: "Razer IntelOverClock (XTU3SERVICE) is running. Monitor PL1/PL2 if custom CPU limits drift.".to_string(),
                });
            }
        }
    }

    warnings
}
