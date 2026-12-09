// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors

//! Pure-Rust face detection (YuNet), face embedding (SFace) and cheap image
//! features for WindyOpenCam. Inference runs on `tract-onnx`; there is no C/C++
//! runtime, no network access and nothing is ever written to disk.
//!
//! Pixel conventions: all images are packed RGB8. YuNet is fed BGR `0..=255`
//! floats; SFace is fed **RGB** `0..=255` floats (OpenCV calls
//! `blobFromImage(.., swapRB=true)` on its BGR frame before SFace).

pub mod hand;
pub mod person;
pub mod segment;

use anyhow::{anyhow, bail, ensure, Context, Result};
use std::path::Path;
use tract_onnx::prelude::*;

/// Largest accepted image side; bounds every allocation.
const MAX_SIDE: u32 = 8192;
/// Suggested cosine-similarity threshold for "same person" (OpenCV docs, SFace).
pub const COSINE_THRESHOLD: f32 = 0.363;

type Plan = std::sync::Arc<TypedRunnableModel>;

/// Borrowed packed RGB8 image, row-major, `data.len() == width * height * 3`.
#[derive(Clone, Copy, Debug)]
pub struct RgbImage<'a> {
    pub width: u32,
    pub height: u32,
    pub data: &'a [u8],
}

impl RgbImage<'_> {
    /// Checks sizes and buffer length (never panics, no overflow).
    fn validate(&self) -> Result<()> {
        ensure!(self.width > 0 && self.height > 0, "empty image");
        ensure!(
            self.width <= MAX_SIDE && self.height <= MAX_SIDE,
            "image too large"
        );
        let need = self.width as usize * self.height as usize * 3;
        ensure!(
            self.data.len() == need,
            "bad buffer length {} (expected {need})",
            self.data.len()
        );
        Ok(())
    }

    /// Bilinear sample of channel `c` at continuous pixel-index coords; outside the image -> 0.
    fn sample(&self, x: f32, y: f32, c: usize) -> f32 {
        let (w, h) = (self.width as i64, self.height as i64);
        let (fx, fy) = (x.floor(), y.floor());
        let (x0, y0) = (fx as i64, fy as i64);
        let (tx, ty) = (x - fx, y - fy);
        let px = |xx: i64, yy: i64| -> f32 {
            if xx < 0 || yy < 0 || xx >= w || yy >= h {
                0.0
            } else {
                self.data[(yy as usize * w as usize + xx as usize) * 3 + c] as f32
            }
        };
        let top = px(x0, y0) * (1.0 - tx) + px(x0 + 1, y0) * tx;
        let bot = px(x0, y0 + 1) * (1.0 - tx) + px(x0 + 1, y0 + 1) * tx;
        top * (1.0 - ty) + bot * ty
    }
}

/// One detected face, in source-image pixel coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct Face {
    /// `[x, y, w, h]` (top-left origin). Not clamped to the image.
    pub bbox: [f32; 4],
    /// `sqrt(cls * obj)` in `0..=1`.
    pub score: f32,
    /// Right eye, left eye, nose tip, right mouth corner, left mouth corner
    /// (YuNet order; "right" is the subject's right, i.e. smaller x in the image).
    pub landmarks: [[f32; 2]; 5],
}

/// Loads an ONNX file with a fixed NCHW f32 input. Stale `value_info` and output
/// shape annotations are dropped so tract re-infers shapes for the chosen size.
fn load_plan(path: &Path, shape: [usize; 4]) -> Result<Plan> {
    let mut proto = tract_onnx::onnx()
        .proto_model_for_path(path)
        .with_context(|| format!("reading {}", path.display()))?;
    if let Some(g) = proto.graph.as_mut() {
        g.value_info.clear();
        for o in g.output.iter_mut() {
            o.r#type = None;
        }
    }
    let mut model = tract_onnx::onnx().model_for_proto_model(&proto)?;
    model.set_input_fact(0, f32::fact(shape).into())?;
    model.into_optimized()?.into_runnable()
}

