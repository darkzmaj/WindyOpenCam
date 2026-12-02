// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Thumbs-up gated biometric *authorization* (not authentication).
//!
//! An authorization requires, within one session that starts when Windows
//! locks: exactly one face, verified as the enrolled owner and fresh; a
//! liveness heuristic; a clearly visible thumbs-up that is NEWLY performed
//! (a no-thumbs-up baseline must be observed first) and confirmed across
//! several frames; the hand geometrically associated with that face; no other
//! thumbs-up in view; and no camera-integrity warning. A result is single-use
//! and dies with the session.
//!
//! The thumbs-up is intentional consent, not a cryptographic factor. RGB-only
//! liveness is heuristic: a good video replay of the owner performing the
//! gesture can pass. See docs/THREAT_MODEL.md.

use serde::Serialize;

/// MediaPipe hand landmark indices.
mod lm {
    pub const WRIST: usize = 0;
    pub const THUMB_MCP: usize = 2;
    pub const THUMB_IP: usize = 3;
    pub const THUMB_TIP: usize = 4;
    pub const FINGER_MCP: [usize; 4] = [5, 9, 13, 17];
    pub const FINGER_PIP: [usize; 4] = [6, 10, 14, 18];
    pub const FINGER_TIP: [usize; 4] = [8, 12, 16, 20];
}

/// One hand: 21 landmarks in normalised image coordinates (y grows downward).
#[derive(Clone, Debug, PartialEq)]
pub struct HandObs {
    pub landmarks: [[f32; 2]; 21],
    pub score: f32,
}

