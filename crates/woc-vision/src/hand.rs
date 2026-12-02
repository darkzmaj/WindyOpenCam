// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

//! Hand detection and 21-point landmarks: MediaPipe palm detector (192x192) plus hand
//! landmark model (224x224), both from the OpenCV Model Zoo (`*_mediapipe_2023feb.onnx`,
//! Apache-2.0). The pipeline follows the zoo's `mp_palmdet.py` / `mp_handpose.py`:
//! letterboxed palm detection with SSD anchors, then a crop rotated so the hand points up.
//!
//! Both models take **NHWC** RGB `f32` in `0..=1`. Nothing is written to disk.

use crate::{iou, load_plan, Plan, RgbImage};
use anyhow::{ensure, Result};
use std::path::Path;
use tract_onnx::prelude::*;

const PALM_SIZE: usize = 192;
const HAND_SIZE: usize = 224;
/// Number of SSD anchors of the palm detector (24*24*2 + 12*12*6).
const NUM_ANCHORS: usize = 2016;
/// Per-anchor outputs: 4 box + 7 keypoints * 2.
const PALM_STRIDE: usize = 18;

/// One detected hand in source-image pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Hand {
    /// `[x, y, w, h]`: landmark bounds shifted by `(0, -0.1h)` and enlarged 1.65x,
    /// exactly as the zoo's `mp_handpose.py` does. Not clamped to the image.
    pub bbox: [f32; 4],
    /// Landmark-model confidence, `0..=1`.
    pub score: f32,
    /// Palm-detector confidence (sigmoid), `0..=1`.
    pub palm_score: f32,
    /// Probability of a RIGHT hand, `0..=1`.
    pub handedness: f32,
    /// MediaPipe order (0 wrist, 1-4 thumb, 5-8 index, 9-12 middle, 13-16 ring,
    /// 17-20 pinky); x, y in source pixels, z relative depth (same scale as x/y, wrist-relative).
    pub landmarks: [[f32; 3]; 21],
}

/// A decoded palm detection in full-image pixels.
#[derive(Clone, Debug, PartialEq)]
struct Palm {
    /// `[x1, y1, x2, y2]`.
    bbox: [f32; 4],
    /// Zoo palm keypoints: 0 palm base, 1-5 finger bases, 6 thumb-ish point.
    lms: [[f32; 2]; 7],
    score: f32,
}

/// MediaPipe palm + landmark hand detector.
pub struct HandDetector {
    palm: Plan,
    landmark: Plan,
    anchors: Vec<[f32; 2]>,
    /// Output slots of the palm model: (boxes+keypoints, scores).
    palm_out: (usize, usize),
}

/// SSD anchor centers (normalised) exactly as the zoo's hard-coded table: strides 8,16,16,16
/// on a 192 input, 2 anchors per cell for stride 8 and 6 per cell (3 layers merged) for 16.
fn generate_anchors() -> Vec<[f32; 2]> {
    let mut v = Vec::with_capacity(NUM_ANCHORS);
    for (fm, per_cell) in [(24usize, 2usize), (12, 6)] {
        for y in 0..fm {
            for x in 0..fm {
                for _ in 0..per_cell {
                    v.push([(x as f32 + 0.5) / fm as f32, (y as f32 + 0.5) / fm as f32]);
                }
            }
        }
    }
    v
}

/// Axis-aligned region of the source image, clamped to it.
fn clamp_roi(img: &RgbImage, roi: Option<[f32; 4]>) -> Result<Option<[f32; 4]>> {
    let (w, h) = (img.width as f32, img.height as f32);
    let Some(r) = roi else {
        return Ok(Some([0.0, 0.0, w, h]));
    };
    ensure!(r.iter().all(|v| v.is_finite()), "non-finite roi");
    let x0 = r[0].clamp(0.0, w);
    let y0 = r[1].clamp(0.0, h);
    let x1 = (r[0] + r[2]).clamp(0.0, w);
    let y1 = (r[1] + r[3]).clamp(0.0, h);
    if x1 - x0 < 1.0 || y1 - y0 < 1.0 {
        return Ok(None);
    }
    Ok(Some([x0, y0, x1 - x0, y1 - y0]))
}