/// YuNet (2023mar) face detector.
pub struct Detector {
    plan: Plan,
    /// Requested letterbox size.
    in_w: u32,
    in_h: u32,
    /// Network size: requested size rounded up to a multiple of 32 (bottom/right zero pad, as OpenCV).
    pad_w: u32,
    pad_h: u32,
}

impl Detector {
    /// Loads the YuNet ONNX model for frames letterboxed into `input_w` x `input_h`
    /// (each in `1..=4096`; the network itself runs at the size rounded up to a multiple of 32).
    pub fn load(path: &Path, input_w: u32, input_h: u32) -> Result<Self> {
        ensure!(
            (1..=4096).contains(&input_w) && (1..=4096).contains(&input_h),
            "input size out of range"
        );
        let pad_w = input_w.div_ceil(32) * 32;
        let pad_h = input_h.div_ceil(32) * 32;
        let plan = load_plan(path, [1, 3, pad_h as usize, pad_w as usize])?;
        Ok(Self {
            plan,
            in_w: input_w,
            in_h: input_h,
            pad_w,
            pad_h,
        })
    }

    /// Detects faces scoring at least `score_thresh`, sorted by descending score
    /// (NMS IoU 0.3). The image is scaled to fit the input size preserving aspect
    /// ratio (top-left anchored, zero padded) and results are mapped back to
    /// source pixels. Errors on malformed images or a NaN threshold.
    pub fn detect(&self, img: &RgbImage, score_thresh: f32) -> Result<Vec<Face>> {
        img.validate()?;
        ensure!(!score_thresh.is_nan(), "NaN score threshold");
        let scale = (self.in_w as f32 / img.width as f32).min(self.in_h as f32 / img.height as f32);
        let sw = ((img.width as f32 * scale).round() as u32).clamp(1, self.pad_w) as usize;
        let sh = ((img.height as f32 * scale).round() as u32).clamp(1, self.pad_h) as usize;

        // Planar BGR, 0..255, zero padded.
        let (pw, ph) = (self.pad_w as usize, self.pad_h as usize);
        let mut buf = vec![0f32; 3 * pw * ph];
        for y in 0..sh {
            let sy = ((y as f32 + 0.5) / scale - 0.5).clamp(0.0, img.height as f32 - 1.0);
            for x in 0..sw {
                let sx = ((x as f32 + 0.5) / scale - 0.5).clamp(0.0, img.width as f32 - 1.0);
                for c in 0..3 {
                    buf[(2 - c) * pw * ph + y * pw + x] = img.sample(sx, sy, c);
                }
            }
        }
        let input = Tensor::from_shape(&[1, 3, ph, pw], &buf)?;
        let out = self.plan.run(tvec!(input.into()))?;
        ensure!(
            out.len() == 12,
            "unexpected YuNet output count {}",
            out.len()
        );

        // Outputs: cls_8/16/32, obj_8/16/32, bbox_8/16/32, kps_8/16/32.
        let mut cands: Vec<Face> = Vec::new();
        for (i, stride) in [8usize, 16, 32].into_iter().enumerate() {
            let (cols, rows) = (pw / stride, ph / stride);
            let n = cols * rows;
            let cls = out[i].try_as_plain_ram()?.as_slice::<f32>()?;
            let obj = out[i + 3].try_as_plain_ram()?.as_slice::<f32>()?;
            let bbox = out[i + 6].try_as_plain_ram()?.as_slice::<f32>()?;
            let kps = out[i + 9].try_as_plain_ram()?.as_slice::<f32>()?;
            ensure!(
                cls.len() == n && obj.len() == n && bbox.len() == n * 4 && kps.len() == n * 10,
                "unexpected YuNet output shape at stride {stride}"
            );
            let s = stride as f32;
            for idx in 0..n {
                let score = (cls[idx].clamp(0.0, 1.0) * obj[idx].clamp(0.0, 1.0)).sqrt();
                if !score.is_finite() || score < score_thresh {
                    continue;
                }
                let (r, c) = ((idx / cols) as f32, (idx % cols) as f32);
                let b = &bbox[idx * 4..idx * 4 + 4];
                let (cx, cy) = ((c + b[0]) * s, (r + b[1]) * s);
                let (w, h) = (b[2].exp() * s, b[3].exp() * s);
                let mut landmarks = [[0f32; 2]; 5];
                for (n, lm) in landmarks.iter_mut().enumerate() {
                    *lm = [
                        (kps[idx * 10 + 2 * n] + c) * s / scale,
                        (kps[idx * 10 + 2 * n + 1] + r) * s / scale,
                    ];
                }
                let face = Face {
                    bbox: [
                        (cx - w / 2.0) / scale,
                        (cy - h / 2.0) / scale,
                        w / scale,
                        h / scale,
                    ],
                    score,
                    landmarks,
                };
                if face
                    .bbox
                    .iter()
                    .chain(face.landmarks.iter().flatten())
                    .all(|v| v.is_finite())
                {
                    cands.push(face);
                }
            }
        }
        Ok(nms(cands, 0.3, 5000))
    }
}

