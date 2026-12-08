// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Presence / head-orientation state machine.
//!
//! Design rule: losing the face is NOT a lock condition by itself. Locking
//! requires positive, time-confirmed evidence of one of:
//! - an empty seat (body-presence below the calibrated hysteresis band),
//! - a rear-facing head (body present, no face, head region shows almost no skin),
//! - a confidently unknown frontal face with the owner not visible,
//! - the camera being unavailable (if the fail-safe policy says so),
//! - prolonged uncertainty (bounded timeout),
//! - a native unlock not followed by owner recognition (optional).
//!
//! Any detected face (any yaw, partial, unverified) counts as presence, so
//! looking at other monitors, the keyboard or a phone never locks.

use crate::config::{CameraFailPolicy, Config};
use serde::Serialize;

/// One detected face, in normalised image coordinates (0..1).
#[derive(Clone, Debug, PartialEq)]
pub struct FaceObs {
    pub bbox: [f32; 4],
    pub score: f32,
    pub yaw: f32,
    /// Cosine similarity to the enrolled owner; `None` if not evaluated
    /// (non-frontal, no enrollment, or skipped for performance).
    pub similarity: Option<f32>,
}

/// Everything the vision pipeline measured for one analysed frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Observation {
    pub t_ms: u64,
    pub camera_ok: bool,
    pub faces: Vec<FaceObs>,
    /// 0..1 fraction of the seat region that differs from the empty-seat model.
    pub body_presence: f32,
    /// Skin fraction in the last known head region; `None` if unknown.
    pub rear_evidence: Option<f32>,
    /// 0..1 fraction of the seat region that differs from the last frame in
    /// which the owner was visible; `None` without such a frame.
    pub seat_change: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    RearFacing,
    Absent,
    CameraUnavailable,
    Intruder,
    ProlongedUncertainty,
    UnverifiedUnlock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Owner recognised or tracked.
    Present,
    /// A face is visible but not (yet) verified as the owner.
    FaceUnverified,
    /// Body present, no face, not rear-facing: looking away / occluded.
    LookingAway,
    RearCandidate,
    AbsentCandidate,
    IntruderCandidate,
    CameraLost,
    Locked,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Assessment {
    pub state: State,
    /// Edge-triggered: set once when a lock condition is confirmed.
    pub lock: Option<Reason>,
    pub owner_visible: bool,
    pub body_present: bool,
    /// Milliseconds the current candidate condition has been held.
    pub held_ms: u64,
}

fn iou(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    let (ax2, ay2, bx2, by2) = (a[0] + a[2], a[1] + a[3], b[0] + b[2], b[1] + b[3]);
    let iw = (ax2.min(bx2) - a[0].max(b[0])).max(0.0);
    let ih = (ay2.min(by2) - a[1].max(b[1])).max(0.0);
    let inter = iw * ih;
    let uni = a[2] * a[3] + b[2] * b[3] - inter;
    if uni > 0.0 {
        inter / uni
    } else {
        0.0
    }
}

pub struct PresenceMonitor {
    cfg: Config,
    /// Last owner face box; valid only while `track_last_ms` is recent.
    owner_box: Option<[f32; 4]>,
    /// Last time the owner was verified or continuously tracked.
    track_last_ms: Option<u64>,
    /// Last real identity match; tracking is only allowed for a bounded time after it.
    verified_ms: Option<u64>,
    enrolled: bool,
    body_present: bool,
    cam_fail_since: Option<u64>,
    absent_since: Option<u64>,
    rear_since: Option<u64>,
    intruder_since: Option<u64>,
    intruder_evals: u32,
    /// Start of the current stretch with no face visible at all (leave-only mode).
    no_face_since: Option<u64>,
    /// Start of the current stretch without a verified/tracked owner while
    /// someone is present (no face, or, when enrolled, unverified faces).
    unverified_since: Option<u64>,
    verify_deadline: Option<u64>,
    relocks: u32,
    latched: bool,
    locked: bool,
    /// Unlocked with nobody in front of the camera (remote control, e.g.
    /// TeamViewer): no absence lock until a face is seen at the desk again.
    remote_hold: bool,
}

/// Confident non-matches needed before an intruder lock (one bad frame is not enough).
const INTRUDER_MIN_EVALS: u32 = 2;

