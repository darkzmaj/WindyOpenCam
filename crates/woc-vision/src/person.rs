// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

//! Person detection with NanoDet-Plus (COCO, 416x416) from the OpenCV Model Zoo
//! (`object_detection_nanodet_2022nov.onnx`, Apache-2.0), decoded as the zoo's
//! `nanodet.py`. Only the COCO "person" class (0) is used. Unlike the face
//! detector it also finds people seen from the side, from behind, or looking
//! down. Input: NCHW BGR `f32`, `(v - mean) / std`. Nothing is written to disk.

use crate::{load_plan, Plan, RgbImage};
use anyhow::{ensure, Result};
use std::path::Path;
use tract_onnx::prelude::*;

const SIZE: usize = 416;
const STRIDES: [usize; 3] = [8, 16, 32];
const CLASSES: usize = 80;
const REG: usize = 8; // reg_max + 1 distribution bins per side
const MEAN: [f32; 3] = [103.53, 116.28, 123.675]; // B, G, R
const STD: [f32; 3] = [57.375, 57.12, 58.395];

/// A detected person: box `[x, y, w, h]` normalised to the frame, and score.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Person {
    pub bbox: [f32; 4],
    pub score: f32,
}

pub struct PersonDetector {
    plan: Plan,
}

/// Grid cells per side for a stride (zoo: `int(416 / stride)`).
fn cells(stride: usize) -> usize {
    SIZE / stride
}

/// Expected distance (in strides) from a softmax over `REG` bins.
fn dist(bins: &[f32]) -> f32 {
    let m = bins.iter().copied().fold(f32::MIN, f32::max);
    let (mut s, mut e) = (0.0, 0.0);
    for (i, &b) in bins.iter().enumerate() {
        let x = (b - m).exp();
        s += x;
        e += x * i as f32;
    }
    e / s
}

/// Decodes one stride level into persons (letterbox pixels, x1 y1 x2 y2, score).
fn decode_level(cls: &[f32], reg: &[f32], stride: usize, min_score: f32, out: &mut Vec<[f32; 5]>) {
    let n = cells(stride);
    for i in 0..n * n {
        let score = cls[i * CLASSES];
        if score.is_nan() || score < min_score {
            continue;
        }
        let (cx, cy) = (
            (i % n * stride) as f32 + 0.5 * (stride - 1) as f32,
            (i / n * stride) as f32 + 0.5 * (stride - 1) as f32,
        );
        let r = &reg[i * 4 * REG..(i + 1) * 4 * REG];
        let d: Vec<f32> = r.chunks(REG).map(|b| dist(b) * stride as f32).collect();
        let c = |v: f32| v.clamp(0.0, SIZE as f32);
        out.push([
            c(cx - d[0]),
            c(cy - d[1]),
            c(cx + d[2]),
            c(cy + d[3]),
            score,
        ]);
    }
}

fn iou(a: &[f32; 5], b: &[f32; 5]) -> f32 {
    let iw = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let ih = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    let inter = iw * ih;
    let union = (a[2] - a[0]) * (a[3] - a[1]) + (b[2] - b[0]) * (b[3] - b[1]) - inter;
    if union > 0.0 {
        inter / union
    } else {
        0.0
    }
}

impl PersonDetector {
    pub fn load(model: &Path) -> Result<Self> {
        Ok(Self {
            plan: load_plan(model, [1, 3, SIZE, SIZE])?,
        })
    }

