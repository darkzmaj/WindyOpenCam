// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Frame → Observation → Assessment. Frames are borrowed, never stored.

use anyhow::{Context, Result};
use std::path::Path;
use woc_core::calibration::Calibration;
use woc_core::config::Config;
use woc_core::identity::best_similarity;
use woc_core::presence::{Assessment, FaceObs, Observation, PresenceMonitor};
use woc_core::secrets::ServiceSecrets;
use woc_vision::{block_grid, estimate_pose, skin_ratio, Detector, Face, Recognizer, RgbImage};

pub const DETECT_W: u32 = 320;
pub const DETECT_H: u32 = 240;
/// Minimum interval between embeddings (per frame), to bound CPU.
const EMBED_INTERVAL_MS: u64 = 500;
const MAX_FACES: usize = 3;
/// Detector threshold for weak (rear-evidence) responses; confident faces use min_face_score.
const WEAK_SCORE: f32 = 0.05;

pub struct Pipeline {
    det: Detector,
    rec: Recognizer,
    templates: Vec<Vec<f32>>,
    cal: Option<Calibration>,
    pub monitor: PresenceMonitor,
    last_head: Option<[f32; 4]>,
    /// |yaw| of the last confident face (exit angle when it disappears).
    last_yaw: Option<f32>,
    last_embed_ms: Option<u64>,
}

/// Extra per-frame details for diagnostics (no image data).
#[derive(Debug, Clone, Default)]
pub struct FaceDetail {
    /// Normalised (0..1) box x, y, w, h.
    pub bbox: [f32; 4],
    /// Normalised YuNet landmarks: right eye, left eye, nose, right/left mouth corner.
    pub landmarks: [[f32; 2]; 5],
    /// Whether the face centre lies in the calibrated seat region.
    pub in_seat: bool,
    pub yaw: f32,
    pub pitch: f32,
    pub score: f32,
    pub similarity: Option<f32>,
}

impl Pipeline {
    pub fn load(models: &Path, cfg: Config, secrets: Option<&ServiceSecrets>) -> Result<Self> {
        let det = Detector::load(
            &models.join("face_detection_yunet_2023mar.onnx"),
            DETECT_W,
            DETECT_H,
        )
        .context("load YuNet")?;
        let rec = Recognizer::load(&models.join("face_recognition_sface_2021dec.onnx"))
            .context("load SFace")?;
        let templates = secrets
            .map(|s| s.owner_templates.clone())
            .unwrap_or_default();
        let cal = secrets
            .filter(|s| !s.calibration_json.is_empty())
            .and_then(|s| serde_json::from_str::<Calibration>(&s.calibration_json).ok())
            .filter(|c| c.validate().is_ok());
        let mut monitor = PresenceMonitor::new(cfg);
        monitor.set_enrolled(!templates.is_empty());
        Ok(Self {
            det,
            rec,
            templates,
            cal,
            monitor,
            last_head: None,
            last_yaw: None,
            last_embed_ms: None,
        })
    }

    pub fn is_calibrated(&self) -> bool {
        self.cal.is_some()
    }
    pub fn has_templates(&self) -> bool {
        !self.templates.is_empty()
    }
    pub fn detector(&self) -> &Detector {
        &self.det
    }
    pub fn recognizer(&self) -> &Recognizer {
        &self.rec
    }

    /// Detects faces and, when none is confident, measures the rear-facing
    /// signals `[skin, weak_face, exit_yaw]` (lower = more rear-like).
    /// Tracks the last head box and exit angle across frames.
    pub fn frame_features(
        &mut self,
        img: &RgbImage,
        min_score: f32,
    ) -> Result<(Vec<Face>, Option<[f32; 3]>)> {
        let all = self.det.detect(img, WEAK_SCORE.min(min_score))?;
        let (mut strong, weak): (Vec<Face>, Vec<Face>) =
            all.into_iter().partition(|f| f.score >= min_score);
        strong.sort_by(|a, b| b.score.total_cmp(&a.score));
        strong.truncate(MAX_FACES);
        let (fw, fh) = (img.width as f32, img.height as f32);
        if let Some(f) = strong
            .iter()
            .max_by(|a, b| (a.bbox[2] * a.bbox[3]).total_cmp(&(b.bbox[2] * b.bbox[3])))
        {
            self.last_head = Some([
                f.bbox[0] / fw,
                f.bbox[1] / fh,
                f.bbox[2] / fw,
                f.bbox[3] / fh,
            ]);
            self.last_yaw = Some(estimate_pose(f).yaw.abs());
            return Ok((strong, None));
        }
        let Some(b) = self.last_head else {
            return Ok((strong, None));
        };
        let skin = skin_ratio(img, [b[0] * fw, b[1] * fh, b[2] * fw, b[3] * fh]);
        // Weak responses whose centre lies within 1.5 head-widths of the last head.
        let (hx, hy) = (b[0] + b[2] / 2.0, b[1] + b[3] / 2.0);
        let weak_face = weak
            .iter()
            .filter(|f| {
                let (cx, cy) = (
                    (f.bbox[0] + f.bbox[2] / 2.0) / fw,
                    (f.bbox[1] + f.bbox[3] / 2.0) / fh,
                );
                (cx - hx).abs() <= 1.5 * b[2] && (cy - hy).abs() <= 1.5 * b[3]
            })
            .map(|f| f.score)
            .fold(0.0f32, f32::max);
        let exit_yaw = 1.0 - (self.last_yaw.unwrap_or(0.0) / 90.0).clamp(0.0, 1.0);
        Ok((strong, Some([skin, weak_face, exit_yaw])))
    }

