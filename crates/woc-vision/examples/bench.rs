// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

//! `cargo run --release -p woc-vision --example bench`: times detector and recognizer.
use std::path::PathBuf;
use std::time::Instant;
use woc_vision::*;

const ITERS: usize = 200;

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

fn frame(w: u32, h: u32) -> Vec<u8> {
    let mut s = 1u32;
    (0..w * h * 3)
        .map(|i| {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            ((i / 3 % w) as u8).wrapping_add((s >> 29) as u8)
        })
        .collect()
}

fn main() -> anyhow::Result<()> {
    let models = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../models");
    for (w, h) in [(320u32, 240u32), (640, 480)] {
        let det = Detector::load(&models.join("face_detection_yunet_2023mar.onnx"), w, h)?;
        let d = frame(w, h);
        let img = RgbImage {
            width: w,
            height: h,
            data: &d,
        };
        report(&format!("detect {w}x{h}"), || {
            det.detect(&img, 0.6).unwrap();
        });
    }
    let rec = Recognizer::load(&models.join("face_recognition_sface_2021dec.onnx"))?;
    let d = frame(320, 240);
    let img = RgbImage {
        width: 320,
        height: 240,
        data: &d,
    };
    let face = Face {
        bbox: [100.0, 60.0, 100.0, 120.0],
        score: 1.0,
        landmarks: [
            [125.0, 105.0],
            [175.0, 105.0],
            [150.0, 135.0],
            [130.0, 160.0],
            [170.0, 160.0],
        ],
    };
    report("embed 112x112", || {
        rec.embed(&img, &face).unwrap();
    });
    Ok(())
}
