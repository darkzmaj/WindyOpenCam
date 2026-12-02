// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Pure UI logic: wizard state machines, classification, validation.
//! No I/O and no egui state, so it is unit-testable.

use eframe::egui::Color32;
use woc_core::auth::{hand_belongs_to, thumbs_up, AuthFace, HandObs, Hold, Phase as AuthPhase};
use woc_core::config::{Config, Mode, PresenceConfig, RecognitionConfig};
use woc_core::launch::StartupApp;
use woc_core::presence::{Reason, State};
use woc_service::pipeline::FaceDetail;

// ---------------------------------------------------------------- navigation

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nav {
    Overview,
    Live,
    Calibration,
    Enrollment,
    Settings,
    AuthTest,
}

pub const NAV: [(Nav, &str); 6] = [
    (Nav::Overview, "Overview"),
    (Nav::Live, "Live view"),
    (Nav::Calibration, "Calibration"),
    (Nav::Enrollment, "Enrollment"),
    (Nav::Settings, "Settings"),
    (Nav::AuthTest, "Authorization test"),
];

/// What the camera worker is asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    /// Full pipeline with enrolled templates and calibration.
    Live,
    /// Bare detector for the calibration wizard.
    Calibrate,
    /// Bare detector + recogniser for enrollment.
    Enroll,
    /// Full pipeline with the thumbs-up authorization machine.
    Auth,
}

/// Idle limit for a camera tab before the camera is released.
pub const IDLE_LIMIT_SECS: f64 = 600.0;

/// True when a camera tab has had no user input for the idle limit.
pub fn idle_expired(camera_active: bool, last_input: f64, now: f64) -> bool {
    camera_active && now - last_input >= IDLE_LIMIT_SECS
}

/// The camera is held only on camera tabs and never while minimised.
pub fn desired_task(nav: Nav, minimized: bool) -> Option<Task> {
    if minimized {
        return None;
    }
    match nav {
        Nav::Live => Some(Task::Live),
        Nav::AuthTest => Some(Task::Auth),
        Nav::Calibration => Some(Task::Calibrate),
        Nav::Enrollment => Some(Task::Enroll),
        Nav::Overview | Nav::Settings => None,
    }
}

// ------------------------------------------------------------ classification

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaceClass {
    Owner,
    Unverified,
    Unknown,
    Outside,
}

pub fn classify_face(f: &FaceDetail, r: &RecognitionConfig) -> FaceClass {
    if !f.in_seat {
        return FaceClass::Outside;
    }
    match f.similarity {
        Some(s) if s >= r.match_threshold => FaceClass::Owner,
        Some(s) if s < r.unknown_threshold => FaceClass::Unknown,
        _ => FaceClass::Unverified,
    }
}

pub fn face_color(c: FaceClass) -> Color32 {
    match c {
        FaceClass::Owner => Color32::from_rgb(60, 200, 90),
        FaceClass::Unverified => Color32::from_rgb(240, 200, 40),
        FaceClass::Unknown => Color32::from_rgb(235, 70, 60),
        FaceClass::Outside => Color32::from_gray(150),
    }
}

pub fn face_class_name(c: FaceClass) -> &'static str {
    match c {
        FaceClass::Owner => "owner",
        FaceClass::Unverified => "unverified",
        FaceClass::Unknown => "unknown person",
        FaceClass::Outside => "outside seat",
    }
}

pub fn state_text(s: State) -> &'static str {
    match s {
        State::Present => "PRESENT - owner recognised",
        State::FaceUnverified => "FACE SEEN - not verified yet",
        State::LookingAway => "LOOKING AWAY - body present, no face",
        State::RearCandidate => "FACING AWAY - confirming rear-facing",
        State::AbsentCandidate => "SEAT EMPTY - confirming absence",
        State::IntruderCandidate => "UNKNOWN PERSON - confirming",
        State::CameraLost => "CAMERA LOST",
        State::Locked => "SESSION LOCKED",
    }
}

pub fn state_color(s: State) -> Color32 {
    match s {
        State::Present => Color32::from_rgb(30, 130, 60),
        State::FaceUnverified | State::LookingAway => Color32::from_rgb(160, 130, 20),
        State::RearCandidate | State::AbsentCandidate | State::IntruderCandidate => {
            Color32::from_rgb(190, 100, 20)
        }
        State::CameraLost => Color32::from_rgb(170, 40, 40),
        State::Locked => Color32::from_gray(80),
    }
}