/// Letterbox geometry of a region into the palm input (zoo `_preprocess`).
struct Letterbox {
    sx: f32,
    sy: f32,
    left: usize,
    top: usize,
    nw: usize,
    nh: usize,
    /// Zoo `pad_bias`: `int(pad / ratio)` in region pixels.
    pad_bias: [f32; 2],
    /// `max(w, h)` of the region (normalised coords -> pixels).
    scale: f32,
}

impl Letterbox {
    fn new(rw: f32, rh: f32) -> Self {
        let ratio = (PALM_SIZE as f32 / rh).min(PALM_SIZE as f32 / rw);
        let nh = ((rh * ratio) as usize).clamp(1, PALM_SIZE);
        let nw = ((rw * ratio) as usize).clamp(1, PALM_SIZE);
        let (left, top) = ((PALM_SIZE - nw) / 2, (PALM_SIZE - nh) / 2);
        Self {
            sx: nw as f32 / rw,
            sy: nh as f32 / rh,
            left,
            top,
            nw,
            nh,
            pad_bias: [(left as f32 / ratio).trunc(), (top as f32 / ratio).trunc()],
            scale: rw.max(rh),
        }
    }
}

/// Decodes palm model outputs. `boxes` is `[2016*18]`, `scores` `[2016]` (raw logits).
/// Returns palms with sigmoid score >= `min_score`, NMS'd (IoU 0.3), best first, in region pixels.
fn decode_palms(
    boxes: &[f32],
    scores: &[f32],
    anchors: &[[f32; 2]],
    lb: &Letterbox,
    min_score: f32,
) -> Vec<Palm> {
    let size = PALM_SIZE as f32;
    let mut cands: Vec<Palm> = Vec::new();
    for (i, a) in anchors.iter().enumerate() {
        let s = 1.0 / (1.0 + (-scores[i]).exp());
        if s.is_nan() || s < min_score {
            continue;
        }
        let b = &boxes[i * PALM_STRIDE..(i + 1) * PALM_STRIDE];
        let px = |v: f32, anchor: f32, pad: f32| (v + anchor) * lb.scale - pad;
        let (cx, cy, w, h) = (b[0] / size, b[1] / size, b[2] / size, b[3] / size);
        let mut lms = [[0f32; 2]; 7];
        for (n, l) in lms.iter_mut().enumerate() {
            *l = [
                px(b[4 + 2 * n] / size, a[0], lb.pad_bias[0]),
                px(b[5 + 2 * n] / size, a[1], lb.pad_bias[1]),
            ];
        }
        let p = Palm {
            bbox: [
                px(cx - w / 2.0, a[0], lb.pad_bias[0]),
                px(cy - h / 2.0, a[1], lb.pad_bias[1]),
                px(cx + w / 2.0, a[0], lb.pad_bias[0]),
                px(cy + h / 2.0, a[1], lb.pad_bias[1]),
            ],
            lms,
            score: s,
        };
        if p.bbox
            .iter()
            .chain(p.lms.iter().flatten())
            .all(|v| v.is_finite())
        {
            cands.push(p);
        }
    }
    cands.sort_by(|a, b| b.score.total_cmp(&a.score));
    let xywh = |p: &Palm| {
        [
            p.bbox[0],
            p.bbox[1],
            p.bbox[2] - p.bbox[0],
            p.bbox[3] - p.bbox[1],
        ]
    };
    let mut keep: Vec<Palm> = Vec::new();
    for c in cands {
        if keep.iter().all(|k| iou(&xywh(k), &xywh(&c)) <= 0.3) {
            keep.push(c);
        }
    }
    keep
}

