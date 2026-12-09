// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Frame → Observation → Assessment. Frames are borrowed, never stored.

use anyhow::{Context, Result};
use std::path::Path;
use woc_core::auth::{AuthConfig, AuthFace, AuthFrame, HandObs};
use woc_core::calibration::Calibration;
use woc_core::config::Config;
use woc_core::identity::best_similarity;
use woc_core::presence::{Assessment, FaceObs, Observation, PresenceMonitor};
use woc_core::secrets::ServiceSecrets;
use woc_vision::hand::{Hand, HandDetector};
use woc_vision::person::{Person, PersonDetector};
use woc_vision::segment::Segmenter;
use woc_vision::{block_grid, estimate_pose, skin_ratio, Detector, Face, Recognizer, RgbImage};

pub const DETECT_W: u32 = 320;
pub const DETECT_H: u32 = 240;
/// Minimum interval between embeddings (per frame), to bound CPU.
const EMBED_INTERVAL_MS: u64 = 500;
const MAX_FACES: usize = 3;
/// Detector threshold for weak (rear-evidence) responses; confident faces use min_face_score.
const WEAK_SCORE: f32 = 0.05;
/// Person detector threshold. Low on purpose: a doubtful person counts as
/// someone being there, so the error is a late lock, never a wrong one.
const PERSON_SCORE: f32 = 0.2;
/// Chair rule (leave-only mode). The chair is where the face was seen while
/// seated (`seat_x`, the face centre). Without a face, someone is at the chair
/// if people cover at least SEG_MIN of the strip seat_x +- SEAT_HALF, or a
/// person box with score >= PERSON_STRONG spans seat_x. A person beside the
/// desk or a weak person-like shape (an empty chair) does not count.
const SEAT_HALF: f32 = 0.15;
const SEG_MIN: f32 = 0.15;
const PERSON_STRONG: f32 = 0.5;
/// Smoothing of the seated face position/size per frame with a face.
const SEAT_EMA: f32 = 0.05;
/// Standing up: the face was last seen touching the top edge (top <= TOP_EDGE)
/// or at least RISE above the seated face centre, and not bigger than
/// STAND_MAX_GROW times the seated face height (leaning towards the camera
/// makes it bigger).
const TOP_EDGE: f32 = 0.03;
const RISE: f32 = 0.2;
const STAND_MAX_GROW: f32 = 1.2;

/// Chair-rule decision for a frame without a face: Some(true) someone at the
/// chair, Some(false) nobody, None when no detector ran (never lock).
fn at_chair(seat_x: Option<f32>, hits: Option<Vec<Person>>, seg: Option<f32>) -> Option<bool> {
    if hits.is_none() && seg.is_none() {
        return None;
    }
    let person = hits.unwrap_or_default().iter().any(|p| match seat_x {
        // Chair not learned yet: any person counts (old behaviour, no false locks).
        None => p.score >= PERSON_SCORE,
        Some(x) => p.score >= PERSON_STRONG && p.bbox[0] <= x && x <= p.bbox[0] + p.bbox[2],
    });
    Some(person || seg.is_some_and(|f| f >= SEG_MIN))
}

/// Did the face leave upwards (standing up)? `last` is the last face box,
/// `seat` the smoothed seated face centre y and height.
fn stood_up(last: [f32; 4], seat: Option<(f32, f32)>) -> bool {
    let Some((y, h)) = seat else { return false };
    let cy = last[1] + last[3] / 2.0;
    // The top-edge case still needs a rise, so a face that sits near the top
    // anyway (a missed frame) is not mistaken for standing up.
    last[3] <= h * STAND_MAX_GROW && ((last[1] <= TOP_EDGE && cy <= y - 0.05) || cy <= y - RISE)
}