pub fn reason_text(r: Reason) -> &'static str {
    match r {
        Reason::RearFacing => "turned fully around (rear-facing)",
        Reason::Absent => "seat is empty",
        Reason::CameraUnavailable => "camera unavailable",
        Reason::Intruder => "unknown person in front of the camera",
        Reason::ProlongedUncertainty => "prolonged uncertainty (no face for too long)",
        Reason::UnverifiedUnlock => "unlock without recognising the owner",
    }
}

/// Confirmation time (ms) the current candidate state must be held to lock.
pub fn confirm_ms_for(s: State, p: &PresenceConfig) -> Option<u64> {
    match s {
        State::RearCandidate => Some(p.rear_confirm_ms),
        State::AbsentCandidate => Some(p.absent_confirm_ms),
        State::IntruderCandidate => Some(p.intruder_confirm_ms),
        State::CameraLost => Some(p.camera_fail_ms),
        State::LookingAway => Some(p.uncertain_max_ms),
        State::Present | State::FaceUnverified | State::Locked => None,
    }
}

pub fn fraction(held_ms: u64, confirm_ms: u64) -> f32 {
    if confirm_ms == 0 {
        return 0.0;
    }
    (held_ms as f32 / confirm_ms as f32).clamp(0.0, 1.0)
}

// ------------------------------------------------------------------ overview

pub struct Progress {
    pub set_up: bool,
    pub service_running: Option<bool>,
    pub camera_found: Option<bool>,
    pub calibrated: bool,
    pub enrolled: bool,
    pub mode: Mode,
}

/// The single most useful next action, in plain words.
pub fn next_step(p: &Progress) -> &'static str {
    if !p.set_up {
        "Finish first-time setup."
    } else if p.service_running == Some(false) {
        "The background service is not running: start it (Services > WindyOpenCam) or re-run the installer."
    } else if p.camera_found == Some(false) {
        "No camera found: plug in the webcam, then press Refresh."
    } else if !p.calibrated {
        "Calibrate (Calibration tab) so the app knows your seat and how you look when turned around."
    } else if !p.enrolled {
        "Enroll your face (Enrollment tab) so strangers can be told apart from you."
    } else if p.mode == Mode::Diagnostic {
        "Open Live view and check that decisions look right, then switch to Enforce here."
    } else {
        "All set: the service locks Windows when you leave or turn around."
    }
}

// ------------------------------------------------------------- authorization

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    Pending,
    Active,
    Done,
}

/// Checklist states for: 1 face verified, 2 hand down (baseline), 3 thumbs-up held.
pub fn auth_steps(phase: AuthPhase) -> [StepState; 3] {
    use StepState::*;
    match phase {
        AuthPhase::Inactive => [Pending; 3],
        AuthPhase::WaitingForFace => [Active, Pending, Pending],
        AuthPhase::NeedRelease | AuthPhase::Baseline => [Done, Active, Pending],
        AuthPhase::Confirming => [Done, Done, Active],
        AuthPhase::Authorized => [Done, Done, Done],
    }
}

/// Plain-words reason a session is blocked.
pub fn hold_text(h: Hold) -> &'static str {
    match h {
        Hold::None => "",
        Hold::NoFace => "No face in view: look at the camera.",
        Hold::MultipleFaces => "More than one face is visible: only you may be in view.",
        Hold::WrongIdentity => "The face is not recognised as the owner.",
        Hold::FaceNotFresh => "Face not re-verified recently: look straight at the camera.",
        Hold::ForeignHand => {
            "A hand in view is not attached to your face: hold it next to your cheek or chin."
        }
        Hold::NoLiveness => "Not enough natural face movement detected: move slightly.",
        Hold::CameraIntegrity => "Camera integrity problem (frozen or unexpected feed).",
        Hold::Stalled => "No progress for too long: progress was reset.",
    }
}