/// Rotated crop of the hand: maps landmark-model crop coordinates (`0..224`) to source pixels.
#[derive(Clone, Copy, Debug)]
struct CropXform {
    /// Rotation centre (source pixels), cos/sin of the rotation angle.
    cx: f32,
    cy: f32,
    cos: f32,
    sin: f32,
    /// Crop square origin in the rotated frame and source-pixels-per-crop-pixel.
    ox: f32,
    oy: f32,
    k: f32,
    /// Crop square side in rotated-frame pixels.
    side: f32,
}

impl CropXform {
    /// Builds the zoo's `_preprocess` geometry (rotation about the 4x-enlarged palm box centre,
    /// then a square crop around the rotated palm keypoints shifted by `-0.4h` and enlarged 3x).
    /// Out-of-image areas are zero, never clipped (small deviation from the zoo at image borders).
    fn from_palm(p: &Palm, img_w: f32, img_h: f32) -> Option<Self> {
        // Rotation centre: centre of the (truncated, image-clipped) 4x enlarged palm box.
        let c0 = [(p.bbox[0] + p.bbox[2]) / 2.0, (p.bbox[1] + p.bbox[3]) / 2.0];
        let half = [(p.bbox[2] - p.bbox[0]) * 2.0, (p.bbox[3] - p.bbox[1]) * 2.0];
        let lo = [
            (c0[0] - half[0]).trunc().clamp(0.0, img_w),
            (c0[1] - half[1]).trunc().clamp(0.0, img_h),
        ];
        let hi = [
            (c0[0] + half[0]).trunc().clamp(0.0, img_w),
            (c0[1] + half[1]).trunc().clamp(0.0, img_h),
        ];
        let (cx, cy) = ((lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0);

        let (p1, p2) = (p.lms[0], p.lms[2]);
        let mut rad = std::f32::consts::FRAC_PI_2 - (-(p2[1] - p1[1])).atan2(p2[0] - p1[0]);
        rad -= 2.0
            * std::f32::consts::PI
            * ((rad + std::f32::consts::PI) / (2.0 * std::f32::consts::PI)).floor();
        let (sin, cos) = rad.sin_cos();
        let mut x = Self {
            cx,
            cy,
            cos,
            sin,
            ox: 0.0,
            oy: 0.0,
            k: 1.0,
            side: 0.0,
        };

        let (mut mn, mut mx) = ([f32::MAX; 2], [f32::MIN; 2]);
        for l in &p.lms {
            let r = x.rotate(l[0], l[1]);
            for i in 0..2 {
                mn[i] = mn[i].min(r[i]);
                mx[i] = mx[i].max(r[i]);
            }
        }
        let wh = [mx[0] - mn[0], mx[1] - mn[1]];
        // shift (0, -0.4) * wh, then enlarge 3x about the centre; square side = max(w, h).
        let c = [(mn[0] + mx[0]) / 2.0, (mn[1] + mx[1]) / 2.0 - 0.4 * wh[1]];
        let side = wh[0].max(wh[1]) * 3.0;
        if !(side.is_finite()
            && side >= 1.0
            && c.iter().all(|v| v.is_finite())
            && x.cos.is_finite())
        {
            return None;
        }
        x.ox = c[0] - side / 2.0;
        x.oy = c[1] - side / 2.0;
        x.side = side;
        x.k = side / HAND_SIZE as f32;
        Some(x)
    }

    /// Source -> rotated frame (`cv::getRotationMatrix2D`, positive angle counter-clockwise).
    fn rotate(&self, x: f32, y: f32) -> [f32; 2] {
        let (dx, dy) = (x - self.cx, y - self.cy);
        [
            self.cos * dx + self.sin * dy + self.cx,
            -self.sin * dx + self.cos * dy + self.cy,
        ]
    }

    /// Crop coordinate (continuous, pixel `u` covers `u..u+1`) -> source pixel-index coordinate.
    fn crop_to_src(&self, tx: f32, ty: f32) -> [f32; 2] {
        let (xr, yr) = (self.ox + tx * self.k - 0.5, self.oy + ty * self.k - 0.5);
        let (dx, dy) = (xr - self.cx, yr - self.cy);
        [
            self.cos * dx - self.sin * dy + self.cx,
            self.sin * dx + self.cos * dy + self.cy,
        ]
    }
}

/// Zoo `HAND_BOX_*`: shift `(0,-0.1)*wh`, enlarge 1.65x; returns `[x, y, w, h]`.
fn hand_bbox(lms: &[[f32; 3]; 21]) -> [f32; 4] {
    let (mut mn, mut mx) = ([f32::MAX; 2], [f32::MIN; 2]);
    for l in lms {
        for i in 0..2 {
            mn[i] = mn[i].min(l[i]);
            mx[i] = mx[i].max(l[i]);
        }
    }
    let wh = [mx[0] - mn[0], mx[1] - mn[1]];
    let c = [(mn[0] + mx[0]) / 2.0, (mn[1] + mx[1]) / 2.0 - 0.1 * wh[1]];
    let (w, h) = (wh[0] * 1.65, wh[1] * 1.65);
    [c[0] - w / 2.0, c[1] - h / 2.0, w, h]
}

impl HandDetector {
    /// Loads the palm detector and the hand landmark ONNX models.
    pub fn load(palm_model: &Path, landmark_model: &Path) -> Result<Self> {
        let palm = load_plan(palm_model, [1, PALM_SIZE, PALM_SIZE, 3])?;
        let landmark = load_plan(landmark_model, [1, HAND_SIZE, HAND_SIZE, 3])?;
        Ok(Self {
            palm,
            landmark,
            anchors: generate_anchors(),
            palm_out: (0, 1),
        })
    }

