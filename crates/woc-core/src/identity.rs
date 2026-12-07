// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Template matching against the enrolled owner.

/// Best cosine similarity between an L2-normalised embedding and any template.
/// Returns `None` if there are no usable templates or the input is malformed.
pub fn best_similarity(embedding: &[f32], templates: &[Vec<f32>]) -> Option<f32> {
    if embedding.is_empty() || embedding.iter().any(|v| !v.is_finite()) {
        return None;
    }
    templates
        .iter()
        .filter(|t| t.len() == embedding.len())
        .map(|t| t.iter().zip(embedding).map(|(a, b)| a * b).sum::<f32>())
        .filter(|s| s.is_finite())
        .fold(None, |best: Option<f32>, s| {
            Some(best.map_or(s, |b| b.max(s)))
        })
}

/// Enrollment quality gate: every pair of samples must be mutually similar
/// (guards against a second person or a bad frame entering the enrollment).
pub fn check_enrollment(
    samples: &[Vec<f32>],
    min_samples: usize,
    min_mutual: f32,
) -> Result<(), String> {
    if samples.len() < min_samples {
        return Err(format!(
            "need at least {min_samples} good samples, got {}",
            samples.len()
        ));
    }
    for (i, a) in samples.iter().enumerate() {
        for b in &samples[i + 1..] {
            let s = best_similarity(a, std::slice::from_ref(b)).unwrap_or(-1.0);
            if s < min_mutual {
                return Err(format!("inconsistent samples (similarity {s:.2} < {min_mutual:.2}); is more than one person in view?"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn best_of_templates() {
        let t = vec![vec![1.0, 0.0], vec![0.0, 1.0]];
        assert_eq!(best_similarity(&[0.6, 0.8], &t), Some(0.8));
        assert_eq!(best_similarity(&[0.6, 0.8], &[]), None);
        assert_eq!(best_similarity(&[f32::NAN, 0.0], &t), None);
        assert_eq!(best_similarity(&[1.0, 0.0, 0.0], &t), None);
    }

    #[test]
    fn enrollment_consistency() {
        let same = vec![vec![1.0, 0.0], vec![0.99, 0.141]];
        assert!(check_enrollment(&same, 2, 0.9).is_ok());
        let mixed = vec![vec![1.0, 0.0], vec![0.0, 1.0]];
        assert!(check_enrollment(&mixed, 2, 0.5).is_err());
        assert!(check_enrollment(&same, 3, 0.5).is_err());
    }
}
