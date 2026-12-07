// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

use std::path::PathBuf;
use woc_vision::hand::HandDetector;
use woc_vision::RgbImage;

fn model(name: &str) -> Option<PathBuf> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../models")
        .join(name);
    if p.exists() {
        Some(p)
    } else {
        println!("SKIP: model {} not found", p.display());
        None
    }
}

fn load() -> Option<HandDetector> {
    let palm = model("palm_detection_mediapipe_2023feb.onnx")?;
    let lm = model("handpose_estimation_mediapipe_2023feb.onnx")?;
    Some(HandDetector::load(&palm, &lm).expect("load hand models"))
}

fn noise(w: u32, h: u32) -> Vec<u8> {
    let mut s = 987u32;
    (0..w * h * 3)
        .map(|_| {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            (s >> 24) as u8
        })
        .collect()
}

#[test]
fn noise_and_roi_smoke() {
    let Some(det) = load() else { return };
    let d = noise(640, 480);
    let img = RgbImage {
        width: 640,
        height: 480,
        data: &d,
    };
    let hands = det.detect(&img, None, 2, 0.5).unwrap();
    assert!(hands.len() <= 2);
    // sub-region, partly outside the frame
    det.detect(&img, Some([-50.0, 100.0, 300.0, 900.0]), 2, 0.5)
        .unwrap();
    // empty / outside ROI -> no hands, no error
    assert!(det
        .detect(&img, Some([700.0, 0.0, 10.0, 10.0]), 2, 0.5)
        .unwrap()
        .is_empty());
    assert!(det
        .detect(&img, Some([10.0, 10.0, 0.0, 0.0]), 2, 0.5)
        .unwrap()
        .is_empty());
    assert!(det.detect(&img, None, 0, 0.5).unwrap().is_empty());
    // forced landmark stage on a fixed palm: must not error whatever it finds
    let palm = [250.0, 200.0, 350.0, 300.0];
    let lms = [
        [300.0, 290.0],
        [270.0, 230.0],
        [300.0, 215.0],
        [320.0, 230.0],
        [335.0, 245.0],
        [265.0, 255.0],
        [272.0, 270.0],
    ];
    let h = det
        .landmarks_for_palm(&img, palm, lms, 0.0)
        .unwrap()
        .expect("min_score 0 keeps the hand");
    assert!(h.landmarks.iter().flatten().all(|v| v.is_finite()));
    assert!((0.0..=1.0).contains(&h.handedness));
}

#[test]
fn rejects_bad_input() {
    let Some(det) = load() else { return };
    let short = [0u8; 10];
    let bad = RgbImage {
        width: 640,
        height: 480,
        data: &short,
    };
    assert!(det.detect(&bad, None, 1, 0.5).is_err());
    let d = noise(32, 32);
    let img = RgbImage {
        width: 32,
        height: 32,
        data: &d,
    };
    assert!(det.detect(&img, None, 1, f32::NAN).is_err());
    assert!(det
        .detect(&img, Some([f32::NAN, 0.0, 5.0, 5.0]), 1, 0.5)
        .is_err());
    let zero = RgbImage {
        width: 0,
        height: 0,
        data: &[],
    };
    assert!(det.detect(&zero, None, 1, 0.5).is_err());
    // tiny image is fine
    det.detect(&img, None, 1, 0.5).unwrap();
}