    /// Runs the palm detector on `roi` (or the full frame), returning palms in full-image pixels.
    fn detect_palms(
        &self,
        img: &RgbImage,
        roi: Option<[f32; 4]>,
        min_score: f32,
    ) -> Result<Vec<Palm>> {
        img.validate()?;
        ensure!(!min_score.is_nan(), "NaN score threshold");
        let Some([rx, ry, rw, rh]) = clamp_roi(img, roi)? else {
            return Ok(Vec::new());
        };
        let lb = Letterbox::new(rw, rh);
        let mut buf = vec![0f32; PALM_SIZE * PALM_SIZE * 3];
        for y in 0..lb.nh {
            let sy = ry + (y as f32 + 0.5) / lb.sy - 0.5;
            for x in 0..lb.nw {
                let sx = rx + (x as f32 + 0.5) / lb.sx - 0.5;
                let o = ((y + lb.top) * PALM_SIZE + x + lb.left) * 3;
                for c in 0..3 {
                    buf[o + c] = img.sample(
                        sx.clamp(0.0, img.width as f32 - 1.0),
                        sy.clamp(0.0, img.height as f32 - 1.0),
                        c,
                    ) / 255.0;
                }
            }
        }
        let input = Tensor::from_shape(&[1, PALM_SIZE, PALM_SIZE, 3], &buf)?;
        let out = self.palm.run(tvec!(input.into()))?;
        ensure!(out.len() == 2, "unexpected palm output count {}", out.len());
        let boxes = out[self.palm_out.0].try_as_plain_ram()?.as_slice::<f32>()?;
        let scores = out[self.palm_out.1].try_as_plain_ram()?.as_slice::<f32>()?;
        ensure!(
            boxes.len() == NUM_ANCHORS * PALM_STRIDE && scores.len() == NUM_ANCHORS,
            "unexpected palm output shapes"
        );
        let mut palms = decode_palms(boxes, scores, &self.anchors, &lb, min_score);
        for p in palms.iter_mut() {
            for v in [0usize, 2] {
                p.bbox[v] += rx;
                p.bbox[v + 1] += ry;
            }
            for l in p.lms.iter_mut() {
                l[0] += rx;
                l[1] += ry;
            }
        }
        Ok(palms)
    }