fn iou(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    let iw = (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
    let ih = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
    if iw <= 0.0 || ih <= 0.0 {
        return 0.0;
    }
    let inter = iw * ih;
    let union = a[2] * a[3] + b[2] * b[3] - inter;
    if union > 0.0 {
        inter / union
    } else {
        0.0
    }
}

/// Greedy NMS: highest scores first, drops boxes with IoU > `thresh`; at most `top_k` inputs considered.
fn nms(mut faces: Vec<Face>, thresh: f32, top_k: usize) -> Vec<Face> {
    faces.sort_by(|a, b| b.score.total_cmp(&a.score));
    faces.truncate(top_k);
    let mut keep: Vec<Face> = Vec::new();
    for f in faces {
        if keep.iter().all(|k| iou(&k.bbox, &f.bbox) <= thresh) {
            keep.push(f);
        }
    }
    keep
}

/// ArcFace 5-point template at 112x112 (identical to OpenCV's SFace alignment).
const TEMPLATE: [[f32; 2]; 5] = [
    [38.2946, 51.6963],
    [73.5318, 51.5014],
    [56.0252, 71.7366],
    [41.5493, 92.3655],
    [70.7299, 92.2041],
];

/// Least-squares similarity transform (rotation + uniform scale + translation,
/// no reflection; the 2-D Umeyama solution) mapping `src` onto `dst`.
/// Returns `[a, b, tx, ty]` with `x' = a*x - b*y + tx`, `y' = b*x + a*y + ty`.
fn similarity(src: &[[f32; 2]; 5], dst: &[[f32; 2]; 5]) -> Option<[f64; 4]> {
    let mean = |p: &[[f32; 2]; 5]| {
        let (mut x, mut y) = (0f64, 0f64);
        for q in p {
            x += q[0] as f64;
            y += q[1] as f64;
        }
        (x / 5.0, y / 5.0)
    };
    let (sm, dm) = (mean(src), mean(dst));
    let (mut num_a, mut num_b, mut den) = (0f64, 0f64, 0f64);
    for (s, d) in src.iter().zip(dst) {
        let (sx, sy) = (s[0] as f64 - sm.0, s[1] as f64 - sm.1);
        let (dx, dy) = (d[0] as f64 - dm.0, d[1] as f64 - dm.1);
        num_a += sx * dx + sy * dy;
        num_b += sx * dy - sy * dx;
        den += sx * sx + sy * sy;
    }
    if den <= 1e-6 || !den.is_finite() {
        return None;
    }
    let (a, b) = (num_a / den, num_b / den);
    Some([
        a,
        b,
        dm.0 - (a * sm.0 - b * sm.1),
        dm.1 - (b * sm.0 + a * sm.1),
    ])
}

/// SFace (2021dec) face embedder.
pub struct Recognizer {
    plan: Plan,
}

impl Recognizer {
    /// Loads the SFace ONNX model (input 1x3x112x112).
    pub fn load(path: &Path) -> Result<Self> {
        Ok(Self {
            plan: load_plan(path, [1, 3, 112, 112])?,
        })
    }

    /// Aligns `face` to the 112x112 ArcFace template using its 5 landmarks
    /// (similarity transform, bilinear sampling, zero border) and returns the
    /// L2-normalised 128-d embedding.
    pub fn embed(&self, img: &RgbImage, face: &Face) -> Result<[f32; 128]> {
        img.validate()?;
        ensure!(
            face.landmarks.iter().flatten().all(|v| v.is_finite()),
            "non-finite landmarks"
        );
        let m = similarity(&face.landmarks, &TEMPLATE)
            .ok_or_else(|| anyhow!("degenerate landmarks"))?;
        let (a, b) = (m[0], m[1]);
        let k = a * a + b * b;
        ensure!(k > 0.0, "degenerate landmarks");
        let mut buf = vec![0f32; 3 * 112 * 112];
        for y in 0..112usize {
            for x in 0..112usize {
                // Output (template) pixel -> source pixel via the inverse of [a -b; b a].
                let (dx, dy) = (x as f64 - m[2], y as f64 - m[3]);
                let sx = ((a * dx + b * dy) / k) as f32;
                let sy = ((-b * dx + a * dy) / k) as f32;
                for c in 0..3 {
                    buf[c * 112 * 112 + y * 112 + x] = img.sample(sx, sy, c);
                }
            }
        }
        let input = Tensor::from_shape(&[1, 3, 112, 112], &buf)?;
        let out = self.plan.run(tvec!(input.into()))?;
        let v = out[0].try_as_plain_ram()?.as_slice::<f32>()?;
        if v.len() != 128 {
            bail!("unexpected SFace output length {}", v.len());
        }
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        ensure!(norm.is_finite() && norm > 1e-12, "degenerate embedding");
        let mut e = [0f32; 128];
        for (o, x) in e.iter_mut().zip(v) {
            *o = x / norm;
        }
        Ok(e)
    }
}

/// Cosine similarity of two embeddings; 0 if either has zero/non-finite norm.
pub fn cosine(a: &[f32; 128], b: &[f32; 128]) -> f32 {
    let (mut d, mut na, mut nb) = (0f32, 0f32, 0f32);
    for (x, y) in a.iter().zip(b) {
        d += x * y;
        na += x * x;
        nb += y * y;
    }
    let r = d / (na.sqrt() * nb.sqrt());
    if r.is_finite() {
        r
    } else {
        0.0
    }
}

/// Rough head orientation in degrees. **An approximation** from 5 landmarks only,
/// not a calibrated 3-D pose; good for "roughly frontal?" gating.
///
/// Signs: `yaw > 0` nose shifted toward image-right (toward the subject's left eye);
/// `pitch > 0` looking up (nose closer to the eyes); `roll > 0` clockwise tilt on screen
/// (image y points down, so the left eye sits lower than the right eye).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub yaw: f32,
    pub pitch: f32,
    pub roll: f32,
}

