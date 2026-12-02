// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

use std::path::PathBuf;
use woc_vision::*;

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

fn synthetic(w: u32, h: u32) -> Vec<u8> {
    let mut s = 12345u32;
    (0..w * h * 3)
        .map(|i| {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            ((i % 251) as u8 / 2).wrapping_add((s >> 28) as u8)
        })
        .collect()
}

#[test]
fn detect_and_embed_smoke() {
    let (Some(y), Some(s)) = (
        model("face_detection_yunet_2023mar.onnx"),
        model("face_recognition_sface_2021dec.onnx"),
    ) else {
        return;
    };
    let det = Detector::load(&y, 320, 240).unwrap();
    let rec = Recognizer::load(&s).unwrap();
    // Non-multiple-of-32 and non-matching aspect inputs must work.
    for (w, h) in [(320u32, 240u32), (641, 479), (50, 50)] {
        let data = synthetic(w, h);
        let img = RgbImage {
            width: w,
            height: h,
            data: &data,
        };
        let faces = det.detect(&img, 0.9).unwrap();
        assert!(faces.len() <= 2, "{w}x{h}: {} faces on noise", faces.len());
    }
    assert!(det
        .detect(
            &RgbImage {
                width: 4,
                height: 4,
                data: &[0; 3]
            },
            0.5
        )
        .is_err());

    let data = synthetic(200, 200);
    let img = RgbImage {
        width: 200,
        height: 200,
        data: &data,
    };
    let face = Face {
        bbox: [50.0, 40.0, 100.0, 120.0],
        score: 1.0,
        landmarks: [
            [75.0, 85.0],
            [125.0, 85.0],
            [100.0, 115.0],
            [80.0, 140.0],
            [120.0, 140.0],
        ],
    };
    let e = rec.embed(&img, &face).unwrap();
    let n: f32 = e.iter().map(|x| x * x).sum::<f32>().sqrt();
    assert!((n - 1.0).abs() < 1e-4, "norm {n}");
    assert!((cosine(&e, &rec.embed(&img, &face).unwrap()) - 1.0).abs() < 1e-5);
    let mut bad = face.clone();
    bad.landmarks[0][0] = f32::NAN;
    assert!(rec.embed(&img, &bad).is_err());
}