    /// Landmark stage for one palm (zoo `MPHandPose.infer`). `None` if confidence < `min_score`
    /// or the geometry is degenerate.
    fn run_landmarks(&self, img: &RgbImage, palm: &Palm, min_score: f32) -> Result<Option<Hand>> {
        let Some(xf) = CropXform::from_palm(palm, img.width as f32, img.height as f32) else {
            return Ok(None);
        };
        let mut buf = vec![0f32; HAND_SIZE * HAND_SIZE * 3];
        for v in 0..HAND_SIZE {
            for u in 0..HAND_SIZE {
                let [sx, sy] = xf.crop_to_src(u as f32 + 0.5, v as f32 + 0.5);
                let o = (v * HAND_SIZE + u) * 3;
                for c in 0..3 {
                    buf[o + c] = img.sample(sx, sy, c) / 255.0;
                }
            }
        }
        let input = Tensor::from_shape(&[1, HAND_SIZE, HAND_SIZE, 3], &buf)?;
        let out = self.landmark.run(tvec!(input.into()))?;
        ensure!(
            out.len() == 4,
            "unexpected landmark output count {}",
            out.len()
        );
        // Order (zoo): landmarks [1,63], confidence [1,1], handedness [1,1], world landmarks [1,63].
        let raw = out[0].try_as_plain_ram()?.as_slice::<f32>()?;
        let conf = out[1].try_as_plain_ram()?.as_slice::<f32>()?;
        let hand = out[2].try_as_plain_ram()?.as_slice::<f32>()?;
        ensure!(
            raw.len() == 63 && conf.len() == 1 && hand.len() == 1,
            "unexpected landmark output shapes"
        );
        let (conf, hand) = (conf[0], hand[0]);
        if conf.is_nan() || conf < min_score || !hand.is_finite() {
            return Ok(None);
        }
        let mut landmarks = [[0f32; 3]; 21];
        for (i, l) in landmarks.iter_mut().enumerate() {
            let [x, y] = xf.crop_to_src(raw[i * 3], raw[i * 3 + 1]);
            *l = [x, y, raw[i * 3 + 2] * xf.k];
        }
        if !landmarks.iter().flatten().all(|v| v.is_finite()) {
            return Ok(None);
        }
        Ok(Some(Hand {
            bbox: hand_bbox(&landmarks),
            score: conf.min(1.0),
            palm_score: palm.score,
            handedness: hand.clamp(0.0, 1.0),
            landmarks,
        }))
    }

    /// Benchmark/diagnostic hook: runs the landmark stage on a hand-made palm (`[x1,y1,x2,y2]`
    /// plus the 7 zoo palm keypoints), bypassing the palm detector. Not part of the stable API.
    #[doc(hidden)]
    pub fn landmarks_for_palm(
        &self,
        img: &RgbImage,
        palm_bbox: [f32; 4],
        palm_landmarks: [[f32; 2]; 7],
        min_score: f32,
    ) -> Result<Option<Hand>> {
        img.validate()?;
        ensure!(!min_score.is_nan(), "NaN score threshold");
        ensure!(
            palm_bbox
                .iter()
                .chain(palm_landmarks.iter().flatten())
                .all(|v| v.is_finite()),
            "non-finite palm"
        );
        let palm = Palm {
            bbox: palm_bbox,
            lms: palm_landmarks,
            score: 1.0,
        };
        self.run_landmarks(img, &palm, min_score)
    }