pub fn phase_hint(p: AuthPhase) -> &'static str {
    match p {
        AuthPhase::Inactive => "Press Start test to simulate a locked session.",
        AuthPhase::WaitingForFace => "Look straight at the camera so your face can be verified.",
        AuthPhase::NeedRelease => "Show a fist or open hand first, then turn it into a thumbs-up.",
        AuthPhase::Baseline => "Face verified. Raise your hand next to your face as a FIST or OPEN hand (not a thumbs-up yet).",
        AuthPhase::Confirming => "Hold the thumbs-up steady.",
        AuthPhase::Authorized => "Authorized.",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandClass {
    /// Thumbs-up attached to the verified face.
    Attached,
    /// Thumbs-up, but not geometrically associated with the face.
    Detached,
    Other,
}

pub fn classify_hand(h: &HandObs, face: Option<&AuthFace>) -> HandClass {
    match (thumbs_up(h), face) {
        (Some(c), Some(f)) if c >= 0.5 => {
            if hand_belongs_to(h, f) {
                HandClass::Attached
            } else {
                HandClass::Detached
            }
        }
        (Some(c), None) if c >= 0.5 => HandClass::Detached,
        _ => HandClass::Other,
    }
}

pub fn hand_color(c: HandClass) -> Color32 {
    match c {
        HandClass::Attached => Color32::from_rgb(60, 200, 90),
        HandClass::Detached => Color32::from_rgb(240, 150, 40),
        HandClass::Other => Color32::from_gray(160),
    }
}

/// Face box colour in the authorization view.
pub fn auth_face_color(f: &AuthFace, match_threshold: f32) -> Color32 {
    match f.similarity {
        Some(s) if s >= match_threshold => face_color(FaceClass::Owner),
        Some(_) => face_color(FaceClass::Unknown),
        None => face_color(FaceClass::Unverified),
    }
}

/// MediaPipe hand bones (landmark index pairs).
pub const HAND_BONES: [(usize, usize); 21] = [
    (0, 1),
    (1, 2),
    (2, 3),
    (3, 4),
    (0, 5),
    (5, 6),
    (6, 7),
    (7, 8),
    (5, 9),
    (9, 10),
    (10, 11),
    (11, 12),
    (9, 13),
    (13, 14),
    (14, 15),
    (15, 16),
    (13, 17),
    (17, 18),
    (18, 19),
    (19, 20),
    (0, 17),
];

// ------------------------------------------------------------------ settings

/// All reasons the draft config cannot be applied (empty = ok).
pub fn settings_errors(c: &Config, calibrated: bool) -> Vec<String> {
    let mut e = c.validate().err().unwrap_or_default();
    if c.mode == Mode::Enforce && !calibrated {
        e.push("Enforce mode needs calibration first".into());
    }
    e
}

/// Builds and validates a startup app from the add-form fields.
/// `exists` is the result of the caller's file check (kept out for purity).
pub fn build_app(
    name: &str,
    path: &str,
    args: &str,
    existing: &[StartupApp],
    exists: bool,
) -> Result<StartupApp, String> {
    let name = name.trim();
    let path = path.trim().trim_matches('"');
    if existing.iter().any(|a| a.name == name) {
        return Err(format!("an app named `{name}` already exists"));
    }
    let app = StartupApp {
        name: name.into(),
        path: path.into(),
        args: args.split_whitespace().map(String::from).collect(),
        order: existing.len() as i32,
        ..Default::default()
    };
    app.validate()?;
    if !exists {
        return Err(format!("{path} does not exist"));
    }
    Ok(app)
}

/// Swaps two apps and renumbers `order` to match the list position.
pub fn move_app(apps: &mut [StartupApp], i: usize, up: bool) {
    let j = if up { i.checked_sub(1) } else { Some(i + 1) };
    if let Some(j) = j.filter(|&j| j < apps.len() && i < apps.len()) {
        apps.swap(i, j);
    }
    for (k, a) in apps.iter_mut().enumerate() {
        a.order = k as i32;
    }
}

// --------------------------------------------------------------- calibration

pub const POSES: [&str; 8] = [
    "look at your LEFT monitor",
    "look at your RIGHT/other monitor",
    "look at your UPPER monitor",
    "look DOWN at the keyboard",
    "look at your phone in your lap",
    "look UP at the ceiling",
    "lean FORWARD",
    "lean BACK",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalStep {
    Empty,
    Seated,
    Pose(usize),
    Rear,
}

pub fn cal_steps() -> Vec<CalStep> {
    let mut v = vec![CalStep::Empty, CalStep::Seated];
    v.extend((0..POSES.len()).map(CalStep::Pose));
    v.push(CalStep::Rear);
    v
}

impl CalStep {
    pub fn title(self) -> String {
        match self {
            CalStep::Empty => "Leave the seat".into(),
            CalStep::Seated => "Sit normally".into(),
            CalStep::Pose(i) => format!("Look away {}/{}", i + 1, POSES.len()),
            CalStep::Rear => "Turn fully around".into(),
        }
    }
    pub fn instruction(self) -> String {
        match self {
            CalStep::Empty => "Step completely out of the camera's view. The empty room is recorded as the background.".into(),
            CalStep::Seated => "Sit down normally and look at your main monitor. This defines your seat area.".into(),
            CalStep::Pose(i) => format!("Face your main monitor. When recording starts, {} and hold it.", POSES[i]),
            CalStep::Rear => "Face your main monitor. When recording starts, SLOWLY turn your head or chair fully around and stay turned.".into(),
        }
    }
    pub fn countdown_secs(self) -> f64 {
        match self {
            CalStep::Empty => 5.0,
            CalStep::Seated | CalStep::Rear => 3.0,
            CalStep::Pose(_) => 2.0,
        }
    }
    pub fn record_secs(self) -> u64 {
        match self {
            CalStep::Empty => 3,
            CalStep::Seated => 4,
            CalStep::Pose(_) => 5,
            CalStep::Rear => 6,
        }
    }
}

/// Median of each rear signal [skin, weak face, exit yaw].
pub fn medians(v: &[[f32; 3]]) -> Option<[f32; 3]> {
    if v.is_empty() {
        return None;
    }
    let med = |i: usize| {
        let mut c: Vec<f32> = v.iter().map(|x| x[i]).collect();
        c.sort_by(|a, b| a.total_cmp(b));
        c[c.len() / 2]
    };
    Some([med(0), med(1), med(2)])
}

pub fn summary(v: &[[f32; 3]]) -> String {
    match medians(v) {
        Some(m) => format!(
            "no-face medians: skin {:.2}, weak-face {:.2}, exit-yaw {:.2}",
            m[0], m[1], m[2]
        ),
        None => "no no-face frames".into(),
    }
}

/// Shared timing phases of a guided capture step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Ready,
    Countdown { until: f64 },
    Recording,
    Review { ok: bool },
}

impl Phase {
    pub fn begin(&mut self, now: f64, countdown: f64) {
        if *self == Phase::Ready {
            *self = Phase::Countdown {
                until: now + countdown,
            };
        }
    }
    /// Returns true exactly once, when the countdown elapses.
    pub fn tick(&mut self, now: f64) -> bool {
        if let Phase::Countdown { until } = *self {
            if now >= until {
                *self = Phase::Recording;
                return true;
            }
        }
        false
    }
    pub fn remaining(&self, now: f64) -> Option<f64> {
        match *self {
            Phase::Countdown { until } => Some((until - now).max(0.0)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct CalWizard {
    pub steps: Vec<CalStep>,
    pub idx: usize,
    pub started: bool,
    pub phase: Phase,
    /// Per-step result text (None until recorded successfully).
    pub notes: Vec<Option<String>>,
    pub finished: bool,
}

impl Default for CalWizard {
    fn default() -> Self {
        let steps = cal_steps();
        Self {
            notes: vec![None; steps.len()],
            steps,
            idx: 0,
            started: false,
            phase: Phase::Ready,
            finished: false,
        }
    }
}

impl CalWizard {
    pub fn step(&self) -> CalStep {
        self.steps[self.idx]
    }
    pub fn start(&mut self) {
        self.started = true;
    }
    pub fn begin(&mut self, now: f64) {
        let cd = self.step().countdown_secs();
        self.phase.begin(now, cd);
    }
    /// Returns the step to record when the countdown elapses.
    pub fn tick(&mut self, now: f64) -> Option<CalStep> {
        self.phase.tick(now).then(|| self.step())
    }
    pub fn recorded(&mut self, ok: bool, note: String) {
        if self.phase == Phase::Recording {
            if ok {
                self.notes[self.idx] = Some(note);
            }
            self.phase = Phase::Review { ok };
        }
    }
    /// After a successful step: next step, or finish after the last.
    pub fn advance(&mut self) {
        if self.phase == (Phase::Review { ok: true }) {
            if self.idx + 1 < self.steps.len() {
                self.idx += 1;
                self.phase = Phase::Ready;
            } else {
                self.finished = true;
            }
        }
    }
    pub fn retry(&mut self) {
        if let Phase::Review { .. } = self.phase {
            self.phase = Phase::Ready;
        }
    }
}

// -------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    fn face(sim: Option<f32>, in_seat: bool) -> FaceDetail {
        FaceDetail {
            similarity: sim,
            in_seat,
            ..Default::default()
        }
    }

    #[test]
    fn colour_classification() {
        let r = RecognitionConfig::default();
        assert_eq!(classify_face(&face(Some(0.6), true), &r), FaceClass::Owner);
        assert_eq!(classify_face(&face(Some(0.45), true), &r), FaceClass::Owner);
        assert_eq!(
            classify_face(&face(Some(0.35), true), &r),
            FaceClass::Unverified
        );
        assert_eq!(classify_face(&face(None, true), &r), FaceClass::Unverified);
        assert_eq!(
            classify_face(&face(Some(0.1), true), &r),
            FaceClass::Unknown
        );
        // Outside the seat wins over everything, even a matching embedding.
        assert_eq!(
            classify_face(&face(Some(0.9), false), &r),
            FaceClass::Outside
        );
        assert_ne!(face_color(FaceClass::Owner), face_color(FaceClass::Unknown));
    }

    #[test]
    fn confirm_times() {
        let p = PresenceConfig::default();
        assert_eq!(confirm_ms_for(State::RearCandidate, &p), Some(400));
        assert_eq!(confirm_ms_for(State::Present, &p), None);
        assert_eq!(fraction(375, 750), 0.5);
        assert_eq!(fraction(5000, 750), 1.0);
        assert_eq!(fraction(1, 0), 0.0);
    }

    #[test]
    fn camera_only_on_camera_tabs() {
        assert_eq!(desired_task(Nav::Live, false), Some(Task::Live));
        assert_eq!(desired_task(Nav::Live, true), None);
        assert_eq!(desired_task(Nav::Settings, false), None);
        assert_eq!(desired_task(Nav::Calibration, false), Some(Task::Calibrate));
        assert_eq!(desired_task(Nav::AuthTest, false), Some(Task::Auth));
    }

    #[test]
    fn settings_validation() {
        let mut c = Config::default();
        assert!(settings_errors(&c, false).is_empty());
        c.mode = Mode::Enforce;
        assert_eq!(settings_errors(&c, false).len(), 1);
        assert!(settings_errors(&c, true).is_empty());
        c.presence.rear_confirm_ms = 5;
        assert!(!settings_errors(&c, true).is_empty());
    }

    #[test]
    fn app_form() {
        let ok = |n, p| build_app(n, p, "-a  -b", &[], true);
        let a = ok("Tool", r"C:\Tools\a.exe").unwrap();
        assert_eq!(a.args, vec!["-a", "-b"]);
        assert!(ok("Tool", r#""C:\Tools\a.exe""#).is_ok());
        assert!(ok("", r"C:\a.exe").is_err());
        assert!(ok("x", r"C:\a.bat").is_err());
        assert!(ok("x", r"..\a.exe").is_err());
        assert!(build_app("Tool", r"C:\a.exe", "", std::slice::from_ref(&a), true).is_err());
        assert!(build_app("n", r"C:\a.exe", "", &[], false).is_err());
    }

    #[test]
    fn reorder() {
        let mk = |n: &str| StartupApp {
            name: n.into(),
            path: r"C:\a.exe".into(),
            ..Default::default()
        };
        let mut v = vec![mk("a"), mk("b"), mk("c")];
        move_app(&mut v, 2, true);
        assert_eq!(v.iter().map(|a| a.name.as_str()).collect::<String>(), "acb");
        assert_eq!(v[1].order, 1);
        move_app(&mut v, 0, true); // no-op at the top
        move_app(&mut v, 2, false); // no-op at the bottom
        assert_eq!(v[0].name, "a");
    }

    #[test]
    fn wizard_flow() {
        let mut w = CalWizard::default();
        assert_eq!(w.steps.len(), 11);
        w.start();
        w.begin(10.0);
        assert!(matches!(w.phase, Phase::Countdown { .. }));
        assert_eq!(w.tick(12.0), None);
        assert_eq!(w.tick(15.0), Some(CalStep::Empty));
        assert_eq!(w.tick(16.0), None); // fires once
        w.recorded(false, String::new());
        assert_eq!(w.phase, Phase::Review { ok: false });
        w.advance(); // cannot skip a failed step
        assert_eq!(w.idx, 0);
        w.retry();
        w.begin(20.0);
        w.tick(30.0);
        w.recorded(true, "ok".into());
        w.advance();
        assert_eq!(w.idx, 1);
        assert_eq!(w.phase, Phase::Ready);
        assert_eq!(w.notes[0].as_deref(), Some("ok"));
        for _ in 1..11 {
            w.begin(0.0);
            w.tick(100.0);
            w.recorded(true, "x".into());
            w.advance();
        }
        assert!(w.finished);
    }

    #[test]
    fn progress_hints() {
        let mut p = Progress {
            set_up: true,
            service_running: Some(true),
            camera_found: Some(true),
            calibrated: false,
            enrolled: false,
            mode: Mode::Diagnostic,
        };
        assert!(next_step(&p).contains("Calibrate"));
        p.calibrated = true;
        assert!(next_step(&p).contains("Enroll"));
        p.enrolled = true;
        assert!(next_step(&p).contains("Enforce"));
        p.mode = Mode::Enforce;
        assert!(next_step(&p).contains("All set"));
    }

    fn hand(thumb_up: bool, wrist: [f32; 2]) -> HandObs {
        // Thumbs-up pose: thumb extended up above the fist, fingers curled.
        // Offsets in units of `u` (palm length is 2u).
        let u = 0.05f32;
        let mut l = [[0.0f32; 2]; 21];
        let (x, y) = (wrist[0], wrist[1]);
        let at = |dx: f32, dy: f32| [x + dx * u, y + dy * u];
        l[0] = at(0.0, 0.0);
        l[1] = at(-0.6, -0.8);
        l[2] = at(-0.8, -1.8);
        l[3] = at(-0.85, -2.9);
        l[4] = at(-0.9, -3.9);
        for (k, base) in [5usize, 9, 13, 17].iter().enumerate() {
            let fx = -0.3 + 0.3 * k as f32;
            l[*base] = at(fx, -2.0);
            l[*base + 1] = at(fx, -2.5);
            l[*base + 2] = at(fx, -2.1);
            l[*base + 3] = at(fx, -1.6);
        }
        if !thumb_up {
            l[2] = at(-0.5, -1.0);
            l[3] = at(-0.1, -1.2);
            l[4] = at(0.3, -1.2);
        }
        HandObs {
            landmarks: l,
            score: 0.9,
        }
    }

    fn auth_face() -> AuthFace {
        AuthFace {
            bbox: [0.4, 0.1, 0.2, 0.25],
            landmarks: [[0.0; 2]; 5],
            score: 0.9,
            yaw: 0.0,
            similarity: Some(0.6),
        }
    }

    #[test]
    fn hand_colour_classes() {
        let f = auth_face();
        let near = hand(true, [0.6, 0.6]);
        assert!(thumbs_up(&near).is_some(), "fixture must be a thumbs-up");
        assert_eq!(classify_hand(&near, Some(&f)), HandClass::Attached);
        // Far to the side: a thumbs-up that does not belong to this face.
        let far = hand(true, [1.2, 0.6]);
        assert_eq!(classify_hand(&far, Some(&f)), HandClass::Detached);
        assert_eq!(
            classify_hand(&hand(false, [0.6, 0.6]), Some(&f)),
            HandClass::Other
        );
        assert_ne!(
            hand_color(HandClass::Attached),
            hand_color(HandClass::Detached)
        );
    }

    #[test]
    fn auth_checklist_and_hold_text() {
        use StepState::*;
        assert_eq!(auth_steps(AuthPhase::Inactive), [Pending; 3]);
        assert_eq!(
            auth_steps(AuthPhase::WaitingForFace),
            [Active, Pending, Pending]
        );
        assert_eq!(auth_steps(AuthPhase::NeedRelease), [Done, Active, Pending]);
        assert_eq!(auth_steps(AuthPhase::Confirming), [Done, Done, Active]);
        assert_eq!(auth_steps(AuthPhase::Authorized), [Done; 3]);
        assert!(hold_text(Hold::ForeignHand).contains("not attached"));
        assert!(phase_hint(AuthPhase::NeedRelease).contains("fist or open hand"));
        assert_eq!(hold_text(Hold::None), "");
        assert_eq!(
            auth_face_color(&auth_face(), 0.45),
            face_color(FaceClass::Owner)
        );
    }

    #[test]
    fn medians_work() {
        assert!(medians(&[]).is_none());
        let m = medians(&[[0.1, 0.2, 0.3], [0.5, 0.6, 0.7], [0.3, 0.4, 0.5]]).unwrap();
        assert_eq!(m, [0.3, 0.4, 0.5]);
    }

    #[test]
    fn idle_decision() {
        assert!(!idle_expired(true, 0.0, 599.0));
        assert!(idle_expired(true, 0.0, 600.0));
        assert!(!idle_expired(false, 0.0, 10_000.0));
    }
}
