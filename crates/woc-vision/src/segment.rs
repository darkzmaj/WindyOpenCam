// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

//! Human segmentation with PP-HumanSeg (OpenCV Model Zoo,
//! `human_segmentation_pphumanseg_2023mar.onnx`, Apache-2.0), preprocessed as
//! the zoo's `pphumanseg.py`: RGB resized to 192x192, `(v / 255 - 0.5) / 0.5`,
//! NCHW. Output `[1, 2, 192, 192]`; a pixel is human where channel 1 > channel 0.
//! Made for webcam video calls, so it covers people close to the camera, bent
//! over or turned away. Nothing is written to disk.

use crate::{load_plan, Plan, RgbImage};
use anyhow::{ensure, Result};
use std::path::Path;
use tract_onnx::prelude::*;

const SIZE: usize = 192;

pub struct Segmenter {
    plan: Plan,
}

/// Fraction of pixels in columns `x0..x1` (normalised) where the human logit
/// beats the background logit.
fn human_fraction(out: &[f32], x0: f32, x1: f32) -> f32 {
    let plane = SIZE * SIZE;
    let (bg, fg) = out.split_at(plane);
    let c0 = ((x0.clamp(0.0, 1.0) * SIZE as f32) as usize).min(SIZE - 1);
    let c1 = ((x1.clamp(0.0, 1.0) * SIZE as f32).ceil() as usize).clamp(c0 + 1, SIZE);
    let mut n = 0;
    for y in 0..SIZE {
        let r = y * SIZE;
        n += (r + c0..r + c1).filter(|&i| fg[i] > bg[i]).count();
    }
    n as f32 / ((c1 - c0) * SIZE) as f32
}

impl Segmenter {
    pub fn load(model: &Path) -> Result<Self> {
        Ok(Self {
            plan: load_plan(model, [1, 3, SIZE, SIZE])?,
        })
    }

    /// Share (0..1) of the vertical strip `x0..x1` (normalised, full height)
    /// covered by people; `(0.0, 1.0)` is the whole frame.
    pub fn human_fraction(&self, img: &RgbImage, x0: f32, x1: f32) -> Result<f32> {
        img.validate()?;
        let (w, h) = (img.width as f32, img.height as f32);
        let plane = SIZE * SIZE;
        let mut buf = vec![0f32; 3 * plane];
        for y in 0..SIZE {
            let sy = ((y as f32 + 0.5) * h / SIZE as f32 - 0.5).clamp(0.0, h - 1.0);
            for x in 0..SIZE {
                let sx = ((x as f32 + 0.5) * w / SIZE as f32 - 0.5).clamp(0.0, w - 1.0);
                for c in 0..3 {
                    buf[c * plane + y * SIZE + x] = (img.sample(sx, sy, c) / 255.0 - 0.5) / 0.5;
                }
            }
        }
        let input = Tensor::from_shape(&[1, 3, SIZE, SIZE], &buf)?;
        let out = self.plan.run(tvec!(input.into()))?;
        let s = out[0].try_as_plain_ram()?.as_slice::<f32>()?;
        ensure!(s.len() == 2 * plane, "unexpected PP-HumanSeg output size {}", s.len());
        Ok(human_fraction(s, x0, x1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fraction_counts_human_pixels() {
        let plane = SIZE * SIZE;
        let mut out = vec![0.0; 2 * plane];
        for v in &mut out[plane..plane + plane / 4] {
            *v = 1.0;
        }
        assert!((human_fraction(&out, 0.0, 1.0) - 0.25).abs() < 1e-4);
        // Left half of every column marked human: strips see all or nothing.
        let mut out = vec![0.0; 2 * plane];
        for y in 0..SIZE {
            for x in 0..SIZE / 2 {
                out[plane + y * SIZE + x] = 1.0;
            }
        }
        assert!((human_fraction(&out, 0.0, 0.5) - 1.0).abs() < 1e-4);
        assert!(human_fraction(&out, 0.5, 1.0) < 1e-4);
        assert!((human_fraction(&out, 0.25, 0.75) - 0.5).abs() < 0.01);
    }

    #[test]
    fn loads_and_runs_on_blank_frame() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../models/human_segmentation_pphumanseg_2023mar.onnx");
        if !p.exists() {
            return; // models are fetched separately
        }
        let s = Segmenter::load(&p).unwrap();
        let data = vec![128u8; 640 * 480 * 3];
        let img = RgbImage {
            width: 640,
            height: 480,
            data: &data,
        };
        assert!(s.human_fraction(&img, 0.0, 1.0).unwrap() < 0.05);
    }

    /// Manual check on a real photo: WOC_PERSON_RGB=<raw rgb file> WOC_PERSON_WH=<w>x<h>.
    #[test]
    #[ignore]
    fn segments_photo() {
        let (Some(f), Some(wh)) = (
            std::env::var_os("WOC_PERSON_RGB"),
            std::env::var("WOC_PERSON_WH").ok(),
        ) else {
            return;
        };
        let (w, h) = wh.split_once('x').unwrap();
        let data = std::fs::read(f).unwrap();
        let img = RgbImage {
            width: w.parse().unwrap(),
            height: h.parse().unwrap(),
            data: &data,
        };
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../models/human_segmentation_pphumanseg_2023mar.onnx");
        let s = Segmenter::load(&p).unwrap();
        let t = std::time::Instant::now();
        let r = s.human_fraction(&img, 0.0, 1.0).unwrap();
        eprintln!("{} ms: fraction {r:.3}", t.elapsed().as_millis());
    }
}
