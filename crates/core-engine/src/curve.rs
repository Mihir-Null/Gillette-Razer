//! Piece-wise linear fan curve evaluator with hysteresis and step-rate damping.

use crate::config::CurveConfig;

#[derive(Debug, Clone)]
pub struct CurveState {
    smoothed_temp: Option<f32>,
    anchor_temp: Option<f32>,
    last_rpm: u16,
}

impl Default for CurveState {
    fn default() -> Self {
        Self {
            smoothed_temp: None,
            anchor_temp: None,
            last_rpm: 0,
        }
    }
}

impl CurveState {
    /// Evaluate target RPM from `raw_temp_c` with EMA smoothing, asymmetric hysteresis,
    /// and max step-rate limiting to eliminate fan hunting / bearing wear.
    pub fn update(&mut self, raw_temp_c: f32, cfg: &CurveConfig) -> u16 {
        let alpha = cfg.smoothing_alpha.clamp(0.05, 1.0);
        let temp = match self.smoothed_temp {
            Some(prev) => prev * (1.0 - alpha) + raw_temp_c * alpha,
            None => raw_temp_c,
        };
        self.smoothed_temp = Some(temp);

        let effective_temp = match self.anchor_temp {
            Some(anchor) => {
                if temp >= anchor + cfg.hysteresis_up_c || temp <= anchor - cfg.hysteresis_down_c {
                    self.anchor_temp = Some(temp);
                    temp
                } else {
                    anchor
                }
            }
            None => {
                self.anchor_temp = Some(temp);
                temp
            }
        };

        let desired = interpolate_points(effective_temp, &cfg.points);
        let stepped = if self.last_rpm == 0 {
            desired
        } else if desired > self.last_rpm {
            self.last_rpm.saturating_add(cfg.max_step_rpm_per_tick).min(desired)
        } else {
            self.last_rpm.saturating_sub(cfg.max_step_rpm_per_tick).max(desired)
        };
        self.last_rpm = stepped;
        stepped
    }

    pub fn reset(&mut self) {
        self.smoothed_temp = None;
        self.anchor_temp = None;
        self.last_rpm = 0;
    }
}

pub fn interpolate_points(temp_c: f32, points: &[(f32, u16)]) -> u16 {
    if points.is_empty() {
        return 0;
    }
    if temp_c <= points[0].0 {
        return points[0].1;
    }
    for win in points.windows(2) {
        let (t0, r0) = win[0];
        let (t1, r1) = win[1];
        if temp_c <= t1 {
            let span = (t1 - t0).max(0.001);
            let frac = ((temp_c - t0) / span).clamp(0.0, 1.0);
            let rpm = r0 as f32 + frac * (r1 as f32 - r0 as f32);
            return rpm.round() as u16;
        }
    }
    points[points.len() - 1].1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolates_and_respects_hysteresis() {
        let cfg = CurveConfig {
            hysteresis_up_c: 2.0,
            hysteresis_down_c: 3.0,
            max_step_rpm_per_tick: 500,
            smoothing_alpha: 1.0,
            points: vec![(40.0, 1000), (80.0, 3000)],
        };
        assert_eq!(interpolate_points(60.0, &cfg.points), 2000);

        let mut st = CurveState::default();
        assert_eq!(st.update(60.0, &cfg), 2000);
        // Within +2 / -3 hysteresis deadband -> holds 2000 RPM
        assert_eq!(st.update(61.5, &cfg), 2000);
        assert_eq!(st.update(58.0, &cfg), 2000);
        // Breaks above +2C -> steps up rate-limited
        assert_eq!(st.update(70.0, &cfg), 2500);
    }
}