impl PresenceMonitor {
    pub fn new(cfg: Config) -> Self {
        Self {
            cfg,
            owner_box: None,
            track_last_ms: None,
            verified_ms: None,
            enrolled: false,
            body_present: true,
            cam_fail_since: None,
            absent_since: None,
            rear_since: None,
            intruder_since: None,
            intruder_evals: 0,
            no_face_since: None,
            unverified_since: None,
            verify_deadline: None,
            relocks: 0,
            latched: false,
            locked: false,
            remote_hold: false,
        }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// Whether owner templates exist. When enrolled, a face that never
    /// verifies is subject to the bounded uncertainty timeout.
    pub fn set_enrolled(&mut self, enrolled: bool) {
        self.enrolled = enrolled;
    }

    fn reset_timers(&mut self) {
        self.absent_since = None;
        self.rear_since = None;
        self.intruder_since = None;
        self.intruder_evals = 0;
        self.unverified_since = None;
        self.no_face_since = None;
        self.latched = false;
    }

    fn drop_track(&mut self) {
        self.owner_box = None;
        self.track_last_ms = None;
        self.verified_ms = None;
    }

    /// The workstation was locked (by us or by anyone else).
    pub fn on_session_locked(&mut self) {
        self.locked = true;
        self.drop_track();
        self.verify_deadline = None;
        self.reset_timers();
    }

    /// The user unlocked through native Windows authentication.
    pub fn on_session_unlocked(&mut self, t_ms: u64) {
        self.locked = false;
        self.remote_hold = true; // cleared by the first face (a local unlock shows one)
        self.reset_timers();
        self.body_present = true;
        let pu = &self.cfg.post_unlock;
        self.verify_deadline =
            (pu.enabled && !self.cfg.presence.leave_only && self.relocks < pu.max_relocks)
                .then(|| t_ms + pu.window_ms);
    }

    /// True while a post-unlock window still waits for a thumbs-up confirmation.
    pub fn thumbs_gate_pending(&self) -> bool {
        self.verify_deadline.is_some() && self.cfg.post_unlock.require_thumbs_up
    }

    /// The owner confirmed this unlock (face + thumbs-up).
    pub fn confirm_unlock(&mut self) {
        if self.verify_deadline.take().is_some() {
            self.relocks = 0;
        }
    }

    /// Falls back to face-only confirmation (thumbs-up check unavailable).
    pub fn disable_thumbs_gate(&mut self) {
        self.cfg.post_unlock.require_thumbs_up = false;
    }

    /// Allows the current lock condition to fire again (used when a lock
    /// command was not followed by an actual session lock, e.g. the agent
    /// skipped it because someone was actively using the PC remotely).
    pub fn unlatch(&mut self) {
        self.latched = false;
    }

    fn fire(&mut self, r: Reason) -> Option<Reason> {
        // Leave-only mode: lock only when nobody is in view. A badly matched
        // face (head turned/low/high) must not count as an intruder.
        if self.latched
            || (self.cfg.presence.leave_only && r != Reason::Absent)
            || (self.remote_hold && r == Reason::Absent)
        {
            None
        } else {
            self.latched = true;
            Some(r)
        }
    }

    fn held(since: &mut Option<u64>, t: u64) -> u64 {
        t.saturating_sub(*since.get_or_insert(t))
    }

    pub fn step(&mut self, o: &Observation) -> Assessment {
        let t = o.t_ms;
        let mk = |state, lock, owner_visible, body_present, held_ms| Assessment {
            state,
            lock,
            owner_visible,
            body_present,
            held_ms,
        };
        if self.locked {
            return mk(State::Locked, None, false, self.body_present, 0);
        }

        // Camera availability (fail-safe policy).
        if !o.camera_ok {
            let held = Self::held(&mut self.cam_fail_since, t);
            let lock = if self.cfg.presence.camera_fail_policy == CameraFailPolicy::Lock
                && held >= self.cfg.presence.camera_fail_ms
            {
                self.fire(Reason::CameraUnavailable)
            } else {
                None
            };
            return mk(State::CameraLost, lock, false, self.body_present, held);
        }
        if self.cam_fail_since.take().is_some() {
            self.latched = false;
        }

        // Body presence with hysteresis.
        let p = self.cfg.presence.clone();
        let r = self.cfg.recognition.clone();
        let bp = if o.body_presence.is_finite() {
            o.body_presence
        } else {
            0.0
        };
        if self.body_present && bp < p.absent_enter {
            self.body_present = false;
        } else if !self.body_present && bp > p.absent_exit {
            self.body_present = true;
        }

        let faces: Vec<&FaceObs> = o
            .faces
            .iter()
            .filter(|f| {
                f.score >= p.presence_face_score.min(r.min_face_score)
                    && f.bbox.iter().all(|v| v.is_finite())
            })
            .collect();
        if !faces.is_empty() {
            self.remote_hold = false;
        }
        let is_unknown = |f: &FaceObs| {
            f.similarity.is_some_and(|s| s < r.unknown_threshold)
                && f.yaw.abs() <= r.frontal_max_yaw
        };
        let verified = faces
            .iter()
            .find(|f| f.similarity.is_some_and(|s| s >= r.match_threshold))
            .map(|f| f.bbox);
        let owner_box = self.owner_box;
        let overlaps_owner =
            |f: &FaceObs| owner_box.is_some_and(|b| iou(&b, &f.bbox) >= p.owner_track_iou);
        // A confidently unknown face where the owner was ends the track.
        let kill = faces.iter().any(|f| is_unknown(f) && overlaps_owner(f));
        if kill {
            self.drop_track();
        }
        // Continuous tracking only: the owner must have been seen within the
        // allowed gap (owner_track_ms), so a track cannot be picked up again by
        // a different person after the face was gone.
        let track_live = !kill
            && self
                .track_last_ms
                .is_some_and(|l| t.saturating_sub(l) <= p.owner_track_ms)
            && self
                .verified_ms
                .is_some_and(|v| t.saturating_sub(v) <= p.track_max_unverified_ms);
        let tracked = if verified.is_none() && track_live {
            faces
                .iter()
                .find(|f| !is_unknown(f) && overlaps_owner(f))
                .map(|f| f.bbox)
        } else {
            None
        };
        if verified.is_none() && tracked.is_none() && faces.iter().any(|f| is_unknown(f)) {
            self.intruder_since.get_or_insert(t);
            self.intruder_evals += 1;
        }

        // Post-unlock verification window (needs a real match, not tracking).
        if let Some(deadline) = self.verify_deadline {
            if verified.is_some() && !self.cfg.post_unlock.require_thumbs_up {
                self.verify_deadline = None;
                self.relocks = 0;
            } else if t >= deadline {
                self.verify_deadline = None;
                self.relocks += 1;
                self.latched = false;
                let lock = self.fire(Reason::UnverifiedUnlock);
                return mk(
                    State::FaceUnverified,
                    lock,
                    false,
                    self.body_present,
                    self.cfg.post_unlock.window_ms,
                );
            }
        }

        if let Some(b) = verified.or(tracked) {
            if verified.is_some() {
                self.relocks = 0;
                self.verified_ms = Some(t);
            }
            self.owner_box = Some(b);
            self.track_last_ms = Some(t);
            self.body_present = true; // a visible owner overrides the background model
            self.reset_timers();
            return mk(State::Present, None, true, true, 0);
        }

        if !faces.is_empty() {
            self.absent_since = None;
            self.rear_since = None;
            self.no_face_since = None;
            if let Some(since) = self.intruder_since {
                let held = t.saturating_sub(since);
                let lock =
                    if held >= p.intruder_confirm_ms && self.intruder_evals >= INTRUDER_MIN_EVALS {
                        self.fire(Reason::Intruder)
                    } else {
                        None
                    };
                return mk(State::IntruderCandidate, lock, false, true, held);
            }
            if !self.enrolled {
                self.unverified_since = None;
                return mk(State::FaceUnverified, None, false, true, 0);
            }
            let held = Self::held(&mut self.unverified_since, t);
            let lock = if held >= p.uncertain_max_ms {
                self.fire(Reason::ProlongedUncertainty)
            } else {
                None
            };
            return mk(State::FaceUnverified, lock, false, true, held);
        }

        // No face at all.
        self.intruder_since = None;
        self.intruder_evals = 0;
        if !self.body_present {
            self.rear_since = None;
            self.unverified_since = None;
            self.drop_track(); // an empty seat breaks track continuity
            let held = Self::held(&mut self.absent_since, t);
            let lock = if held >= p.absent_confirm_ms {
                self.fire(Reason::Absent)
            } else {
                None
            };
            return mk(State::AbsentCandidate, lock, false, false, held);
        }
        self.absent_since = None;
        if p.leave_only {
            // No face at all for no_face_ms AND the seat no longer looks like it
            // did with the owner in it: gone. Looking away keeps the body there.
            // The timer only runs while the seat keeps looking different, so a
            // brief change (leaning, turning) restarts it. No reference (owner
            // never seen yet) never counts as gone: no false locks.
            let seat_changed = o
                .seat_change
                .is_some_and(|d| d.is_finite() && d >= p.gone_change);
            if !seat_changed {
                self.no_face_since = None;
            }
            let held = Self::held(&mut self.no_face_since, t);
            if held >= p.no_face_ms && seat_changed {
                let lock = self.fire(Reason::Absent);
                return mk(State::AbsentCandidate, lock, false, true, held);
            }
            return mk(State::LookingAway, None, false, true, held);
        }
        let unverified = Self::held(&mut self.unverified_since, t);
        // rear_threshold <= 0 disables rear detection (calibration could not separate it).
        if p.rear_threshold > 0.0
            && o.rear_evidence
                .is_some_and(|s| s.is_finite() && s <= p.rear_threshold)
        {
            let held = Self::held(&mut self.rear_since, t);
            let lock = if held >= p.rear_confirm_ms {
                self.fire(Reason::RearFacing)
            } else {
                None
            };
            return mk(State::RearCandidate, lock, false, true, held);
        }
        self.rear_since = None;
        let lock = if unverified >= p.uncertain_max_ms {
            self.fire(Reason::ProlongedUncertainty)
        } else {
            None
        };
        mk(State::LookingAway, lock, false, true, unverified)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    const BOX: [f32; 4] = [0.4, 0.2, 0.2, 0.3];

    fn face(sim: Option<f32>, yaw: f32) -> FaceObs {
        FaceObs {
            bbox: BOX,
            score: 0.95,
            yaw,
            similarity: sim,
        }
    }
    fn obs(t: u64, faces: Vec<FaceObs>, body: f32, skin: Option<f32>) -> Observation {
        Observation {
            t_ms: t,
            camera_ok: true,
            faces,
            body_presence: body,
            rear_evidence: skin,
            seat_change: None,
        }
    }
    /// Runs frames every 200 ms from `from` to `to`; returns the first lock.
    fn run(
        m: &mut PresenceMonitor,
        from: u64,
        to: u64,
        f: impl Fn(u64) -> Observation,
    ) -> Option<(u64, Reason)> {
        let mut t = from;
        while t <= to {
            if let Some(r) = m.step(&f(t)).lock {
                return Some((t, r));
            }
            t += 200;
        }
        None
    }
    fn monitor() -> PresenceMonitor {
        let mut m = PresenceMonitor::new(Config::default());
        assert_eq!(
            m.step(&obs(0, vec![face(Some(0.8), 0.0)], 0.6, Some(0.4)))
                .state,
            State::Present
        );
        m
    }

    #[test]
    fn looking_around_never_locks() {
        let mut m = monitor();
        // Profile faces (unverified, tracked), then no face with skin visible
        // (looking down at keyboard/phone) for 60 s.
        assert_eq!(
            run(&mut m, 200, 10_000, |t| obs(
                t,
                vec![face(None, 70.0)],
                0.6,
                Some(0.4)
            )),
            None
        );
        assert_eq!(
            run(&mut m, 10_200, 70_000, |t| obs(t, vec![], 0.6, Some(0.35))),
            None
        );
    }

    #[test]
    fn rear_facing_locks_after_confirmation() {
        let mut m = monitor();
        let hit = run(&mut m, 200, 5_000, |t| obs(t, vec![], 0.6, Some(0.02)));
        assert_eq!(hit, Some((200 + 400, Reason::RearFacing)));
    }

    #[test]
    fn brief_rear_like_glitch_does_not_lock() {
        let mut m = monitor();
        assert_eq!(
            run(&mut m, 200, 400, |t| obs(t, vec![], 0.6, Some(0.02))),
            None
        );
        assert_eq!(
            m.step(&obs(600, vec![face(Some(0.8), 0.0)], 0.6, None))
                .state,
            State::Present
        );
        assert_eq!(
            run(&mut m, 800, 1_000, |t| obs(t, vec![], 0.6, Some(0.02))),
            None
        );
    }

    #[test]
    fn absence_locks_with_hysteresis() {
        let mut m = monitor();
        // 0.10 is inside the band (enter 0.08, exit 0.15): still present.
        assert_eq!(
            run(&mut m, 200, 3_000, |t| obs(t, vec![], 0.10, Some(0.4))),
            None
        );
        let hit = run(&mut m, 3_200, 6_000, |t| obs(t, vec![], 0.02, None));
        assert_eq!(hit, Some((3_800, Reason::Absent)));
    }

    #[test]
    fn prolonged_uncertainty_is_bounded() {
        let mut m = monitor();
        let hit = run(&mut m, 200, 200_000, |t| obs(t, vec![], 0.6, None));
        assert_eq!(hit.map(|h| h.1), Some(Reason::ProlongedUncertainty));
        assert!(hit.unwrap().0 >= 120_000);
    }

    #[test]
    fn intruder_locks_but_owner_alongside_does_not() {
        let mut m = monitor();
        let other = FaceObs {
            bbox: [0.1, 0.2, 0.2, 0.3],
            score: 0.9,
            yaw: 5.0,
            similarity: Some(0.05),
        };
        assert_eq!(
            run(&mut m, 200, 5_000, |t| obs(
                t,
                vec![face(Some(0.8), 0.0), other.clone()],
                0.6,
                None
            )),
            None
        );
        let hit = run(&mut m, 5_200, 10_000, |t| {
            obs(t, vec![other.clone()], 0.6, None)
        });
        assert_eq!(hit.map(|h| h.1), Some(Reason::Intruder));
    }

    #[test]
    fn non_frontal_low_similarity_is_not_intruder() {
        let mut m = monitor();
        let side = FaceObs {
            bbox: [0.1, 0.2, 0.2, 0.3],
            score: 0.9,
            yaw: 60.0,
            similarity: Some(0.05),
        };
        assert_eq!(
            run(&mut m, 200, 30_000, |t| obs(
                t,
                vec![side.clone()],
                0.6,
                None
            )),
            None
        );
    }

    #[test]
    fn camera_loss_fail_safe() {
        let mut m = monitor();
        let hit = run(&mut m, 200, 10_000, |t| Observation {
            t_ms: t,
            camera_ok: false,
            ..Default::default()
        });
        assert_eq!(hit, Some((5_200, Reason::CameraUnavailable)));
    }

    #[test]
    fn camera_loss_ignore_policy() {
        let mut c = Config::default();
        c.presence.camera_fail_policy = CameraFailPolicy::Ignore;
        let mut m = PresenceMonitor::new(c);
        assert_eq!(
            run(&mut m, 0, 30_000, |t| Observation {
                t_ms: t,
                camera_ok: false,
                ..Default::default()
            }),
            None
        );
    }

    #[test]
    fn lock_is_edge_triggered_and_locked_state_is_quiet() {
        let mut m = monitor();
        assert!(run(&mut m, 200, 5_000, |t| obs(t, vec![], 0.0, None)).is_some());
        assert_eq!(m.step(&obs(5_200, vec![], 0.0, None)).lock, None);
        m.on_session_locked();
        assert_eq!(m.step(&obs(5_400, vec![], 0.0, None)).state, State::Locked);
    }

    #[test]
    fn empty_seat_breaks_track_continuity() {
        let mut m = monitor();
        run(&mut m, 200, 2_000, |t| obs(t, vec![], 0.0, None));
        // Someone sits down in the same spot, face not verifiable (profile): not owner.
        let a = m.step(&obs(2_200, vec![face(None, 60.0)], 0.6, None));
        assert_eq!(a.state, State::FaceUnverified);
        assert!(!a.owner_visible);
    }

    #[test]
    fn post_unlock_verification_and_lockout_escape() {
        let mut c = Config::default();
        c.post_unlock.enabled = true;
        c.post_unlock.max_relocks = 2;
        let mut m = PresenceMonitor::new(c);
        let unknown_face = |t| obs(t, vec![face(None, 0.0)], 0.6, None);
        for i in 0..2u64 {
            let base = i * 100_000;
            m.on_session_unlocked(base);
            let hit = run(&mut m, base, base + 20_000, unknown_face);
            assert_eq!(hit.map(|h| h.1), Some(Reason::UnverifiedUnlock));
            m.on_session_locked();
        }
        // Third unlock: verification suspended to avoid a lockout loop.
        m.on_session_unlocked(300_000);
        assert_eq!(run(&mut m, 300_000, 320_000, unknown_face), None);
        // Owner recognised once re-arms it.
        m.step(&obs(320_200, vec![face(Some(0.9), 0.0)], 0.6, None));
        m.on_session_locked();
        m.on_session_unlocked(400_000);
        assert_eq!(
            run(&mut m, 400_000, 420_000, unknown_face).map(|h| h.1),
            Some(Reason::UnverifiedUnlock)
        );
    }

    #[test]
    fn post_unlock_thumbs_gate_needs_confirmation() {
        let mut c = Config::default();
        c.post_unlock.enabled = true;
        c.post_unlock.require_thumbs_up = true;
        let mut m = PresenceMonitor::new(c);
        let owner = |t| obs(t, vec![face(Some(0.9), 0.0)], 0.6, None);
        // Owner face alone does not confirm: re-locks at the deadline.
        m.on_session_unlocked(0);
        assert!(m.thumbs_gate_pending());
        assert_eq!(
            run(&mut m, 0, 20_000, owner).map(|h| h.1),
            Some(Reason::UnverifiedUnlock)
        );
        m.on_session_locked();
        // Confirmed (thumbs-up seen): no re-lock.
        m.on_session_unlocked(100_000);
        m.step(&owner(101_000));
        m.confirm_unlock();
        assert!(!m.thumbs_gate_pending());
        assert_eq!(run(&mut m, 101_200, 120_000, owner), None);
    }

    #[test]
    fn leave_only_no_face_alone_is_not_gone() {
        let mut c = Config::default();
        c.presence.leave_only = true;
        let mut m = PresenceMonitor::new(c);
        m.step(&obs(0, vec![face(Some(0.9), 0.0)], 0.6, None));
        // No face but no seat reference: never a lock (no false locks).
        assert_eq!(
            run(&mut m, 200, 60_000, |t| obs(t, vec![], 0.6, None)),
            None
        );
    }

    #[test]
    fn remote_unlock_with_nobody_in_view_does_not_lock_until_someone_returns() {
        let mut c = Config::default();
        c.presence.leave_only = true;
        let mut m = PresenceMonitor::new(c);
        m.on_session_locked();
        m.on_session_unlocked(0); // e.g. TeamViewer: nobody at the desk
        assert_eq!(
            run(&mut m, 200, 300_000, |t| obs(t, vec![], 0.0, None)),
            None
        );
        // Owner sits down, then leaves: normal lock.
        m.step(&obs(300_200, vec![face(Some(0.9), 0.0)], 0.6, None));
        assert_eq!(
            run(&mut m, 300_400, 310_000, |t| obs(t, vec![], 0.0, None)).map(|h| h.1),
            Some(Reason::Absent)
        );
    }

    #[test]
    fn leave_only_looking_away_never_locks_but_leaving_does() {
        let mut c = Config::default();
        c.presence.leave_only = true;
        let mut m = PresenceMonitor::new(c);
        m.step(&obs(0, vec![face(Some(0.9), 0.0)], 0.6, None));
        let away = |d: f32| {
            move |t| Observation {
                seat_change: Some(d),
                ..obs(t, vec![], 0.6, None)
            }
        };
        // Measured while seated with the head turned/low/high: 0.05-0.46.
        assert_eq!(run(&mut m, 200, 300_000, away(0.46)), None);
        // Short spikes above the threshold restart the timer: no lock.
        for k in 0..20u64 {
            let b = 300_000 + k * 3_000;
            assert_eq!(run(&mut m, b, b + 2_000, away(0.9)), None);
            assert_eq!(run(&mut m, b + 2_200, b + 2_800, away(0.3)), None);
        }
        // Measured after leaving: 0.86-0.91, sustained: locks after no_face_ms.
        let hit = run(&mut m, 400_000, 420_000, away(0.88));
        assert_eq!(hit.map(|h| h.1), Some(Reason::Absent));
        assert!(hit.unwrap().0 <= 403_400);
    }

    #[test]
    fn leave_only_person_signal_contract() {
        // The pipeline sends body_presence 1.0 and seat_change Some(1.0) when
        // nobody is detected, Some(0.0) when a face or person is, None when the
        // person detector failed or is missing.
        let mut c = Config::default();
        c.presence.leave_only = true;
        assert!(c.presence.gone_change > 0.0 && c.presence.gone_change <= 1.0);
        let no_face_ms = c.presence.no_face_ms;
        let sig = |s: Option<f32>| {
            move |t| Observation {
                seat_change: s,
                ..obs(t, vec![], 1.0, None)
            }
        };
        let mut m = PresenceMonitor::new(c);
        m.step(&obs(0, vec![face(Some(0.9), 0.0)], 1.0, None));
        // Bent over / turned: the person is seen at least once per no_face_ms.
        for k in 0..100u64 {
            let b = 200 + k * no_face_ms;
            assert_eq!(run(&mut m, b, b + no_face_ms - 400, sig(Some(1.0))), None);
            m.step(&sig(Some(0.0))(b + no_face_ms - 200));
        }
        // Detector failures never count as nobody and restart the timer.
        let b = 200 + 100 * no_face_ms;
        assert_eq!(run(&mut m, b, b + no_face_ms - 400, sig(Some(1.0))), None);
        assert_eq!(run(&mut m, b + no_face_ms - 200, b + 60_000, sig(None)), None);
        // Really gone: locks right after no_face_ms.
        let b = b + 60_200;
        let hit = run(&mut m, b, b + 20_000, sig(Some(1.0)));
        assert_eq!(hit.map(|h| h.1), Some(Reason::Absent));
        assert!(hit.unwrap().0 <= b + no_face_ms + 400);
        // Remote unlock with an empty desk: no lock until a face was seen.
        m.on_session_locked();
        m.on_session_unlocked(b + 30_000);
        assert_eq!(run(&mut m, b + 30_200, b + 330_000, sig(Some(1.0))), None);
    }

    #[test]
    fn leave_only_locks_only_when_owner_not_in_view() {
        let mut c = Config::default();
        c.presence.leave_only = true;
        c.presence.no_face_ms = 600_000; // isolate the other reasons
        c.presence.uncertain_max_ms = 60_000;
        c.post_unlock.enabled = true;
        let lock = |m: &mut PresenceMonitor, from, to, f: &dyn Fn(u64) -> Observation| {
            run(m, from, to, f).map(|h| h.1)
        };
        let me = |t| obs(t, vec![face(Some(0.9), 0.0)], 0.6, None);
        let mut m = PresenceMonitor::new(c.clone());
        m.on_session_unlocked(0);
        assert!(!m.thumbs_gate_pending());
        m.step(&me(0));
        // Face covered (eating) for 50 s: no lock.
        assert_eq!(
            lock(&mut m, 200, 50_000, &|t| obs(t, vec![], 0.6, None)),
            None
        );
        m.step(&me(50_200));
        // Camera loss and turning around: no lock.
        let lost = |t| Observation {
            camera_ok: false,
            ..obs(t, vec![], 0.0, None)
        };
        assert_eq!(lock(&mut m, 50_400, 70_000, &lost), None);
        m.step(&me(70_200));
        assert_eq!(
            lock(&mut m, 70_400, 75_000, &|t| obs(t, vec![], 0.6, Some(0.0))),
            None
        );
        // Face not seen for minutes but body still there: no lock.
        assert_eq!(
            lock(&mut m, 75_200, 200_000, &|t| Observation {
                seat_change: Some(0.1),
                ..obs(t, vec![], 0.6, None)
            }),
            None
        );
        // Any visible face, even an unmatched one: no lock (only leaving locks).
        let mut m = PresenceMonitor::new(c.clone());
        assert_eq!(
            lock(&mut m, 0, 10_000, &|t| obs(
                t,
                vec![face(Some(0.0), 0.0)],
                0.6,
                None
            )),
            None
        );
        // Empty seat: locks.
        let mut m = PresenceMonitor::new(c);
        assert_eq!(
            lock(&mut m, 0, 10_000, &|t| obs(t, vec![], 0.0, None)),
            Some(Reason::Absent)
        );
    }

    #[test]
    fn nan_inputs_do_not_panic_or_count_as_presence() {
        let mut m = monitor();
        let bad = FaceObs {
            bbox: [f32::NAN; 4],
            score: 0.99,
            yaw: f32::NAN,
            similarity: Some(f32::NAN),
        };
        let hit = run(&mut m, 200, 5_000, |t| {
            obs(t, vec![bad.clone()], f32::NAN, Some(f32::NAN))
        });
        assert_eq!(hit.map(|h| h.1), Some(Reason::Absent));
    }

    #[test]
    fn intruder_taking_over_owner_box_is_locked() {
        // Review finding: intruder overlapping the owner box with embeddings
        // only every third frame must not ride on track continuity.
        let mut m = monitor();
        let hit = run(&mut m, 200, 10_000, |t| {
            let sim = if (t / 200) % 3 == 0 { Some(0.05) } else { None };
            obs(t, vec![face(sim, 5.0)], 0.6, None)
        });
        assert_eq!(hit.map(|h| h.1), Some(Reason::Intruder));
    }

    #[test]
    fn track_does_not_survive_a_gap() {
        let mut m = monitor();
        run(&mut m, 200, 5_400, |t| obs(t, vec![], 0.6, Some(0.4)));
        // Face reappears in the same spot after > owner_track_ms, unverifiable.
        let a = m.step(&obs(5_600, vec![face(None, 70.0)], 0.6, None));
        assert!(!a.owner_visible);
    }

    #[test]
    fn one_bad_embedding_on_owner_does_not_lock() {
        let mut m = monitor();
        m.step(&obs(200, vec![face(Some(0.1), 0.0)], 0.6, None));
        let hit = run(&mut m, 400, 20_000, |t| {
            obs(t, vec![face(Some(0.8), 0.0)], 0.6, None)
        });
        assert_eq!(hit, None);
    }

    #[test]
    fn enrolled_unverified_face_times_out() {
        let mut m = monitor();
        m.set_enrolled(true);
        let stranger = FaceObs {
            bbox: [0.05, 0.1, 0.2, 0.3],
            score: 0.9,
            yaw: 60.0,
            similarity: None,
        };
        let hit = run(&mut m, 200, 200_000, |t| {
            obs(t, vec![stranger.clone()], 0.6, None)
        });
        assert_eq!(hit.map(|h| h.1), Some(Reason::ProlongedUncertainty));
    }

    #[test]
    fn tracking_is_bounded_without_reverification() {
        let mut c = Config::default();
        c.presence.track_max_unverified_ms = 30_000;
        let mut m = PresenceMonitor::new(c);
        m.set_enrolled(true);
        m.step(&obs(0, vec![face(Some(0.9), 0.0)], 0.6, None));
        // Profile face, continuously tracked: present for 30 s, then
        // unverified; the uncertainty timeout (120 s) eventually locks.
        let mut t = 200;
        let mut first_unverified = None;
        let mut lock = None;
        while t < 300_000 && lock.is_none() {
            let a = m.step(&obs(t, vec![face(None, 70.0)], 0.6, None));
            if !a.owner_visible && first_unverified.is_none() {
                first_unverified = Some(t);
            }
            lock = a.lock;
            t += 200;
        }
        assert!(first_unverified.unwrap() > 29_000 && first_unverified.unwrap() < 31_000);
        assert_eq!(lock, Some(Reason::ProlongedUncertainty));
    }

    #[test]
    fn rear_detection_can_be_disabled() {
        let mut c = Config::default();
        c.presence.rear_threshold = 0.0;
        let mut m = PresenceMonitor::new(c);
        m.step(&obs(0, vec![face(Some(0.8), 0.0)], 0.6, None));
        assert_eq!(
            run(&mut m, 200, 30_000, |t| obs(t, vec![], 0.6, Some(0.0))),
            None
        );
    }
}
