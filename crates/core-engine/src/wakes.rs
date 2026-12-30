//! Battery dGPU Wake Attribution & Binomial-Tail Suspect Scorer.
//!
//! Ported and simplified from GpuSnooze's `Wakes.cs`:
//! - Records every `D3 -> D0` transition while on battery with a timestamp and the
//!   active NVIDIA processes reported by NVML (or recently spawned processes).
//! - Tracks how often each non-OS process appears during wake ticks vs. baseline ticks,
//!   ranking suspicious recurring wakers using an exact binomial upper-tail p-value.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

const MAX_RECENT_WAKES: usize = 20;

const IGNORED_PROCS: &[&str] = &[
    "system",
    "idle",
    "registry",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "services.exe",
    "lsass.exe",
    "svchost.exe",
    "dwm.exe",
    "explorer.exe",
    "fontdrvhost.exe",
    "memory compression",
    "gillettectl-daemon.exe",
    "gillettectl-gui.exe",
    "gillettectl-helper.exe",
    "gillettectl.exe",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WakeEvent {
    pub timestamp_iso: String,
    pub active_gpu_procs: Vec<String>,
    pub newly_seen_procs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WakeSuspect {
    pub process_name: String,
    pub wakes_seen: u32,
    pub total_wakes: u32,
    /// Estimated suspicion score in [0.0, 1.0] (1.0 - binomial_tail_p).
    pub confidence: f32,
}

#[derive(Default)]
pub struct WakeTracker {
    was_asleep: Option<bool>,
    last_proc_set: HashSet<String>,
    total_battery_ticks: u32,
    total_wakes: u32,
    /// process_lower -> (ticks_present_on_battery, wakes_present)
    stats: HashMap<String, (u32, u32)>,
    recent: VecDeque<WakeEvent>,
}

impl WakeTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Observe one telemetry tick. Only tracks wakes while on battery (`!ac_online`).
    pub fn observe(
        &mut self,
        ac_online: bool,
        gpu_asleep: bool,
        active_gpu_procs: &[String],
        running_procs: &[String],
    ) -> Option<WakeEvent> {
        if ac_online {
            self.was_asleep = Some(gpu_asleep);
            return None;
        }

        self.total_battery_ticks = self.total_battery_ticks.saturating_add(1);

        let mut unique_procs = HashSet::new();
        for p in running_procs {
            let lower = p.to_ascii_lowercase();
            if !lower.is_empty() && !IGNORED_PROCS.contains(&lower.as_str()) {
                unique_procs.insert(lower);
            }
        }

        let woke_now = matches!(self.was_asleep, Some(true)) && !gpu_asleep;
        self.was_asleep = Some(gpu_asleep);

        let mut event = None;
        if woke_now {
            self.total_wakes = self.total_wakes.saturating_add(1);

            let newly_seen: Vec<String> = unique_procs
                .difference(&self.last_proc_set)
                .take(8)
                .cloned()
                .collect();

            // Credit NVML-reported active GPU processes first, plus newly spawned procs
            let mut blamed: HashSet<String> = HashSet::new();
            for p in active_gpu_procs {
                let lower = p.to_ascii_lowercase();
                if !IGNORED_PROCS.contains(&lower.as_str()) {
                    blamed.insert(lower);
                }
            }
            for p in &newly_seen {
                blamed.insert(p.clone());
            }

            for p in &unique_procs {
                let entry = self.stats.entry(p.clone()).or_insert((0, 0));
                entry.0 = entry.0.saturating_add(1);
                if blamed.contains(p) {
                    entry.1 = entry.1.saturating_add(1);
                }
            }
            for p in &blamed {
                if !unique_procs.contains(p) {
                    let entry = self.stats.entry(p.clone()).or_insert((0, 0));
                    entry.0 = entry.0.saturating_add(1);
                    entry.1 = entry.1.saturating_add(1);
                }
            }

            let ev = WakeEvent {
                timestamp_iso: Utc::now().to_rfc3339(),
                active_gpu_procs: active_gpu_procs.to_vec(),
                newly_seen_procs: newly_seen,
            };
            if self.recent.len() >= MAX_RECENT_WAKES {
                self.recent.pop_front();
            }
            self.recent.push_back(ev.clone());
            event = Some(ev);
        } else {
            for p in &unique_procs {
                let entry = self.stats.entry(p.clone()).or_insert((0, 0));
                entry.0 = entry.0.saturating_add(1);
            }
        }

        self.last_proc_set = unique_procs;
        event
    }

    pub fn recent_wakes(&self) -> Vec<WakeEvent> {
        self.recent.iter().cloned().collect()
    }

    /// Return the top suspect processes ranked by binomial-tail suspicion score.
    pub fn top_suspects(&self, limit: usize) -> Vec<WakeSuspect> {
        if self.total_wakes == 0 || self.total_battery_ticks == 0 {
            return Vec::new();
        }
        let base_rate = (self.total_wakes as f64 / self.total_battery_ticks as f64).clamp(1e-4, 0.99);

        let mut suspects: Vec<WakeSuspect> = self
            .stats
            .iter()
            .filter(|(_, (_, wakes))| *wakes > 0)
            .map(|(name, &(ticks_seen, wakes_seen))| {
                let p_val = binomial_upper_tail(ticks_seen.max(wakes_seen), wakes_seen, base_rate);
                let confidence = (1.0 - p_val).clamp(0.0, 1.0) as f32;
                WakeSuspect {
                    process_name: name.clone(),
                    wakes_seen,
                    total_wakes: self.total_wakes,
                    confidence,
                }
            })
            .collect();

        suspects.sort_by(|a, b| {
            b.wakes_seen
                .cmp(&a.wakes_seen)
                .then_with(|| b.confidence.total_cmp(&a.confidence))
        });
        suspects.truncate(limit);
        suspects
    }
}

/// Exact upper-tail probability P(X >= k) for X ~ Binomial(n, p), computed in log-space
/// to avoid overflow even for large tick counts.
pub fn binomial_upper_tail(n: u32, k: u32, p: f64) -> f64 {
    if k == 0 {
        return 1.0;
    }
    if k > n {
        return 0.0;
    }
    let p = p.clamp(1e-9, 1.0 - 1e-9);
    let log_p = p.ln();
    let log_q = (1.0 - p).ln();

    let mut sum = 0.0f64;
    let max_i = n.min(k.saturating_add(64));
    for i in k..=max_i {
        let log_comb = ln_gamma((n + 1) as f64)
            - ln_gamma((i + 1) as f64)
            - ln_gamma((n - i + 1) as f64);
        let term = (log_comb + (i as f64) * log_p + ((n - i) as f64) * log_q).exp();
        sum += term;
        if term < 1e-12 && i > k {
            break;
        }
    }
    sum.clamp(0.0, 1.0)
}

/// Lanczos approximation for ln(Gamma(x)), accurate to ~1e-12 for x > 0.
fn ln_gamma(x: f64) -> f64 {
    const COEFFS: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    let z = x - 1.0;
    let mut acc = COEFFS[0];
    for (i, &c) in COEFFS.iter().enumerate().skip(1) {
        acc += c / (z + i as f64);
    }
    let t = z + 7.5;
    0.5 * (2.0 * std::f64::consts::PI).ln() + (z + 0.5) * t.ln() - t + acc.ln()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_recurring_gpu_waker() {
        let mut tracker = WakeTracker::new();
        let baseline = vec!["notepad.exe".to_string(), "chrome.exe".to_string()];

        // 20 calm ticks asleep
        for _ in 0..20 {
            assert!(tracker.observe(false, true, &[], &baseline).is_none());
        }

        // 3 wakes caused by badapp.exe
        for _ in 0..3 {
            let mut procs = baseline.clone();
            procs.push("badapp.exe".to_string());
            let ev = tracker.observe(false, false, &["badapp.exe".to_string()], &procs);
            assert!(ev.is_some());
            // Back to sleep
            let _ = tracker.observe(false, true, &[], &baseline);
        }

        let suspects = tracker.top_suspects(5);
        assert!(!suspects.is_empty());
        assert_eq!(suspects[0].process_name, "badapp.exe");
        assert_eq!(suspects[0].wakes_seen, 3);
        assert!(suspects[0].confidence > 0.90);
    }
}