/// Estimates [`Pose`]: roll from the eye line, yaw from the nose offset from the eye
/// midpoint (along the eye axis, over inter-ocular distance), pitch from where the nose
/// sits between the eye line and the mouth line. All zeros on degenerate/non-finite input.
pub fn estimate_pose(face: &Face) -> Pose {
    let zero = Pose {
        yaw: 0.0,
        pitch: 0.0,
        roll: 0.0,
    };
    let l = &face.landmarks;
    if !l.iter().flatten().all(|v| v.is_finite()) {
        return zero;
    }
    let (ex, ey) = (l[1][0] - l[0][0], l[1][1] - l[0][1]);
    let d = ex.hypot(ey);
    if d <= 1e-3 || !d.is_finite() {
        return zero;
    }
    let roll = ey.atan2(ex);
    let (ux, uy) = (ex / d, ey / d); // eye axis; "down" is (-uy, ux)
    let mid = [(l[0][0] + l[1][0]) / 2.0, (l[0][1] + l[1][1]) / 2.0];
    let to = |p: [f32; 2]| {
        let (dx, dy) = (p[0] - mid[0], p[1] - mid[1]);
        (dx * ux + dy * uy, -dx * uy + dy * ux)
    };
    let (nx, ny) = to(l[2]);
    let (_, my) = to([(l[3][0] + l[4][0]) / 2.0, (l[3][1] + l[4][1]) / 2.0]);
    // The nose protrudes roughly 0.6 inter-ocular distances from the face plane.
    let yaw = (nx / d / 0.6).clamp(-1.0, 1.0).asin();
    // Frontal faces put the nose about halfway down the eye->mouth span.
    let t = if my.abs() > 1e-3 { ny / my } else { 0.5 };
    let pitch = (0.5 - t).clamp(-0.5, 0.5) * 100.0;
    Pose {
        yaw: yaw.to_degrees(),
        pitch,
        roll: roll.to_degrees(),
    }
}