    /// People in the frame with score >= `min_score`, best first.
    pub fn detect(&self, img: &RgbImage, min_score: f32) -> Result<Vec<Person>> {
        img.validate()?;
        let (w, h) = (img.width as f32, img.height as f32);
        let ratio = (SIZE as f32 / w).min(SIZE as f32 / h);
        let (nw, nh) = ((w * ratio) as usize, (h * ratio) as usize);
        let (left, top) = ((SIZE - nw) / 2, (SIZE - nh) / 2);
        let plane = SIZE * SIZE;
        // Padding is black (0) before normalisation, as the zoo's letterbox.
        let mut buf = vec![0f32; 3 * plane];
        for (c, v) in buf.chunks_mut(plane).enumerate() {
            v.fill((0.0 - MEAN[c]) / STD[c]);
        }
        for y in 0..nh {
            let sy = ((y as f32 + 0.5) / ratio - 0.5).clamp(0.0, h - 1.0);
            for x in 0..nw {
                let sx = ((x as f32 + 0.5) / ratio - 0.5).clamp(0.0, w - 1.0);
                let o = (y + top) * SIZE + x + left;
                for c in 0..3 {
                    // BGR channel c <- RGB channel 2 - c
                    buf[c * plane + o] = (img.sample(sx, sy, 2 - c) - MEAN[c]) / STD[c];
                }
            }
        }
        let input = Tensor::from_shape(&[1, 3, SIZE, SIZE], &buf)?;
        let out = self.plan.run(tvec!(input.into()))?;
        ensure!(
            out.len() == 6,
            "unexpected NanoDet output count {}",
            out.len()
        );
        let mut cand = Vec::new();
        for &stride in &STRIDES {
            let rows = cells(stride) * cells(stride);
            let (mut cls, mut reg) = (None, None);
            for t in out.iter() {
                let s = t.try_as_plain_ram()?.as_slice::<f32>()?;
                if s.len() == rows * CLASSES {
                    cls = Some(s);
                } else if s.len() == rows * 4 * REG {
                    reg = Some(s);
                }
            }
            let (Some(cls), Some(reg)) = (cls, reg) else {
                anyhow::bail!("NanoDet outputs for stride {stride} not found");
            };
            decode_level(cls, reg, stride, min_score, &mut cand);
        }
        cand.sort_by(|a, b| b[4].total_cmp(&a[4]));
        let mut keep: Vec<[f32; 5]> = Vec::new();
        for c in cand {
            if keep.iter().all(|k| iou(k, &c) <= 0.6) {
                keep.push(c);
            }
        }
        Ok(keep
            .into_iter()
            .map(|b| {
                let px = |v: f32, pad: usize| (v - pad as f32) / ratio;
                let (x0, y0) = (px(b[0], left) / w, px(b[1], top) / h);
                let (x1, y1) = (px(b[2], left) / w, px(b[3], top) / h);
                Person {
                    bbox: [x0, y0, x1 - x0, y1 - y0],
                    score: b[4],
                }
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_one_person_cell() {
        // stride 32 level: 13x13 cells. Cell 14 = column 1, row 1.
        let n = cells(32);
        let mut cls = vec![0.0; n * n * CLASSES];
        let mut reg = vec![0.0; n * n * 4 * REG];
        cls[14 * CLASSES] = 0.9; // person
        cls[15 * CLASSES + 1] = 0.9; // bicycle: ignored
        for side in 0..4 {
            reg[14 * 4 * REG + side * REG + 1] = 20.0; // all mass on bin 1 = 1 stride
        }
        let mut out = Vec::new();
        decode_level(&cls, &reg, 32, 0.5, &mut out);
        assert_eq!(out.len(), 1);
        let c = 32.0 + 15.5;
        assert!((out[0][0] - (c - 32.0)).abs() < 0.01 && (out[0][2] - (c + 32.0)).abs() < 0.01);
        assert_eq!(out[0][4], 0.9);
    }

    #[test]
    fn loads_and_runs_on_blank_frame() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../models/object_detection_nanodet_2022nov.onnx");
        if !p.exists() {
            return; // models are fetched separately
        }
        let d = PersonDetector::load(&p).unwrap();
        let data = vec![128u8; 640 * 480 * 3];
        let img = RgbImage {
            width: 640,
            height: 480,
            data: &data,
        };
        assert!(d.detect(&img, 0.35).unwrap().is_empty());
    }
}

#[cfg(test)]
mod real_image {
    use super::*;

    /// Manual check on a real photo: WOC_PERSON_RGB=<raw rgb file> WOC_PERSON_WH=<w>x<h>.
    #[test]
    #[ignore]
    fn detects_people_in_photo() {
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
            .join("../../models/object_detection_nanodet_2022nov.onnx");
        let d = PersonDetector::load(&p).unwrap();
        let t = std::time::Instant::now();
        let r = d.detect(&img, 0.2).unwrap();
        eprintln!("{} ms: {r:?}", t.elapsed().as_millis());
    }
}