    /// Detects up to `max_hands` hands, best palm first. `min_score` thresholds both the palm
    /// score and the landmark confidence. `roi` (`[x, y, w, h]` source pixels, clamped to the
    /// image) restricts the palm search; the landmark crop may still read pixels outside it.
    /// Errors on malformed images or NaN/non-finite arguments; an empty ROI yields no hands.
    pub fn detect(
        &self,
        img: &RgbImage,
        roi: Option<[f32; 4]>,
        max_hands: usize,
        min_score: f32,
    ) -> Result<Vec<Hand>> {
        let palms = self.detect_palms(img, roi, min_score)?;
        let mut hands = Vec::new();
        for p in palms.iter().take(max_hands.min(64)) {
            if let Some(h) = self.run_landmarks(img, p, min_score)? {
                hands.push(h);
            }
        }
        Ok(hands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_match_zoo_table() {
        let a = generate_anchors();
        assert_eq!(a.len(), NUM_ANCHORS);
        let near =
            |p: [f32; 2], q: [f32; 2]| (p[0] - q[0]).abs() < 1e-6 && (p[1] - q[1]).abs() < 1e-6;
        assert!(near(a[0], [0.02083333, 0.02083333]) && near(a[1], [0.02083333, 0.02083333]));
        assert!(near(a[2], [0.0625, 0.02083333]) && near(a[3], [0.0625, 0.02083333]));
        assert!(near(a[1151], [0.9791667, 0.9791667]));
        for p in &a[1152..1158] {
            assert!(near(*p, [0.04166667, 0.04166667]));
        }
        assert!(near(a[2015], [0.9583333, 0.9583333]) && near(a[2010], [0.9583333, 0.9583333]));
    }

    fn xform() -> CropXform {
        let p = Palm {
            bbox: [100.0, 80.0, 160.0, 150.0],
            lms: [
                [130.0, 140.0],
                [110.0, 100.0],
                [128.0, 95.0],
                [140.0, 98.0],
                [150.0, 105.0],
                [112.0, 120.0],
                [118.0, 128.0],
            ],
            score: 0.9,
        };
        CropXform::from_palm(&p, 640.0, 480.0).unwrap()
    }

    #[test]
    fn rotation_roundtrip() {
        let x = xform();
        for (px, py) in [(0.0, 0.0), (300.5, 200.25), (639.0, 479.0)] {
            let r = x.rotate(px, py);
            // inverse of rotate() is crop_to_src with identity crop mapping (k=1, o=0, +0.5 offset)
            let id = CropXform {
                ox: 0.0,
                oy: 0.0,
                k: 1.0,
                ..x
            };
            let back = id.crop_to_src(r[0] + 0.5, r[1] + 0.5);
            assert!(
                (back[0] - px).abs() < 1e-3 && (back[1] - py).abs() < 1e-3,
                "{back:?}"
            );
        }
    }

    #[test]
    fn crop_centre_and_upright() {
        // Palm base straight below the middle-finger base => angle 0, crop is axis aligned.
        let p = Palm {
            bbox: [100.0, 100.0, 140.0, 140.0],
            lms: [
                [120.0, 140.0],
                [110.0, 110.0],
                [120.0, 105.0],
                [130.0, 110.0],
                [135.0, 115.0],
                [105.0, 120.0],
                [108.0, 130.0],
            ],
            score: 1.0,
        };
        let x = CropXform::from_palm(&p, 640.0, 480.0).unwrap();
        assert!(x.sin.abs() < 1e-5 && (x.cos - 1.0).abs() < 1e-5);
        // crop centre maps to the shifted landmark-box centre
        let c = x.crop_to_src(112.0, 112.0);
        assert!((c[0] - 120.0).abs() < 1.0, "{c:?}");
        // +y in the crop is +y in the source when upright
        let a = x.crop_to_src(112.0, 0.0);
        let b = x.crop_to_src(112.0, 224.0);
        assert!(b[1] > a[1] && (b[0] - a[0]).abs() < 1e-3);
        // 90 degree case: middle finger to the right of the palm base => hand rotated, crop up != image up
        let mut q = p.clone();
        q.lms[2] = [150.0, 140.0];
        let y = CropXform::from_palm(&q, 640.0, 480.0).unwrap();
        assert!((y.sin.abs() - 1.0).abs() < 1e-3);
    }

    #[test]
    fn decode_synthetic_tensor() {
        let anchors = generate_anchors();
        let lb = Letterbox::new(192.0, 192.0);
        assert_eq!((lb.nw, lb.nh, lb.left, lb.top), (192, 192, 0, 0));
        let mut boxes = vec![0f32; NUM_ANCHORS * PALM_STRIDE];
        let mut scores = vec![-10f32; NUM_ANCHORS];
        // anchor 1152 sits at (0.0416.., 0.0416..); zero delta box of size 19.2px at that centre
        boxes[1152 * PALM_STRIDE + 2] = 19.2;
        boxes[1152 * PALM_STRIDE + 3] = 19.2;
        scores[1152] = 4.0;
        // a duplicate overlapping anchor with lower score must be suppressed
        boxes[1153 * PALM_STRIDE + 2] = 19.2;
        boxes[1153 * PALM_STRIDE + 3] = 19.2;
        scores[1153] = 2.0;
        let palms = decode_palms(&boxes, &scores, &anchors, &lb, 0.5);
        assert_eq!(palms.len(), 1);
        let p = &palms[0];
        let (c, half) = (0.04166667 * 192.0, 19.2 / 192.0 * 192.0 / 2.0);
        assert!(
            (p.bbox[0] - (c - half)).abs() < 1e-3 && (p.bbox[2] - (c + half)).abs() < 1e-3,
            "{p:?}"
        );
        assert!((p.score - 1.0 / (1.0 + (-4f32).exp())).abs() < 1e-6);
        assert!((p.lms[3][0] - c).abs() < 1e-3);
        // threshold above everything
        assert!(decode_palms(&boxes, &scores, &anchors, &lb, 0.999).is_empty());
        // non-square region: letterbox pads top/bottom
        let lb = Letterbox::new(640.0, 480.0);
        assert_eq!((lb.nw, lb.nh, lb.left, lb.top), (192, 144, 0, 24));
        assert_eq!(lb.pad_bias, [0.0, 80.0]);
    }

    #[test]
    fn roi_and_validation() {
        let d = vec![0u8; 8 * 8 * 3];
        let img = RgbImage {
            width: 8,
            height: 8,
            data: &d,
        };
        assert_eq!(clamp_roi(&img, None).unwrap(), Some([0.0, 0.0, 8.0, 8.0]));
        assert_eq!(
            clamp_roi(&img, Some([-4.0, 2.0, 8.0, 100.0])).unwrap(),
            Some([0.0, 2.0, 4.0, 6.0])
        );
        assert_eq!(clamp_roi(&img, Some([20.0, 0.0, 5.0, 5.0])).unwrap(), None);
        assert_eq!(clamp_roi(&img, Some([0.0, 0.0, 0.5, 5.0])).unwrap(), None);
        assert!(clamp_roi(&img, Some([f32::NAN, 0.0, 5.0, 5.0])).is_err());
        let short = [0u8; 5];
        assert!(RgbImage {
            width: 8,
            height: 8,
            data: &short
        }
        .validate()
        .is_err());
    }

    #[test]
    fn hand_bbox_math() {
        let mut l = [[0f32; 3]; 21];
        l[1] = [10.0, 20.0, 0.0];
        l[2] = [30.0, 60.0, 0.0];
        let b = hand_bbox(&l);
        // landmarks span x 0..30, y 0..60 (others at origin)
        assert!((b[2] - 30.0 * 1.65).abs() < 1e-3 && (b[3] - 60.0 * 1.65).abs() < 1e-3);
        assert!((b[0] + b[2] / 2.0 - 15.0).abs() < 1e-3 && (b[1] + b[3] / 2.0 - 24.0).abs() < 1e-3);
    }
}
