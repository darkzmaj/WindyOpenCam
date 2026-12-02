// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

//! `cargo run --release -p woc-vision --example hand_bench`: times the hand pipeline on a
//! 640x480 synthetic frame (palm stage only, then palm + a forced landmark stage).
use std::path::PathBuf;
use std::time::Instant;
use woc_vision::hand::HandDetector;
use woc_vision::RgbImage;

const ITERS: usize = 100;

fn report(name: &str, mut f: impl FnMut()) {
    for _ in 0..5 {
        f();
    }
    let mut t: Vec<f64> = (0..ITERS)
        .map(|_| {
            let s = Instant::now();
            f();
            s.elapsed().as_secs_f64() * 1e3
        })
        .collect();
    let mean = t.iter().sum::<f64>() / t.len() as f64;
    t.sort_by(|a, b| a.total_cmp(b));
    println!(
        "{name}: mean {mean:.2} ms, p95 {:.2} ms ({ITERS} iters)",
        t[ITERS * 95 / 100 - 1]
    );
}

fn main() -> anyhow::Result<()> {
    let models = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../models");
    let det = HandDetector::load(
        &models.join("palm_detection_mediapipe_2023feb.onnx"),
        &models.join("handpose_estimation_mediapipe_2023feb.onnx"),
    )?;
    let (w, h) = (640u32, 480u32);
    let mut s = 1u32;
    let d: Vec<u8> = (0..w * h * 3)
        .map(|i| {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            ((i / 3 % w) as u8).wrapping_add((s >> 29) as u8)
        })
        .collect();
    let img = RgbImage {
        width: w,
        height: h,
        data: &d,
    };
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
    report("palm only (detect 640x480)", || {
        det.detect(&img, None, 2, 0.5).unwrap();
    });
    report("palm + landmarks (forced)", || {
        det.detect(&img, None, 2, 0.5).unwrap();
        det.landmarks_for_palm(&img, palm, lms, 0.0).unwrap();
    });
    report("landmarks only (forced)", || {
        det.landmarks_for_palm(&img, palm, lms, 0.0).unwrap();
    });
    Ok(())
}
