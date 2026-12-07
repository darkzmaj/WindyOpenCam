// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Derived calibration data and the empty-seat body-presence model.
//!
//! Stored data is deliberately coarse: a block grid of mean colours of the
//! EMPTY seat (no person in view), the seat region, and scalar thresholds.
//! No photographs of the user are retained.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Calibration {
    pub grid_cols: u32,
    pub grid_rows: u32,
    /// Mean (Y, Cb, Cr) per block of the empty seat, row-major.
    pub background: Vec<[f32; 3]>,
    /// Normalised seat/upper-body region (x, y, w, h).
    pub seat_roi: [f32; 4],
    /// Per-block colour distance that counts as "changed".
    pub block_delta: f32,
    /// Derived rear-facing threshold, if the calibration separated it.
    pub rear_threshold: Option<f32>,
    /// Which rear-facing signal the threshold applies to.
    #[serde(default)]
    pub rear_feature: Option<RearFeature>,
}

/// Signals measured when no confident face is visible but someone is seated.
/// Each is scaled so that LOWER means "more like the back of a head".
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RearFeature {
    /// Skin-coloured fraction of the last head box.
    Skin,
    /// Best weak face-detector score near the last head box.
    WeakFace,
    /// 1 - |yaw|/90 of the last face seen before it disappeared
    /// (turning around passes through full profile first).
    ExitYaw,
}

pub const REAR_FEATURES: [RearFeature; 3] = [
    RearFeature::Skin,
    RearFeature::WeakFace,
    RearFeature::ExitYaw,
];

impl RearFeature {
    pub fn index(self) -> usize {
        self as usize
    }
}

/// Margin (away low tail minus rear high tail) and threshold for one signal.
pub fn rear_margin(looking_away: &[f32], rear: &[f32]) -> Option<(f32, f32)> {
    let rear_hi = percentile(rear, 0.95)?;
    let t = derive_rear_threshold(looking_away, rear).ok()?;
    let away_lo = percentile(looking_away, 0.05).unwrap_or(1.0);
    Some((away_lo - rear_hi, t))
}