pub struct Pipeline {
    det: Detector,
    rec: Recognizer,
    /// Hand landmarks; loaded only if the model files are present.
    hand: Option<HandDetector>,
    templates: Vec<Vec<f32>>,
    cal: Option<Calibration>,
    pub monitor: PresenceMonitor,
    last_head: Option<[f32; 4]>,
    /// |yaw| of the last confident face (exit angle when it disappears).
    last_yaw: Option<f32>,
    last_embed_ms: Option<u64>,
    auth_verified: Option<(u64, [f32; 4])>,
    /// Seat grid of the current frame, and of the last frame with the owner visible.
    last_grid: Vec<[f32; 3]>,
    present_grid: Option<Vec<[f32; 3]>>,
    /// Leave-only mode: "is anybody in view" when no face is found (side,
    /// back, bent over). Without the model, leave-only never locks.
    person: Option<PersonDetector>,
    /// Top person detections of the last frame the detector ran on (logs);
    /// None when it did not run.
    pub person_hits: Option<Vec<Person>>,
    segmenter: Option<Segmenter>,
    /// Human share of the chair strip in the last frame segmented (logs).
    pub human_frac: Option<f32>,
    /// Learned chair position: smoothed face centre x (normalised).
    pub seat_x: Option<f32>,
    /// Smoothed seated face centre y and height (normalised).
    seat_y: Option<(f32, f32)>,
    /// Last face box seen (normalised x, y, w, h).
    last_face: Option<[f32; 4]>,
    /// The face left upwards (stood up); cleared by the next face.
    pub stood_up: bool,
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
        let hand = HandDetector::load(
            &models.join("palm_detection_mediapipe_2023feb.onnx"),
            &models.join("handpose_estimation_mediapipe_2023feb.onnx"),
        )
        .ok();
        let person =
            PersonDetector::load(&models.join("object_detection_nanodet_2022nov.onnx")).ok();
        let segmenter =
            Segmenter::load(&models.join("human_segmentation_pphumanseg_2023mar.onnx")).ok();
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
            hand,
            templates,
            cal,
            monitor,
            last_head: None,
            last_yaw: None,
            last_grid: Vec::new(),
            present_grid: None,
            person,
            person_hits: None,
            segmenter,
            human_frac: None,
            seat_x: None,
            seat_y: None,
            last_face: None,
            stood_up: false,
            last_embed_ms: None,
            auth_verified: None,
        })
    }

    pub fn has_hand_model(&self) -> bool {
        self.hand.is_some()
    }

    /// Authorization thresholds derived from the current config.
    pub fn auth_config(&self) -> AuthConfig {
        let r = &self.monitor.config().recognition;
        AuthConfig {
            match_threshold: r.match_threshold,
            unknown_threshold: r.unknown_threshold,
            min_face_score: r.min_face_score,
            strict: self.monitor.config().authorization.strict,
            ..AuthConfig::default()
        }
    }

    /// One frame for the thumbs-up authorization pipeline (used only while
    /// Windows is locked). Every frontal face is embedded; hand landmarks run
    /// only when exactly one face is visible and it matches the owner, so
    /// gesture inference is never active for strangers or empty scenes.
    pub fn auth_frame(
        &mut self,
        rgb: &[u8],
        w: u32,
        h: u32,
        t_ms: u64,
        device_ok: bool,
    ) -> Result<(AuthFrame, Vec<Hand>)> {
        let r = self.monitor.config().recognition.clone();
        let img = RgbImage {
            width: w,
            height: h,
            data: rgb,
        };
        // Weak threshold so a partly hidden second person is still counted.
        let weak = AuthConfig::default().weak_face_score;
        let mut faces = self.det.detect(&img, weak.min(r.min_face_score))?;
        faces.sort_by(|a, b| b.score.total_cmp(&a.score));
        faces.truncate(3);
        let (fw, fh) = (w as f32, h as f32);
        let mut afaces = Vec::with_capacity(faces.len());
        for f in &faces {
            let yaw = estimate_pose(f).yaw;
            let similarity = if f.score >= r.min_face_score
                && !self.templates.is_empty()
                && yaw.abs() <= r.frontal_max_yaw
            {
                self.rec
                    .embed(&img, f)
                    .ok()
                    .and_then(|e| best_similarity(&e, &self.templates))
            } else {
                None
            };
            afaces.push(AuthFace {
                bbox: [
                    f.bbox[0] / fw,
                    f.bbox[1] / fh,
                    f.bbox[2] / fw,
                    f.bbox[3] / fh,
                ],
                landmarks: f.landmarks.map(|p| [p[0] / fw, p[1] / fh]),
                score: f.score,
                yaw,
                similarity,
            });
        }
        // Hands only for a frame that matched the owner, or the same box carried
        // over from a match moments ago (never for strangers or empty scenes).
        let single = afaces.len() == 1 && afaces[0].score >= r.min_face_score;
        let matched_now = single && afaces[0].similarity.is_some_and(|s| s >= r.match_threshold);
        let carried = single
            && afaces[0].similarity.is_none()
            && self.auth_verified.is_some_and(|(v, b)| {
                t_ms.saturating_sub(v) <= 1_500 && box_iou(&b, &afaces[0].bbox) >= 0.5
            });
        if matched_now {
            self.auth_verified = Some((t_ms, afaces[0].bbox));
        }
        let owner_recent = matched_now || carried;
        let hands = match (&self.hand, owner_recent) {
            (Some(hd), true) => hd.detect(&img, None, 3, 0.8)?,
            _ => Vec::new(),
        };
        let ahands = hands
            .iter()
            .map(|hd| HandObs {
                landmarks: hd.landmarks.map(|p| [p[0] / fw, p[1] / fh]),
                score: hd.score,
            })
            .collect();
        let frame = AuthFrame {
            t_ms,
            camera_ok: true,
            device_ok,
            frame_hash: frame_hash(rgb),
            faces: afaces,
            hands: ahands,
        };
        Ok((frame, hands))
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
    /// Chair rule for a frame without a face: Some(0.0) someone at the chair,
    /// Some(1.0) nobody, None when no detector ran.
    fn chair(&mut self, img: &RgbImage) -> Option<f32> {
        let hits = self.person.as_ref().and_then(|d| {
            let mut hits = d.detect(img, PERSON_SCORE).ok()?;
            hits.truncate(3);
            self.person_hits = Some(hits.clone());
            Some(hits)
        });
        let (x0, x1) = self
            .seat_x
            .map_or((0.0, 1.0), |x| (x - SEAT_HALF, x + SEAT_HALF));
        let seg = self.segmenter.as_ref().and_then(|s| {
            let f = s.human_fraction(img, x0, x1).ok()?;
            self.human_frac = Some(f);
            Some(f)
        });
        at_chair(self.seat_x, hits, seg).map(|here| if here { 0.0 } else { 1.0 })
    }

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
        // Weaker faces (looking down, partly hidden) still count as presence.
        let presence_score = cfg
            .presence
            .presence_face_score
            .min(cfg.recognition.min_face_score);
        let (faces, rear_feats) = match self.frame_features(&img, presence_score) {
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
            let similarity = if in_seat
                && embed_due
                && f.score >= cfg.recognition.min_face_score
                && pose.yaw.abs() <= cfg.recognition.frontal_max_yaw
            {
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
        let (body_presence, seat_change) = if cfg.presence.leave_only {
            // Leave-only mode (chair rule): a face means someone is there.
            // If the face left upwards, the owner stood up: nobody at the chair
            // even if still in view. Otherwise ask the person detector and the
            // segmenter about the chair strip (see at_chair). The presence
            // monitor reads seat_change >= gone_change as "nobody".
            self.person_hits = None;
            self.human_frac = None;
            let nobody = if let Some(f) = obs_faces
                .iter()
                .max_by(|a, b| (a.bbox[2] * a.bbox[3]).total_cmp(&(b.bbox[2] * b.bbox[3])))
            {
                let b = f.bbox;
                if b.iter().all(|v| v.is_finite()) {
                    let ema = |s: f32, v: f32| s + SEAT_EMA * (v - s);
                    let (cx, cy) = (b[0] + b[2] / 2.0, b[1] + b[3] / 2.0);
                    self.seat_x = Some(self.seat_x.map_or(cx, |s| ema(s, cx)));
                    self.seat_y = Some(
                        self.seat_y
                            .map_or((cy, b[3]), |(y, h)| (ema(y, cy), ema(h, b[3]))),
                    );
                    self.last_face = Some(b);
                }
                self.stood_up = false;
                Some(0.0)
            } else if let Some(b) = self.last_face.take() {
                // First frame without a face: did it leave upwards?
                self.stood_up = stood_up(b, self.seat_y);
                if self.stood_up {
                    Some(1.0)
                } else {
                    self.chair(&img)
                }
            } else if self.stood_up {
                Some(1.0)
            } else {
                self.chair(&img)
            };
            (1.0, nobody)
        } else {
            match &self.cal {
                Some(c) => {
                    self.last_grid = block_grid(&img, c.grid_cols, c.grid_rows);
                    let change = self
                        .present_grid
                        .as_ref()
                        .map(|r| c.seat_diff(&self.last_grid, r));
                    (c.body_presence(&self.last_grid), change)
                }
                None => (1.0, None),
            }
        };
        (
            Observation {
                t_ms,
                camera_ok: true,
                faces: obs_faces,
                body_presence,
                rear_evidence,
                seat_change,
            },
            details,
        )
    }

    pub fn step(&mut self, o: &Observation) -> Assessment {
        let a = self.monitor.step(o);
        // Reference for "the seat still looks occupied": the owner, or in
        // leave-only mode anyone whose face is visible.
        let someone =
            a.owner_visible || (self.monitor.config().presence.leave_only && !o.faces.is_empty());
        if someone && !self.last_grid.is_empty() {
            self.present_grid = Some(self.last_grid.clone());
        }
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

/// FNV-1a over a sparse sample of the frame: identical values across frames
/// indicate a frozen or static injected feed (sensor noise changes it).
pub fn frame_hash(rgb: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in rgb.iter().step_by(997) {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn box_iou(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    let iw = ((a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0])).max(0.0);
    let ih = ((a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1])).max(0.0);
    let inter = iw * ih;
    let uni = a[2] * a[3] + b[2] * b[3] - inter;
    if uni > 0.0 {
        inter / uni
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(score: f32, bbox: [f32; 4]) -> Person {
        Person { bbox, score }
    }

    #[test]
    fn chair_rule_on_recorded_boxes() {
        let seat = Some(0.5);
        // Standing beside the desk (recorded 2026-12-09): strong box off to the
        // right, weak shapes over the chair, no human pixels at the chair.
        let standing = vec![
            p(0.72, [0.65, 0.31, 0.35, 0.68]),
            p(0.30, [0.25, 0.01, 0.74, 0.96]),
        ];
        assert_eq!(at_chair(seat, Some(standing.clone()), Some(0.02)), Some(false));
        assert_eq!(at_chair(seat, Some(standing), None), Some(false));
        // Seated, bent over: strong box over the chair, or human pixels there.
        let bent = vec![p(0.52, [0.18, 0.36, 0.72, 0.63])];
        assert_eq!(at_chair(seat, Some(bent), Some(0.0)), Some(true));
        let weak_bent = vec![p(0.26, [0.02, 0.04, 0.74, 0.96])];
        assert_eq!(at_chair(seat, Some(weak_bent), Some(0.40)), Some(true));
        // Chair not learned yet: any person counts (never a false lock).
        let weak = vec![p(0.25, [0.69, 0.01, 0.31, 0.80])];
        assert_eq!(at_chair(None, Some(weak), Some(0.0)), Some(true));
        // No detector ran: unknown, never counts as nobody.
        assert_eq!(at_chair(seat, None, None), None);
        assert_eq!(at_chair(seat, Some(vec![]), Some(0.0)), Some(false));
    }
}

#[cfg(test)]
mod stand_tests {
    use super::*;

    #[test]
    fn standing_up_vs_bending_and_leaning() {
        let seat = Some((0.40, 0.25)); // seated face centre y, height
        // Rose out of the top edge, same size: stood up.
        assert!(stood_up([0.6, 0.0, 0.15, 0.22], seat));
        // Rose well above the seated position: stood up.
        assert!(stood_up([0.6, 0.05, 0.15, 0.2], seat));
        // Bent down / looked down: face lower.
        assert!(!stood_up([0.6, 0.5, 0.15, 0.25], seat));
        // Turned the head at the usual height.
        assert!(!stood_up([0.6, 0.28, 0.1, 0.24], seat));
        // Leaned in towards the camera: bigger face, even at the top edge.
        assert!(!stood_up([0.5, 0.0, 0.3, 0.4], seat));
        // Face normally near the top: a missed frame there is not standing up.
        assert!(!stood_up([0.6, 0.0, 0.15, 0.22], Some((0.12, 0.25))));
        // Seated position not learned yet: never.
        assert!(!stood_up([0.6, 0.0, 0.15, 0.22], None));
    }
}