/// BT.601 full-range (Y, Cb, Cr) of one RGB pixel.
fn ycbcr(p: &[u8]) -> (f32, f32, f32) {
    let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
    (
        0.299 * r + 0.587 * g + 0.114 * b,
        128.0 - 0.168_736 * r - 0.331_264 * g + 0.5 * b,
        128.0 + 0.5 * r - 0.418_688 * g - 0.081_312 * b,
    )
}

/// Mean `[Y, Cb, Cr]` (BT.601 full range) per block of a `cols` x `rows` grid, row-major.
/// Empty for invalid images, zero dimensions, or more than 2^20 blocks.
/// When the grid is finer than the image, blocks are clamped to at least 1 px.
pub fn block_grid(img: &RgbImage, cols: u32, rows: u32) -> Vec<[f32; 3]> {
    if img.validate().is_err() || cols == 0 || rows == 0 || (cols as u64 * rows as u64) > 1 << 20 {
        return Vec::new();
    }
    let (w, h) = (img.width as u64, img.height as u64);
    // Block i of n spans [start, end) of `size`, at least one pixel wide.
    let span = |i: u64, n: u64, size: u64| {
        let start = (i * size / n).min(size - 1);
        (start, ((i + 1) * size / n).max(start + 1).min(size))
    };
    let mut out = Vec::with_capacity((cols * rows) as usize);
    for r in 0..rows as u64 {
        let (y0, y1) = span(r, rows as u64, h);
        for c in 0..cols as u64 {
            let (x0, x1) = span(c, cols as u64, w);
            let mut s = [0f64; 3];
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = (y * w + x) as usize * 3;
                    let (a, b, cr) = ycbcr(&img.data[i..i + 3]);
                    s[0] += a as f64;
                    s[1] += b as f64;
                    s[2] += cr as f64;
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as f64;
            out.push([(s[0] / n) as f32, (s[1] / n) as f32, (s[2] / n) as f32]);
        }
    }
    out
}