/// One face as seen by the authorization pipeline (normalised coordinates).
#[derive(Clone, Debug, PartialEq)]
pub struct AuthFace {
    pub bbox: [f32; 4],
    /// Five YuNet landmarks.
    pub landmarks: [[f32; 2]; 5],
    pub score: f32,
    pub yaw: f32,
    /// Cosine similarity to the owner; `None` if not embedded this frame.
    pub similarity: Option<f32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AuthFrame {
    pub t_ms: u64,
    pub camera_ok: bool,
    /// False if the capture device is not the pinned camera or another
    /// integrity check failed upstream.
    pub device_ok: bool,
    /// Cheap fingerprint of the (downscaled) frame; repeated values indicate
    /// a frozen or injected static feed.
    pub frame_hash: u64,
    pub faces: Vec<AuthFace>,
    pub hands: Vec<HandObs>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AuthConfig {
    pub match_threshold: f32,
    pub unknown_threshold: f32,
    pub min_face_score: f32,
    /// Any face at or above this (weak) score counts as a person in view:
    /// a partly hidden second person still blocks authorization.
    pub weak_face_score: f32,
    pub min_hand_score: f32,
    /// Strict mode: hand must be attached to the face, a visible non-thumbs
    /// hand must precede the gesture, and the hand must be tracked continuously.
    /// Relaxed (default in the product): one owner face + a fresh thumbs-up
    /// anywhere in view, after a moment with no thumbs-up.
    pub strict: bool,
    /// Consecutive verified-face frames before the gesture phase starts.
    pub face_frames: u32,
    /// A no-thumbs-up baseline of at least this long must precede the gesture.
    pub baseline_ms: u64,
    /// Frames during the baseline in which the owner's hand is visibly NOT a
    /// thumbs-up (a covered thumb or a missing hand does not count).
    pub baseline_hand_frames: u32,
    /// Consecutive thumbs-up frames needed to confirm.
    pub gesture_frames: u32,
    pub min_thumbs_conf: f32,
    /// A real identity match must be at most this old during confirmation.
    pub face_fresh_ms: u64,
    /// Progress resets if a session makes no progress for this long.
    pub stall_ms: u64,
    /// Minimum mean landmark jitter (relative to the face box) over the window.
    pub min_jitter: f32,
    /// Identical consecutive frame fingerprints tolerated before an integrity failure.
    pub max_repeated_frames: u32,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            match_threshold: 0.45,
            unknown_threshold: 0.25,
            min_face_score: 0.8,
            weak_face_score: 0.35,
            min_hand_score: 0.7,
            strict: true,
            face_frames: 3,
            baseline_ms: 600,
            baseline_hand_frames: 3,
            gesture_frames: 4,
            min_thumbs_conf: 0.5,
            face_fresh_ms: 1_200,
            stall_ms: 20_000,
            min_jitter: 0.003,
            max_repeated_frames: 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// No session (Windows unlocked, or result already consumed).
    Inactive,
    WaitingForFace,
    /// A thumbs-up was already visible: lower the hand first.
    NeedRelease,
    /// Owner verified; observing the no-thumbs-up baseline.
    Baseline,
    /// Thumbs-up rising, being confirmed across frames.
    Confirming,
    Authorized,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Hold {
    None,
    NoFace,
    MultipleFaces,
    WrongIdentity,
    FaceNotFresh,
    ForeignHand,
    NoLiveness,
    CameraIntegrity,
    Stalled,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AuthStatus {
    pub phase: Phase,
    /// Why progress is currently blocked or was reset.
    pub hold: Hold,
    pub session: u64,
    /// Set exactly once per session, on the frame that authorizes.
    pub authorized: bool,
    pub gesture_frames: u32,
    pub liveness: f32,
}

/// Thumbs-up confidence 0..1 for a hand, or `None` if it is not a thumbs-up.
/// Requires the thumb extended and pointing up (within ~40° of vertical),
/// the thumb tip the highest point of the hand, and the four fingers curled.
/// Works for either hand.
pub fn thumbs_up(h: &HandObs) -> Option<f32> {
    let p = &h.landmarks;
    if p.iter().flatten().any(|v| !v.is_finite()) {
        return None;
    }
    let d = |a: [f32; 2], b: [f32; 2]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt();
    let scale = d(p[lm::WRIST], p[lm::FINGER_MCP[1]]);
    if scale < 1e-3 {
        return None;
    }
    // Thumb direction: MCP -> TIP must point up (negative y).
    let (dx, dy) = (
        p[lm::THUMB_TIP][0] - p[lm::THUMB_MCP][0],
        p[lm::THUMB_TIP][1] - p[lm::THUMB_MCP][1],
    );
    let len = (dx * dx + dy * dy).sqrt();
    if len < 0.5 * scale || dy >= 0.0 {
        return None;
    }
    let up = -dy / len; // cos of angle to vertical-up
    if up < 0.766 {
        return None; // more than ~40° off vertical
    }
    // Thumb straight-ish: IP between MCP and TIP vertically.
    if !(p[lm::THUMB_TIP][1] < p[lm::THUMB_IP][1] && p[lm::THUMB_IP][1] < p[lm::THUMB_MCP][1]) {
        return None;
    }
    // The fist sits below the raised thumb: every finger PIP below the thumb IP.
    if lm::FINGER_PIP
        .iter()
        .any(|&i| p[i][1] <= p[lm::THUMB_IP][1])
    {
        return None;
    }
    // Thumb tip clearly above every fingertip.
    let top_finger = lm::FINGER_TIP
        .iter()
        .map(|&i| p[i][1])
        .fold(f32::MAX, f32::min);
    let lead = (top_finger - p[lm::THUMB_TIP][1]) / scale;
    if lead < 0.25 {
        return None;
    }
    // Fingers curled: tip closer to the palm centre than the PIP joint.
    let palm = {
        let idx = [lm::WRIST, 5, 9, 13, 17];
        let n = idx.len() as f32;
        [
            idx.iter().map(|&i| p[i][0]).sum::<f32>() / n,
            idx.iter().map(|&i| p[i][1]).sum::<f32>() / n,
        ]
    };
    let mut curl_margin = f32::MAX;
    for k in 0..4 {
        let m =
            (d(p[lm::FINGER_PIP[k]], palm) + 0.15 * scale - d(p[lm::FINGER_TIP[k]], palm)) / scale;
        curl_margin = curl_margin.min(m);
    }
    if curl_margin <= 0.0 {
        return None;
    }
    let conf = ((up - 0.766) / 0.234).min(1.0) * 0.4
        + lead.min(1.0) * 0.3
        + curl_margin.min(0.5) / 0.5 * 0.3;
    Some(conf.clamp(0.0, 1.0))
}

/// Why a hand is NOT attributed to the person with face `f`, or `None` if it
/// plausibly belongs to them: the wrist is beside/below the face (a thumbs-up
/// held next to the cheek or chin), within reach, and the hand size matches a
/// hand at a similar distance from the camera (a hand held closer appears up
/// to ~1.8x the face height).
pub fn association_issue(h: &HandObs, f: &AuthFace) -> Option<&'static str> {
    let p = &h.landmarks;
    let [fx, fy, fw, fh] = f.bbox;
    if fw <= 0.0 || fh <= 0.0 || p.iter().flatten().any(|v| !v.is_finite()) {
        return Some("invalid geometry");
    }
    let fcx = fx + fw / 2.0;
    let wrist = p[lm::WRIST];
    let scale = ((wrist[0] - p[9][0]).powi(2) + (wrist[1] - p[9][1]).powi(2)).sqrt();
    // A thumbs-up is held sideways, which foreshortens the palm: real hands
    // measured ~0.3x face height at the same distance, so allow down to 0.18x.
    if scale < 0.18 * fh {
        return Some("hand too small for your distance (further away than your face)");
    }
    if scale > 1.8 * fh {
        return Some("hand too large (much closer to the camera than your face)");
    }
    if (wrist[0] - fcx).abs() > 1.8 * fw {
        return Some("hand too far to the side of your face");
    }
    if wrist[1] < fy {
        return Some("wrist above your face");
    }
    if wrist[1] > fy + fh + 3.0 * fh {
        return Some("hand too low");
    }
    None
}

/// Whether a hand plausibly belongs to the person with face `f`.
pub fn hand_belongs_to(h: &HandObs, f: &AuthFace) -> bool {
    association_issue(h, f).is_none()
}

fn iou(a: &[f32; 4], b: &[f32; 4]) -> f32 {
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

const JITTER_WINDOW: usize = 10;

pub struct AuthMachine {
    cfg: AuthConfig,
    session: u64,
    phase: Phase,
    face_streak: u32,
    verified_ms: Option<u64>,
    verified_box: Option<[f32; 4]>,
    baseline_since: Option<u64>,
    baseline_hand_count: u32,
    /// Wrist and palm size of the owner's hand in the previous frame (for continuity).
    last_wrist: Option<([f32; 2], f32)>,
    gesture_frames: u32,
    confirm_started_ms: Option<u64>,
    progress_ms: u64,
    last_hash: Option<u64>,
    repeats: u32,
    shapes: Vec<[f32; 10]>,
}

impl AuthMachine {
    pub fn new(cfg: AuthConfig) -> Self {
        Self {
            cfg,
            session: 0,
            phase: Phase::Inactive,
            face_streak: 0,
            verified_ms: None,
            verified_box: None,
            baseline_since: None,
            baseline_hand_count: 0,
            last_wrist: None,
            gesture_frames: 0,
            confirm_started_ms: None,
            progress_ms: 0,
            last_hash: None,
            repeats: 0,
            shapes: Vec::new(),
        }
    }

    /// Starts a fresh session (call when Windows locks). `nonce` must be
    /// unpredictable and different for every session.
    pub fn start_session(&mut self, t_ms: u64, nonce: u64) {
        self.end_session();
        self.session = nonce;
        self.phase = Phase::WaitingForFace;
        self.progress_ms = t_ms;
    }

    /// Ends the session (call when Windows unlocks or locks again); any
    /// unconsumed progress or result is discarded.
    pub fn end_session(&mut self) {
        let cfg = self.cfg.clone();
        *self = Self::new(cfg);
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    fn reset_progress(&mut self) {
        self.face_streak = 0;
        self.verified_ms = None;
        self.verified_box = None;
        self.baseline_since = None;
        self.baseline_hand_count = 0;
        self.last_wrist = None;
        self.gesture_frames = 0;
        self.confirm_started_ms = None;
        self.shapes.clear();
        if self.phase != Phase::Inactive && self.phase != Phase::Authorized {
            self.phase = Phase::WaitingForFace;
        }
    }

    fn liveness(&self) -> f32 {
        if self.shapes.len() < 4 {
            return 0.0;
        }
        let n = self.shapes.len() as f32;
        let mut total = 0.0;
        for k in 0..10 {
            let mean = self.shapes.iter().map(|s| s[k]).sum::<f32>() / n;
            total += (self
                .shapes
                .iter()
                .map(|s| (s[k] - mean).powi(2))
                .sum::<f32>()
                / n)
                .sqrt();
        }
        total / 10.0
    }

    pub fn step(&mut self, fr: &AuthFrame) -> AuthStatus {
        let t = fr.t_ms;
        let mut hold = Hold::None;
        let out = |m: &Self, hold, authorized| AuthStatus {
            phase: m.phase,
            hold,
            session: m.session,
            authorized,
            gesture_frames: m.gesture_frames,
            liveness: m.liveness(),
        };
        if matches!(self.phase, Phase::Inactive | Phase::Authorized) {
            return out(self, Hold::None, false);
        }

        // Camera integrity: device, availability, frozen/static feed.
        if self.last_hash == Some(fr.frame_hash) {
            self.repeats += 1;
        } else {
            self.repeats = 0;
        }
        self.last_hash = Some(fr.frame_hash);
        if !fr.camera_ok || !fr.device_ok || self.repeats >= self.cfg.max_repeated_frames {
            self.reset_progress();
            return out(self, Hold::CameraIntegrity, false);
        }
        if t.saturating_sub(self.progress_ms) > self.cfg.stall_ms {
            self.reset_progress();
            self.progress_ms = t;
            hold = Hold::Stalled;
        }

        let people = fr
            .faces
            .iter()
            .filter(|f| f.score >= self.cfg.weak_face_score && f.bbox.iter().all(|v| v.is_finite()))
            .count();
        let faces: Vec<&AuthFace> = fr
            .faces
            .iter()
            .filter(|f| f.score >= self.cfg.min_face_score && f.bbox.iter().all(|v| v.is_finite()))
            .collect();
        if people > 1 && !faces.is_empty() {
            self.reset_progress();
            return out(self, Hold::MultipleFaces, false);
        }
        if faces.len() != 1 {
            self.reset_progress();
            return out(
                self,
                if faces.is_empty() {
                    Hold::NoFace
                } else {
                    Hold::MultipleFaces
                },
                false,
            );
        }
        let face = faces[0];
        match face.similarity {
            Some(s) if s.is_finite() && s >= self.cfg.match_threshold => {
                self.verified_ms = Some(t);
                self.verified_box = Some(face.bbox);
            }
            Some(s) if !s.is_finite() || s < self.cfg.match_threshold => {
                // Anything below the match threshold during a session is not the owner.
                self.reset_progress();
                return out(self, Hold::WrongIdentity, false);
            }
            _ => {}
        }
        let fresh = self
            .verified_ms
            .is_some_and(|v| t.saturating_sub(v) <= self.cfg.face_fresh_ms)
            && self
                .verified_box
                .is_some_and(|b| iou(&b, &face.bbox) >= 0.3);
        if !fresh {
            self.face_streak = 0;
            self.gesture_frames = 0;
            if self.phase != Phase::WaitingForFace {
                self.reset_progress();
            }
            return out(
                self,
                if self.verified_ms.is_some() {
                    Hold::FaceNotFresh
                } else {
                    Hold::None
                },
                false,
            );
        }

        // Face shape relative to its box, for the liveness heuristic.
        let [bx, by, bw, bh] = face.bbox;
        if bw > 0.0 && bh > 0.0 {
            let mut s = [0f32; 10];
            for (i, l) in face.landmarks.iter().enumerate() {
                s[2 * i] = (l[0] - bx) / bw;
                s[2 * i + 1] = (l[1] - by) / bh;
            }
            if s.iter().all(|v| v.is_finite()) {
                self.shapes.push(s);
                if self.shapes.len() > JITTER_WINDOW {
                    self.shapes.remove(0);
                }
            }
        }

        // Every detected hand must belong to this face (a foreign hand, thumbs
        // or not, blocks progress); pick the owner's hand for the gesture.
        let mut own_thumb = false;
        let mut own_hand: Option<([f32; 2], f32, bool)> = None;
        for h in fr
            .hands
            .iter()
            .filter(|h| h.score >= self.cfg.min_hand_score)
        {
            if self.cfg.strict && !hand_belongs_to(h, face) {
                self.gesture_frames = 0;
                self.confirm_started_ms = None;
                self.baseline_hand_count = 0;
                self.baseline_since = None;
                self.last_wrist = None;
                if matches!(self.phase, Phase::Confirming | Phase::Baseline) {
                    self.phase = Phase::NeedRelease;
                }
                return out(self, Hold::ForeignHand, false);
            }
            let is_up = thumbs_up(h).is_some_and(|c| c >= self.cfg.min_thumbs_conf);
            let w = h.landmarks[lm::WRIST];
            let m = h.landmarks[lm::FINGER_MCP[1]];
            let scale = ((w[0] - m[0]).powi(2) + (w[1] - m[1]).powi(2)).sqrt();
            // Prefer a thumbs-up hand; otherwise any own hand.
            if own_hand.is_none() || is_up {
                own_hand = Some((w, scale, is_up));
            }
            own_thumb |= is_up;
        }
        // Continuity: the hand must not jump (same tracked hand from rest to thumbs-up).
        let continuous = match (own_hand, self.last_wrist) {
            (Some((w, sc, _)), Some((lw, lsc))) => {
                let d = ((w[0] - lw[0]).powi(2) + (w[1] - lw[1]).powi(2)).sqrt();
                d <= 2.0 * sc.max(lsc)
            }
            _ => false,
        };
        let prev_wrist = self.last_wrist;
        self.last_wrist = own_hand.map(|(w, sc, _)| (w, sc));

        match self.phase {
            Phase::WaitingForFace => {
                self.face_streak += 1;
                if self.face_streak >= self.cfg.face_frames {
                    self.progress_ms = t;
                    self.phase = if own_thumb {
                        Phase::NeedRelease
                    } else {
                        Phase::Baseline
                    };
                    self.baseline_since = (!own_thumb).then_some(t);
                }
            }
            Phase::NeedRelease => {
                if !own_thumb {
                    self.phase = Phase::Baseline;
                    self.baseline_since = Some(t);
                    self.progress_ms = t;
                }
            }
            Phase::Baseline => {
                let since = *self.baseline_since.get_or_insert(t);
                match own_hand {
                    Some((_, _, false)) => self.baseline_hand_count += 1,
                    Some((_, _, true)) => {
                        let ready = t.saturating_sub(since) >= self.cfg.baseline_ms
                            && (!self.cfg.strict
                                || self.baseline_hand_count >= self.cfg.baseline_hand_frames);
                        if ready && (!self.cfg.strict || (prev_wrist.is_some() && continuous)) {
                            self.phase = Phase::Confirming;
                            self.gesture_frames = 1;
                            self.confirm_started_ms = Some(t);
                            self.progress_ms = t;
                            // Liveness must come from the gesture frames: keep only this frame's sample.
                            let keep = self.shapes.len().saturating_sub(1);
                            self.shapes.drain(..keep);
                        } else {
                            // Too quick, no visible hand-down baseline, or a hand that
                            // appeared from nowhere: not a fresh, tracked transition.
                            self.phase = Phase::NeedRelease;
                            self.baseline_hand_count = 0;
                            self.baseline_since = None;
                        }
                    }
                    None => {} // hand out of view: baseline neither advances nor resets
                }
            }
            Phase::Confirming => {
                if !own_thumb || (self.cfg.strict && !continuous) {
                    self.phase = Phase::Baseline;
                    self.baseline_since = Some(t);
                    self.baseline_hand_count = 0;
                    self.gesture_frames = 0;
                    self.confirm_started_ms = None;
                } else {
                    self.gesture_frames += 1;
                    self.progress_ms = t;
                    if self.gesture_frames >= self.cfg.gesture_frames {
                        let live = self.liveness();
                        if self.shapes.len() < self.cfg.gesture_frames as usize
                            || live < self.cfg.min_jitter
                        {
                            // Restart: a new gesture is needed after a liveness failure.
                            self.phase = Phase::Baseline;
                            self.baseline_since = Some(t);
                            self.baseline_hand_count = 0;
                            self.gesture_frames = 0;
                            self.confirm_started_ms = None;
                            return out(self, Hold::NoLiveness, false);
                        }
                        // The authorizing frame itself must carry a real identity match.
                        if face
                            .similarity
                            .is_some_and(|s| s >= self.cfg.match_threshold)
                        {
                            self.phase = Phase::Authorized;
                            return out(self, Hold::None, true);
                        }
                        return out(self, Hold::FaceNotFresh, false);
                    }
                }
            }
            Phase::Inactive | Phase::Authorized => {}
        }
        out(self, hold, false)
    }
}

/// Where an authorization goes. Kept separate so native Windows Hello can
/// replace the custom RGB backend without touching the decision logic.
pub trait UnlockBackend {
    fn name(&self) -> &'static str;
    /// Whether this backend can actually unlock the workstation.
    fn can_unlock(&self) -> bool;
    fn on_authorized(&self, session: u64) -> Result<(), String>;
}

/// Custom RGB backend. Windows offers no supported way for a third party to
/// unlock a session from a face/gesture decision without a stored credential
/// (see docs/feasibility/windows-authentication.md), so this backend only
/// reports the decision.
pub struct DiagnosticRgbBackend;

impl UnlockBackend for DiagnosticRgbBackend {
    fn name(&self) -> &'static str {
        "custom-rgb (diagnostic)"
    }
    fn can_unlock(&self) -> bool {
        false
    }
    fn on_authorized(&self, _session: u64) -> Result<(), String> {
        Err(
            "authorized, but Windows unlock is not available to custom backends; unlock natively"
                .into(),
        )
    }
}

/// Native Windows Hello: Windows performs authentication and unlock itself.
/// Supported mechanisms do not let a third party add a mandatory gesture gate
/// to Hello, so with this backend the gesture is not enforced for unlock.
pub struct WindowsHelloBackend;

impl UnlockBackend for WindowsHelloBackend {
    fn name(&self) -> &'static str {
        "windows-hello (native)"
    }
    fn can_unlock(&self) -> bool {
        false // Windows unlocks by itself; nothing for us to do
    }
    fn on_authorized(&self, _session: u64) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FACE_BOX: [f32; 4] = [0.4, 0.2, 0.15, 0.2];

    /// A synthetic right/left hand at `(cx, cy)` with palm length `s`.
    fn hand(cx: f32, cy: f32, s: f32, thumb_up: bool, mirror: bool) -> HandObs {
        let m = if mirror { -1.0 } else { 1.0 };
        let mut p = [[0f32; 2]; 21];
        let at = |dx: f32, dy: f32| [cx + m * dx * s, cy + dy * s];
        p[0] = at(0.0, 0.5); // wrist below palm centre
                             // Finger MCPs in a row, curled fingers: tips folded back toward palm.
        for (k, x) in [-0.15f32, 0.0, 0.15, 0.3].iter().enumerate() {
            let mcp = 5 + 4 * k;
            p[mcp] = at(*x, -0.5);
            p[mcp + 1] = at(*x, -0.75); // PIP
            p[mcp + 2] = at(*x, -0.55); // DIP
            p[mcp + 3] = at(*x, -0.3); // TIP curled toward palm
        }
        if thumb_up {
            p[1] = at(-0.35, 0.0);
            p[2] = at(-0.4, -0.5);
            p[3] = at(-0.42, -0.95);
            p[4] = at(-0.44, -1.4);
        } else {
            // Thumb folded across the palm.
            p[1] = at(-0.3, 0.2);
            p[2] = at(-0.2, 0.0);
            p[3] = at(-0.05, -0.05);
            p[4] = at(0.1, -0.05);
        }
        HandObs {
            landmarks: p,
            score: 0.95,
        }
    }

    fn own_hand(up: bool) -> HandObs {
        hand(0.62, 0.55, 0.12, up, false)
    }

    fn face(sim: Option<f32>, t: u64) -> AuthFace {
        // Small landmark wobble to emulate a live face.
        let w = ((t / 200) % 3) as f32 * 0.004;
        AuthFace {
            bbox: FACE_BOX,
            landmarks: [
                [0.44 + w, 0.27],
                [0.51, 0.27 + w],
                [0.475, 0.31],
                [0.45, 0.35],
                [0.50 + w, 0.35],
            ],
            score: 0.95,
            yaw: 0.0,
            similarity: sim,
        }
    }

    fn frame(t: u64, faces: Vec<AuthFace>, hands: Vec<HandObs>) -> AuthFrame {
        AuthFrame {
            t_ms: t,
            camera_ok: true,
            device_ok: true,
            frame_hash: t,
            faces,
            hands,
        }
    }

    /// Owner face every frame (embedded every other frame); thumbs-up from `up_from` on.
    fn owner_sequence(m: &mut AuthMachine, to: u64, up_from: u64) -> Option<u64> {
        let mut t = 0;
        while t <= to {
            let sim = if (t / 200) % 2 == 0 { Some(0.8) } else { None };
            let hands = if t >= up_from {
                vec![own_hand(true)]
            } else {
                vec![own_hand(false)]
            };
            if m.step(&frame(t, vec![face(sim, t)], hands)).authorized {
                return Some(t);
            }
            t += 200;
        }
        None
    }

    fn machine() -> AuthMachine {
        let mut m = AuthMachine::new(AuthConfig::default());
        m.start_session(0, 0xdead_beef);
        m
    }

    #[test]
    fn sideways_thumbs_up_next_to_face_is_attached() {
        // Geometry measured from a real frame: face box ~186 px tall, palm
        // (wrist to middle knuckle) ~58 px, hand beside the face.
        let f = AuthFace {
            bbox: [0.88, 0.43, 0.25, 0.29],
            ..face(Some(0.8), 0)
        };
        let h = hand(0.68, 0.66, 0.29 * 0.31, true, false);
        assert!(thumbs_up(&h).is_some());
        assert_eq!(association_issue(&h, &f), None);
    }

    #[test]
    fn classifier_accepts_thumbs_up_either_hand_and_rejects_others() {
        assert!(thumbs_up(&hand(0.5, 0.5, 0.1, true, false)).is_some());
        assert!(thumbs_up(&hand(0.5, 0.5, 0.1, true, true)).is_some());
        assert!(thumbs_up(&hand(0.5, 0.5, 0.1, false, false)).is_none());
        // Thumbs-down (flip vertically) is rejected.
        let mut down = hand(0.5, 0.5, 0.1, true, false);
        for p in down.landmarks.iter_mut() {
            p[1] = 1.0 - p[1];
        }
        assert!(thumbs_up(&down).is_none());
        // Open hand (fingers extended above the thumb) is rejected.
        let mut open = hand(0.5, 0.5, 0.1, true, false);
        for k in 0..4 {
            open.landmarks[8 + 4 * k][1] = 0.5 - 1.4 * 0.1;
        }
        assert!(thumbs_up(&open).is_none());
        let mut nan = hand(0.5, 0.5, 0.1, true, false);
        nan.landmarks[4][0] = f32::NAN;
        assert!(thumbs_up(&nan).is_none());
    }

    #[test]
    fn owner_with_fresh_thumbs_up_authorizes_once() {
        let mut m = machine();
        let t = owner_sequence(&mut m, 10_000, 2_000).expect("authorizes");
        assert!(t >= 2_000 + 3 * 200);
        // Single use: nothing further in this session.
        assert!(
            !m.step(&frame(
                t + 200,
                vec![face(Some(0.9), t)],
                vec![own_hand(true)]
            ))
            .authorized
        );
        assert_eq!(m.phase(), Phase::Authorized);
    }

    #[test]
    fn face_without_gesture_never_authorizes() {
        let mut m = machine();
        assert_eq!(owner_sequence(&mut m, 20_000, u64::MAX), None);
    }

    #[test]
    fn gesture_without_face_never_authorizes() {
        let mut m = machine();
        for t in (0..10_000).step_by(200) {
            let s = m.step(&frame(t, vec![], vec![own_hand(t > 2_000)]));
            assert!(!s.authorized);
        }
    }

    #[test]
    fn wrong_identity_with_gesture_never_authorizes() {
        let mut m = machine();
        for t in (0..10_000).step_by(200) {
            let hands = vec![own_hand(t > 2_000)];
            assert!(
                !m.step(&frame(t, vec![face(Some(0.1), t)], hands))
                    .authorized
            );
        }
        // Ambiguous similarity (between thresholds) is not enough either.
        let mut m = machine();
        for t in (0..10_000).step_by(200) {
            assert!(
                !m.step(&frame(
                    t,
                    vec![face(Some(0.4), t)],
                    vec![own_hand(t > 2_000)]
                ))
                .authorized
            );
        }
    }

    #[test]
    fn owner_face_with_another_persons_hand_never_authorizes() {
        let mut m = machine();
        // Hand far from the owner's face (another person at the side).
        let foreign = hand(0.05, 0.6, 0.12, true, false);
        for t in (0..10_000).step_by(200) {
            let sim = if (t / 200) % 2 == 0 { Some(0.8) } else { None };
            let hands = if t > 2_000 {
                vec![foreign.clone()]
            } else {
                vec![]
            };
            assert!(!m.step(&frame(t, vec![face(sim, t)], hands)).authorized);
        }
        // Two people in view (second face) blocks everything.
        let mut m = machine();
        let other = AuthFace {
            bbox: [0.05, 0.2, 0.15, 0.2],
            ..face(None, 0)
        };
        for t in (0..10_000).step_by(200) {
            let s = m.step(&frame(
                t,
                vec![face(Some(0.8), t), other.clone()],
                vec![own_hand(t > 2_000)],
            ));
            assert!(!s.authorized);
        }
    }

    #[test]
    fn static_gesture_already_present_must_be_released_first() {
        let mut m = machine();
        // Thumbs-up held from the start: never authorizes while held.
        assert_eq!(owner_sequence(&mut m, 10_000, 0), None);
        assert_eq!(m.phase(), Phase::NeedRelease);
    }

    #[test]
    fn static_photo_is_rejected() {
        // Perfectly still landmarks (photo) + gesture appearing: no liveness.
        let mut m = machine();
        let still = AuthFace {
            landmarks: face(None, 0).landmarks,
            ..face(Some(0.8), 0)
        };
        for t in (0..10_000).step_by(200) {
            let hands = vec![own_hand(t > 2_000)];
            let s = m.step(&frame(t, vec![still.clone()], hands));
            assert!(!s.authorized);
        }
        // Frozen feed (identical frames) trips the integrity check.
        let mut m = machine();
        for t in (0..10_000).step_by(200) {
            let mut f = frame(t, vec![face(Some(0.8), t)], vec![own_hand(t > 2_000)]);
            f.frame_hash = 42;
            assert!(!m.step(&f).authorized);
        }
    }

    #[test]
    fn untrusted_camera_is_rejected() {
        let mut m = machine();
        for t in (0..10_000).step_by(200) {
            let mut f = frame(t, vec![face(Some(0.8), t)], vec![own_hand(t > 2_000)]);
            f.device_ok = false;
            assert_eq!(m.step(&f).hold, Hold::CameraIntegrity);
        }
    }

    #[test]
    fn results_do_not_survive_a_new_lock_or_unlock() {
        let mut m = machine();
        let t = owner_sequence(&mut m, 10_000, 2_000).unwrap();
        // Windows locks again: a fresh session needs a fresh gesture.
        m.start_session(t + 1_000, 0x1234);
        assert_eq!(m.phase(), Phase::WaitingForFace);
        let mut held = 0;
        for k in 0..20u64 {
            let tt = t + 1_200 + k * 200;
            if m.step(&frame(tt, vec![face(Some(0.8), tt)], vec![own_hand(true)]))
                .authorized
            {
                held += 1;
            }
        }
        assert_eq!(
            held, 0,
            "a held-over gesture must not authorize a new session"
        );
        m.end_session();
        assert_eq!(m.phase(), Phase::Inactive);
        assert!(
            !m.step(&frame(
                99_000,
                vec![face(Some(0.9), 99_000)],
                vec![own_hand(true)]
            ))
            .authorized
        );
    }

    #[test]
    fn brief_gesture_glitch_is_not_enough() {
        let mut m = machine();
        let mut t = 0;
        let mut auth = false;
        while t < 15_000 {
            // Thumbs-up flickers for one frame every second.
            let up = t > 2_000 && (t / 200) % 5 == 0;
            let sim = if (t / 200) % 2 == 0 { Some(0.8) } else { None };
            auth |= m
                .step(&frame(t, vec![face(sim, t)], vec![own_hand(up)]))
                .authorized;
            t += 200;
        }
        assert!(!auth);
    }

    #[test]
    fn diagnostic_backend_never_claims_to_unlock() {
        assert!(!DiagnosticRgbBackend.can_unlock());
        assert!(DiagnosticRgbBackend.on_authorized(1).is_err());
    }

    // --- Regression tests for the security review (H1-H3, L3, weak second face) ---

    #[test]
    fn covered_thumb_or_missing_hand_is_not_a_baseline() {
        // H1: no hand visible during the "baseline", then a thumbs-up.
        let mut m = machine();
        for t in (0..10_000).step_by(100) {
            let hands = if t >= 1_000 {
                vec![own_hand(true)]
            } else {
                vec![]
            };
            let sim = Some(0.8);
            assert!(
                !m.step(&frame(t, vec![face(sim, t)], hands)).authorized,
                "t={t}"
            );
        }
    }

    #[test]
    fn accomplice_hand_beside_owner_is_rejected() {
        // H2: thumbs-up hand ~2 face widths to the side.
        let mut m = machine();
        let acc_up = hand(0.15, 0.6, 0.12, true, false);
        let acc_down = hand(0.15, 0.6, 0.12, false, false);
        for t in (0..10_000).step_by(100) {
            let hands = if t >= 1_000 {
                vec![acc_up.clone()]
            } else {
                vec![acc_down.clone()]
            };
            assert!(
                !m.step(&frame(t, vec![face(Some(0.8), t)], hands))
                    .authorized
            );
        }
        // Any foreign hand, even not a thumbs-up, blocks the owner's gesture.
        let mut m = machine();
        let mut auth = false;
        for t in (0..10_000).step_by(200) {
            let mut hands = vec![own_hand(t > 2_000), acc_down.clone()];
            hands.rotate_left((t / 200 % 2) as usize);
            auth |= m
                .step(&frame(t, vec![face(Some(0.8), t)], hands))
                .authorized;
        }
        assert!(!auth);
    }

    #[test]
    fn frozen_face_during_gesture_fails_liveness() {
        // H3: lively face during baseline, perfectly still during the gesture.
        let mut m = machine();
        let still = face(Some(0.8), 0).landmarks;
        for t in (0..10_000).step_by(200) {
            let up = t >= 2_000;
            let mut f = face(Some(0.8), t);
            if up {
                f.landmarks = still;
            }
            assert!(
                !m.step(&frame(t, vec![f], vec![own_hand(up)])).authorized,
                "t={t}"
            );
        }
    }

    #[test]
    fn partly_visible_second_person_blocks() {
        let mut m = machine();
        let weak = AuthFace {
            bbox: [0.05, 0.2, 0.15, 0.2],
            score: 0.5,
            ..face(None, 0)
        };
        let mut auth = false;
        for t in (0..10_000).step_by(200) {
            let sim = if (t / 200) % 2 == 0 { Some(0.8) } else { None };
            auth |= m
                .step(&frame(
                    t,
                    vec![face(sim, t), weak.clone()],
                    vec![own_hand(t > 2_000)],
                ))
                .authorized;
        }
        assert!(!auth);
    }

    #[test]
    fn hand_appearing_from_nowhere_is_not_a_transition() {
        // Baseline hand rests far left of the chin; the thumbs-up appears far right.
        let mut m = machine();
        let rest = hand(0.42, 0.75, 0.12, false, false);
        let up_far = hand(0.66, 0.45, 0.12, true, false);
        let mut auth = false;
        for t in (0..10_000).step_by(200) {
            let sim = if (t / 200) % 2 == 0 { Some(0.8) } else { None };
            let hands = if t > 2_000 && t < 2_500 {
                vec![up_far.clone()]
            } else if t <= 2_000 {
                vec![rest.clone()]
            } else {
                vec![]
            };
            auth |= m.step(&frame(t, vec![face(sim, t)], hands)).authorized;
        }
        assert!(!auth);
    }

    // --- Relaxed (product default) mode ---

    fn relaxed() -> AuthMachine {
        let mut m = AuthMachine::new(AuthConfig {
            strict: false,
            ..AuthConfig::default()
        });
        m.start_session(0, 7);
        m
    }

    #[test]
    fn relaxed_thumbs_up_anywhere_after_no_hand_authorizes() {
        let mut m = relaxed();
        let far_up = hand(0.15, 0.6, 0.12, true, false); // not next to the face
        let mut hit = None;
        for t in (0..10_000).step_by(200) {
            let sim = if (t / 200) % 2 == 0 { Some(0.8) } else { None };
            let hands = if t >= 2_000 {
                vec![far_up.clone()]
            } else {
                vec![]
            };
            if m.step(&frame(t, vec![face(sim, t)], hands)).authorized {
                hit = Some(t);
                break;
            }
        }
        assert!(hit.is_some());
    }

    #[test]
    fn relaxed_still_needs_fresh_gesture_owner_face_and_single_person() {
        // Thumbs-up held from the start: never.
        let mut m = relaxed();
        for t in (0..10_000).step_by(200) {
            assert!(
                !m.step(&frame(t, vec![face(Some(0.8), t)], vec![own_hand(true)]))
                    .authorized
            );
        }
        // Wrong face: never.
        let mut m = relaxed();
        for t in (0..10_000).step_by(200) {
            assert!(
                !m.step(&frame(
                    t,
                    vec![face(Some(0.1), t)],
                    vec![own_hand(t > 2_000)]
                ))
                .authorized
            );
        }
        // Second face visible: never.
        let mut m = relaxed();
        let other = AuthFace {
            bbox: [0.05, 0.2, 0.15, 0.2],
            score: 0.5,
            ..face(None, 0)
        };
        for t in (0..10_000).step_by(200) {
            let s = m.step(&frame(
                t,
                vec![face(Some(0.8), t), other.clone()],
                vec![own_hand(t > 2_000)],
            ));
            assert!(!s.authorized);
        }
    }
}