/// Picks the signal that best separates rear-facing from looking away.
/// Samples are `[skin, weak_face, exit_yaw]` triples.
pub fn select_rear_feature(
    looking_away: &[[f32; 3]],
    rear: &[[f32; 3]],
) -> Result<(RearFeature, f32), String> {
    let col = |v: &[[f32; 3]], i: usize| v.iter().map(|x| x[i]).collect::<Vec<f32>>();
    REAR_FEATURES
        .iter()
        .filter_map(|&f| rear_margin(&col(looking_away, f.index()), &col(rear, f.index())).map(|(m, t)| (f, m, t)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(f, _, t)| (f, t))
        .ok_or_else(|| "no signal separates rear-facing from looking away; rear detection will rely on the uncertainty timeout".into())
}

impl Calibration {
    pub fn validate(&self) -> Result<(), String> {
        let n = (self.grid_cols as usize)
            .checked_mul(self.grid_rows as usize)
            .ok_or("grid overflow")?;
        if !(4..=64).contains(&self.grid_cols)
            || !(4..=64).contains(&self.grid_rows)
            || self.background.len() != n
        {
            return Err("bad grid".into());
        }
        if self.background.iter().flatten().any(|v| !v.is_finite())
            || !self.block_delta.is_finite()
            || self.block_delta <= 0.0
        {
            return Err("non-finite calibration values".into());
        }
        let r = self.seat_roi;
        if r.iter().any(|v| !v.is_finite())
            || r[2] <= 0.0
            || r[3] <= 0.0
            || r[0] < 0.0
            || r[1] < 0.0
            || r[0] + r[2] > 1.0001
            || r[1] + r[3] > 1.0001
        {
            return Err("bad seat_roi".into());
        }
        Ok(())
    }

    fn in_roi(&self, i: usize) -> bool {
        let (c, r) = (
            (i as u32 % self.grid_cols) as f32,
            (i as u32 / self.grid_cols) as f32,
        );
        let cx = (c + 0.5) / self.grid_cols as f32;
        let cy = (r + 0.5) / self.grid_rows as f32;
        let s = self.seat_roi;
        cx >= s[0] && cx <= s[0] + s[2] && cy >= s[1] && cy <= s[1] + s[3]
    }

    /// Fraction (0..1) of seat-region blocks that differ from the empty-seat
    /// model, after compensating a global brightness shift measured outside
    /// the seat region. Returns 0 on malformed input (fails toward "absent",
    /// which is the safe direction for a lock decision).
    pub fn body_presence(&self, current: &[[f32; 3]]) -> f32 {
        self.seat_diff(current, &self.background)
    }

    /// Fraction (0..1) of seat-region blocks that differ from `reference`
    /// (same grid), brightness-compensated like `body_presence`.
    pub fn seat_diff(&self, current: &[[f32; 3]], reference: &[[f32; 3]]) -> f32 {
        if current.len() != self.background.len()
            || reference.len() != current.len()
            || reference.iter().flatten().any(|v| !v.is_finite())
            || current.iter().flatten().any(|v| !v.is_finite())
        {
            return 0.0;
        }
        let (mut off, mut n_out) = (0.0f32, 0usize);
        for (i, (c, b)) in current.iter().zip(reference).enumerate() {
            if !self.in_roi(i) {
                off += c[0] - b[0];
                n_out += 1;
            }
        }
        let off = if n_out > 0 { off / n_out as f32 } else { 0.0 };
        let (mut changed, mut n_in) = (0usize, 0usize);
        for (i, (c, b)) in current.iter().zip(reference).enumerate() {
            if self.in_roi(i) {
                n_in += 1;
                let d =
                    (c[0] - b[0] - off).abs() + 0.5 * ((c[1] - b[1]).abs() + (c[2] - b[2]).abs());
                if d > self.block_delta {
                    changed += 1;
                }
            }
        }
        if n_in == 0 {
            0.0
        } else {
            changed as f32 / n_in as f32
        }
    }
}

fn percentile(v: &[f32], p: f32) -> Option<f32> {
    let mut s: Vec<f32> = v.iter().copied().filter(|x| x.is_finite()).collect();
    if s.is_empty() {
        return None;
    }
    s.sort_by(|a, b| a.total_cmp(b));
    Some(s[((s.len() - 1) as f32 * p).round() as usize])
}

/// Picks a rear-facing skin threshold from labelled calibration samples:
/// `looking_away` = skin ratios while the user looked down/away with no face
/// detected; `rear` = while turned fully around. Requires a clear margin.
pub fn derive_rear_threshold(looking_away: &[f32], rear: &[f32]) -> Result<f32, String> {
    let (Some(rear_hi), Some(away_lo)) = (percentile(rear, 0.95), percentile(looking_away, 0.05))
    else {
        if rear.is_empty() {
            return Err("no rear-facing samples".into());
        }
        // Face stayed detectable in every non-rear pose: anything clearly
        // below the rear samples' upper range works.
        return percentile(rear, 0.95)
            .map(|r| (r + 0.02).min(0.5))
            .ok_or_else(|| "no valid samples".into());
    };
    if rear_hi + 0.02 >= away_lo {
        return Err(format!(
            "rear-facing ({rear_hi:.2}) and looking-away ({away_lo:.2}) skin ratios overlap; rear detection will rely on the uncertainty timeout"
        ));
    }
    Ok((rear_hi + away_lo) / 2.0)
}

/// Seat region derived from owner face boxes seen during calibration:
/// the head plus shoulders/upper body below it.
pub fn seat_roi_from_faces(boxes: &[[f32; 4]]) -> Option<[f32; 4]> {
    let valid: Vec<_> = boxes
        .iter()
        .filter(|b| b.iter().all(|v| v.is_finite()) && b[2] > 0.0 && b[3] > 0.0)
        .collect();
    if valid.is_empty() {
        return None;
    }
    // Generous margins: leaning and turning must keep the head centre inside.
    let x0 = valid
        .iter()
        .map(|b| b[0] - 1.5 * b[2])
        .fold(f32::MAX, f32::min)
        .max(0.0);
    let y0 = valid
        .iter()
        .map(|b| b[1] - 0.6 * b[3])
        .fold(f32::MAX, f32::min)
        .max(0.0);
    let x1 = valid
        .iter()
        .map(|b| b[0] + 2.5 * b[2])
        .fold(f32::MIN, f32::max)
        .min(1.0);
    let y1 = valid
        .iter()
        .map(|b| b[1] + 3.0 * b[3])
        .fold(f32::MIN, f32::max)
        .min(1.0);
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cal() -> Calibration {
        Calibration {
            grid_cols: 8,
            grid_rows: 6,
            background: vec![[100.0, 128.0, 128.0]; 48],
            seat_roi: [0.25, 0.0, 0.5, 1.0],
            block_delta: 12.0,
            rear_threshold: None,
            rear_feature: None,
        }
    }

    #[test]
    fn empty_seat_scores_zero_even_with_brightness_shift() {
        let c = cal();
        c.validate().unwrap();
        let brighter: Vec<_> = c
            .background
            .iter()
            .map(|b| [b[0] + 30.0, b[1], b[2]])
            .collect();
        assert_eq!(c.body_presence(&brighter), 0.0);
    }

    #[test]
    fn person_in_seat_scores_high() {
        let c = cal();
        let mut cur = c.background.clone();
        for (i, b) in cur.iter_mut().enumerate() {
            if c.in_roi(i) {
                *b = [40.0, 120.0, 150.0];
            }
        }
        assert!(c.body_presence(&cur) > 0.95);
    }

    #[test]
    fn malformed_current_reads_as_absent() {
        let c = cal();
        assert_eq!(c.body_presence(&[[1.0, 2.0, 3.0]]), 0.0);
        assert_eq!(c.body_presence(&vec![[f32::NAN, 0.0, 0.0]; 48]), 0.0);
    }

    #[test]
    fn rear_threshold_requires_margin() {
        assert_eq!(
            derive_rear_threshold(&[0.30, 0.35, 0.4], &[0.01, 0.02, 0.05])
                .map(|t| (t * 100.0).round()),
            Ok(18.0)
        );
        assert!(derive_rear_threshold(&[0.05, 0.3], &[0.04, 0.06]).is_err());
        assert!(derive_rear_threshold(&[0.3], &[]).is_err());
        assert!(derive_rear_threshold(&[], &[0.03]).is_ok());
    }

    #[test]
    fn selects_the_separating_signal() {
        // Skin overlaps (hair counted as skin), exit yaw separates cleanly.
        let away = vec![[0.08, 0.4, 0.9], [0.3, 0.5, 0.85], [0.1, 0.3, 0.95]];
        let rear = vec![[0.27, 0.0, 0.2], [0.2, 0.05, 0.25], [0.25, 0.0, 0.15]];
        let (f, t) = select_rear_feature(&away, &rear).unwrap();
        assert!(f == RearFeature::ExitYaw || f == RearFeature::WeakFace);
        assert!(t > 0.0 && t < 0.9);
        let same = vec![[0.5, 0.5, 0.5]; 3];
        assert!(select_rear_feature(&same, &same).is_err());
    }

    #[test]
    fn seat_roi_is_clamped() {
        let r = seat_roi_from_faces(&[[0.4, 0.1, 0.2, 0.25]]).unwrap();
        assert!(r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[2] <= 1.0 && r[1] + r[3] <= 1.0);
        assert!(seat_roi_from_faces(&[]).is_none());
    }
}