/// Fraction of pixels in `roi` (`[x, y, w, h]`, clamped to the image) whose YCrCb falls in
/// the skin box Cr 133..=173, Cb 77..=127. 0 for an empty/NaN ROI or invalid image.
pub fn skin_ratio(img: &RgbImage, roi: [f32; 4]) -> f32 {
    if img.validate().is_err() || roi.iter().any(|v| !v.is_finite()) {
        return 0.0;
    }
    let (w, h) = (img.width as f32, img.height as f32);
    let x0 = roi[0].floor().clamp(0.0, w) as usize;
    let y0 = roi[1].floor().clamp(0.0, h) as usize;
    let x1 = (roi[0] + roi[2]).ceil().clamp(0.0, w) as usize;
    let y1 = (roi[1] + roi[3]).ceil().clamp(0.0, h) as usize;
    if x1 <= x0 || y1 <= y0 {
        return 0.0;
    }
    let mut skin = 0usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let i = (y * img.width as usize + x) * 3;
            let (_, cb, cr) = ycbcr(&img.data[i..i + 3]);
            if (133.0..=173.0).contains(&cr.round()) && (77.0..=127.0).contains(&cb.round()) {
                skin += 1;
            }
        }
    }
    skin as f32 / ((x1 - x0) * (y1 - y0)) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
        (0..w * h).flat_map(|_| rgb).collect()
    }

    fn face_at(score: f32, bbox: [f32; 4]) -> Face {
        Face {
            bbox,
            score,
            landmarks: [[0.0; 2]; 5],
        }
    }

    #[test]
    fn similarity_template_is_identity() {
        let m = similarity(&TEMPLATE, &TEMPLATE).unwrap();
        assert!(
            (m[0] - 1.0).abs() < 1e-9
                && m[1].abs() < 1e-9
                && m[2].abs() < 1e-6
                && m[3].abs() < 1e-6
        );
    }

    #[test]
    fn similarity_recovers_known_transform() {
        // src = template rotated 20 deg, scaled 1.7, shifted; the fit must map src back onto template.
        let (s, th) = (1.7f32, 20f32.to_radians());
        let mut src = [[0f32; 2]; 5];
        for (o, t) in src.iter_mut().zip(&TEMPLATE) {
            *o = [
                s * (th.cos() * t[0] - th.sin() * t[1]) + 30.0,
                s * (th.sin() * t[0] + th.cos() * t[1]) - 12.0,
            ];
        }
        let m = similarity(&src, &TEMPLATE).unwrap();
        for (p, t) in src.iter().zip(&TEMPLATE) {
            let x = m[0] * p[0] as f64 - m[1] * p[1] as f64 + m[2];
            let y = m[1] * p[0] as f64 + m[0] * p[1] as f64 + m[3];
            assert!((x - t[0] as f64).abs() < 1e-2 && (y - t[1] as f64).abs() < 1e-2);
        }
        assert!(similarity(&[[1.0, 1.0]; 5], &TEMPLATE).is_none());
    }

    #[test]
    fn nms_suppresses_overlap_keeps_best() {
        let v = vec![
            face_at(0.6, [0.0, 0.0, 10.0, 10.0]),
            face_at(0.9, [1.0, 1.0, 10.0, 10.0]),
            face_at(0.8, [50.0, 50.0, 10.0, 10.0]),
        ];
        let k = nms(v, 0.3, 5000);
        let scores: Vec<f32> = k.iter().map(|f| f.score).collect();
        assert_eq!(scores, vec![0.9, 0.8]);
    }

    #[test]
    fn cosine_basics() {
        let mut a = [0f32; 128];
        let mut b = [0f32; 128];
        a[0] = 1.0;
        b[0] = 2.0;
        assert!((cosine(&a, &b) - 1.0).abs() < 1e-6);
        b[0] = -1.0;
        assert!((cosine(&a, &b) + 1.0).abs() < 1e-6);
        b = [0.0; 128];
        b[1] = 1.0;
        assert!(cosine(&a, &b).abs() < 1e-6);
        assert_eq!(cosine(&a, &[0.0; 128]), 0.0);
    }

    fn frontal() -> Face {
        Face {
            bbox: [0.0; 4],
            score: 1.0,
            landmarks: TEMPLATE,
        }
    }

    #[test]
    fn pose_signs() {
        let p = estimate_pose(&frontal());
        assert!(
            p.yaw.abs() < 5.0 && p.pitch.abs() < 5.0 && p.roll.abs() < 1.0,
            "{p:?}"
        );
        let mut f = frontal();
        f.landmarks[2][0] += 10.0; // nose toward image-right
        assert!(estimate_pose(&f).yaw > 10.0);
        let mut f = frontal();
        f.landmarks[2][1] -= 8.0; // nose up toward eyes
        assert!(estimate_pose(&f).pitch > 5.0);
        let mut f = frontal();
        f.landmarks[1][1] += 8.0; // left eye lower => clockwise
        assert!(estimate_pose(&f).roll > 5.0);
        // roll must not leak into yaw/pitch for a rigidly rotated frontal face
        let th = 25f32.to_radians();
        let mut f = frontal();
        for l in f.landmarks.iter_mut() {
            *l = [
                th.cos() * l[0] - th.sin() * l[1],
                th.sin() * l[0] + th.cos() * l[1],
            ];
        }
        let p = estimate_pose(&f);
        assert!(
            (p.roll - 25.0).abs() < 0.5 && p.yaw.abs() < 5.0 && p.pitch.abs() < 5.0,
            "{p:?}"
        );
        f.landmarks[0][0] = f32::NAN;
        assert_eq!(
            estimate_pose(&f),
            Pose {
                yaw: 0.0,
                pitch: 0.0,
                roll: 0.0
            }
        );
    }

    #[test]
    fn skin_and_grid_on_synthetic() {
        // left half skin-ish (224,172,148 -> Cr~156, Cb~107), right half blue
        let (w, h) = (8u32, 4u32);
        let mut d = Vec::new();
        for _ in 0..h {
            for x in 0..w {
                d.extend(if x < 4 {
                    [224u8, 172, 148]
                } else {
                    [0, 0, 255]
                });
            }
        }
        let img = RgbImage {
            width: w,
            height: h,
            data: &d,
        };
        assert!((skin_ratio(&img, [0.0, 0.0, 8.0, 4.0]) - 0.5).abs() < 1e-6);
        assert_eq!(skin_ratio(&img, [0.0, 0.0, 4.0, 4.0]), 1.0);
        assert_eq!(skin_ratio(&img, [4.0, 0.0, 100.0, 100.0]), 0.0); // clamped
        assert_eq!(skin_ratio(&img, [20.0, 0.0, 5.0, 5.0]), 0.0); // outside
        assert_eq!(skin_ratio(&img, [0.0, 0.0, 0.0, 4.0]), 0.0);
        assert_eq!(skin_ratio(&img, [f32::NAN, 0.0, 4.0, 4.0]), 0.0);
        let g = block_grid(&img, 2, 1);
        assert_eq!(g.len(), 2);
        assert!((g[0][2] - 156.0).abs() < 2.0 && g[1][2] < 128.0 && g[1][1] > 200.0);
        // gray image: Y=value, Cb=Cr=128, even when the grid is finer than the image
        let gray = solid(5, 3, [100, 100, 100]);
        let gi = RgbImage {
            width: 5,
            height: 3,
            data: &gray,
        };
        let grid = block_grid(&gi, 7, 5);
        assert_eq!(grid.len(), 35);
        for b in grid {
            assert!(
                (b[0] - 100.0).abs() < 1e-3
                    && (b[1] - 128.0).abs() < 1e-3
                    && (b[2] - 128.0).abs() < 1e-3
            );
        }
    }

    #[test]
    fn input_validation() {
        let short = [0u8; 10];
        let bad = RgbImage {
            width: 4,
            height: 4,
            data: &short,
        };
        let zero = RgbImage {
            width: 0,
            height: 4,
            data: &[],
        };
        let huge = RgbImage {
            width: u32::MAX,
            height: u32::MAX,
            data: &[],
        };
        for i in [&bad, &zero, &huge] {
            assert!(i.validate().is_err());
            assert!(block_grid(i, 2, 2).is_empty());
            assert_eq!(skin_ratio(i, [0.0, 0.0, 4.0, 4.0]), 0.0);
        }
        let ok = solid(2, 2, [1, 2, 3]);
        let img = RgbImage {
            width: 2,
            height: 2,
            data: &ok,
        };
        assert!(img.validate().is_ok());
        assert!(block_grid(&img, 0, 3).is_empty());
        assert!(block_grid(&img, 100_000, 100_000).is_empty());
    }
}