    /// Analyses one frame (packed RGB8). `camera_ok=false` frames carry no data.
    pub fn observe(
        &mut self,
        rgb: &[u8],
        w: u32,
        h: u32,
        t_ms: u64,
    ) -> (Observation, Vec<FaceDetail>) {
        let cfg = self.monitor.config().clone();
        let img = RgbImage {
            width: w,
            height: h,
            data: rgb,
        };
        let (faces, rear_feats) = match self.frame_features(&img, cfg.recognition.min_face_score) {
            Ok(f) => f,
            Err(_) => {
                return (
                    Observation {
                        t_ms,
                        camera_ok: false,
                        ..Default::default()
                    },
                    vec![],
                )
            }
        };
        let embed_due = !self.templates.is_empty()
            && self
                .last_embed_ms
                .is_none_or(|l| t_ms.saturating_sub(l) >= EMBED_INTERVAL_MS);
        let (fw, fh) = (w as f32, h as f32);
        let mut obs_faces = Vec::with_capacity(faces.len());
        let mut details = Vec::with_capacity(faces.len());
        let mut embedded = false;
        for f in &faces {
            let pose = estimate_pose(f);
            // Faces outside the calibrated seat region still count as presence
            // (they block rear/absent decisions) but can never be the owner:
            // a photo on the desk or someone across the room is not "you".
            let in_seat = self.cal.as_ref().is_none_or(|c| {
                let r = c.seat_roi;
                let (cx, cy) = (
                    (f.bbox[0] + f.bbox[2] / 2.0) / w as f32,
                    (f.bbox[1] + f.bbox[3] / 2.0) / h as f32,
                );
                cx >= r[0] && cx <= r[0] + r[2] && cy >= r[1] && cy <= r[1] + r[3]
            });
            let similarity =
                if in_seat && embed_due && pose.yaw.abs() <= cfg.recognition.frontal_max_yaw {
                    embedded = true;
                    self.rec
                        .embed(&img, f)
                        .ok()
                        .and_then(|e| best_similarity(&e, &self.templates))
                } else {
                    None
                };
            let b = [
                f.bbox[0] / fw,
                f.bbox[1] / fh,
                f.bbox[2] / fw,
                f.bbox[3] / fh,
            ];
            obs_faces.push(FaceObs {
                bbox: b,
                score: f.score,
                yaw: pose.yaw,
                similarity,
            });
            details.push(FaceDetail {
                bbox: b,
                landmarks: f.landmarks.map(|p| [p[0] / fw, p[1] / fh]),
                in_seat,
                yaw: pose.yaw,
                pitch: pose.pitch,
                score: f.score,
                similarity,
            });
        }
        if embedded {
            self.last_embed_ms = Some(t_ms);
        }
        // Rear-facing uses only the signal calibration found to separate;
        // without one, rear detection is off (uncertainty timeout applies).
        let rear_evidence = match (&self.cal, rear_feats) {
            (
                Some(Calibration {
                    rear_feature: Some(f),
                    ..
                }),
                Some(v),
            ) => Some(v[f.index()]),
            _ => None,
        };
        // Without calibration the empty-seat model is unknown: report present
        // (absence detection disabled) rather than risk false locks.
        let body_presence = match &self.cal {
            Some(c) => c.body_presence(&block_grid(&img, c.grid_cols, c.grid_rows)),
            None => 1.0,
        };
        (
            Observation {
                t_ms,
                camera_ok: true,
                faces: obs_faces,
                body_presence,
                rear_evidence,
            },
            details,
        )
    }

    pub fn step(&mut self, o: &Observation) -> Assessment {
        let a = self.monitor.step(o);
        if o.faces.is_empty() && !a.body_present {
            self.last_head = None;
            self.last_yaw = None;
        }
        a
    }

    pub fn camera_lost(&mut self, t_ms: u64) -> Assessment {
        self.monitor.step(&Observation {
            t_ms,
            camera_ok: false,
            ..Default::default()
        })
    }
}
