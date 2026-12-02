// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Prints per-second face-detection stats from the live camera. No frames are saved.
#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use std::time::Instant;
    let secs: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(15);
    let det = woc_vision::Detector::load(
        std::path::Path::new("models/face_detection_yunet_2023mar.onnx"),
        320,
        240,
    )?;
    let mut cam = woc_win::capture::Camera::open(None, 640, 480, 30)?;
    let (mut buf, start) = (Vec::new(), Instant::now());
    let (mut sec, mut frames, mut with_face, mut best, mut luma) = (0u64, 0u32, 0u32, 0f32, 0f64);
    while start.elapsed().as_secs() < secs {
        let (w, h) = cam.read_frame(&mut buf)?;
        let img = woc_vision::RgbImage {
            width: w,
            height: h,
            data: &buf,
        };
        let faces = det.detect(&img, 0.5)?;
        frames += 1;
        if !faces.is_empty() {
            with_face += 1;
        }
        best = faces.iter().map(|f| f.score).fold(best, f32::max);
        luma += buf
            .iter()
            .step_by(3)
            .take(10_000)
            .map(|&v| v as f64)
            .sum::<f64>()
            / 10_000.0;
        if start.elapsed().as_secs() > sec {
            println!("t={sec:>3}s frames={frames:>3} with_face={with_face:>3} best_score={best:.2} mean_red={:.0}", luma / frames as f64);
            sec += 1;
            frames = 0;
            with_face = 0;
            best = 0.0;
            luma = 0.0;
        }
    }
    buf.fill(0);
    Ok(())
}
#[cfg(not(windows))]
fn main() {}
