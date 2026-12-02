// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Camera worker thread. Owns the (non-Send) `Camera` and the `Pipeline`,
//! pauses the service while it holds the camera, and talks to the UI only
//! through channels. Frames live in memory only and are zeroed after use.

use crate::data;
use crate::logic::{CalStep, Task};
use crate::svc::ServicePause;
use anyhow::{Context as _, Result};
use eframe::egui;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use woc_core::auth::{AuthConfig, AuthFrame, AuthMachine, AuthStatus};
use woc_core::calibration::{seat_roi_from_faces, select_rear_feature, Calibration, RearFeature};
use woc_core::config::Config;
use woc_core::presence::{Assessment, Observation};
use woc_service::pipeline::{FaceDetail, Pipeline};
use woc_vision::{block_grid, estimate_pose, RgbImage};
use woc_win::capture::Camera;

pub const PREVIEW_W: u32 = 320;

pub enum Cmd {
    Start(Task),
    Stop,
    Record(CalStep),
    CalFinish,
    RecordEnroll {
        secs: u64,
    },
    /// Starts (or restarts) a simulated locked session on the auth machine.
    AuthStart,
    Quit,
}

#[derive(Clone, Default)]
pub struct StartInfo {
    pub cfg: Config,
    pub calibrated: bool,
    pub enrolled: bool,
    pub seat_roi: Option<[f32; 4]>,
    pub rear_feature: Option<RearFeature>,
    pub camera_size: (u32, u32),
    pub auth_cfg: Option<AuthConfig>,
    pub hand_model: bool,
}

pub struct Preview {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

pub struct Analysis {
    pub faces: Vec<FaceDetail>,
    pub obs: Observation,
    pub assess: Assessment,
    pub ms: f32,
    pub fps: f32,
}

pub struct AuthAnalysis {
    pub frame: AuthFrame,
    pub status: AuthStatus,
    pub ms: f32,
}

pub struct FrameMsg {
    pub preview: Preview,
    pub analysis: Option<Analysis>,
    pub auth: Option<AuthAnalysis>,
}

pub struct CalOutcome {
    pub cal: Calibration,
    pub rear: Result<(RearFeature, f32), String>,
    pub seated_min: f32,
    pub absent_exit: f32,
}

pub enum Event {
    Starting(String),
    Started(Box<StartInfo>),
    /// Start failed or the camera was lost; the worker is idle again.
    Failed(String),
    Note(String),
    Stopped,
    Progress {
        frac: f32,
        samples: usize,
    },
    StepDone {
        result: Result<String, String>,
    },
    CalOutcome(Result<Box<CalOutcome>, String>),
    EnrollDone(Result<(Vec<Vec<f32>>, u32), String>),
}

pub struct Handle {
    tx: Sender<Cmd>,
    pub events: Receiver<Event>,
    pub frames: Receiver<FrameMsg>,
    join: Option<JoinHandle<()>>,
}

impl Handle {
    pub fn spawn(ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::channel();
        let (ev_tx, events) = mpsc::channel();
        let (fr_tx, frames) = mpsc::sync_channel(2);
        let join = std::thread::Builder::new()
            .name("woc-camera".into())
            .spawn(move || {
                Worker {
                    rx,
                    ev: ev_tx,
                    fr: fr_tx,
                    ctx,
                    pause: None,
                    cam: None,
                    run: None,
                    buf: Vec::new(),
                    pending: None,
                    acc: CalAcc::default(),
                    synth: cfg!(debug_assertions)
                        && std::env::var("WOC_GUI_SYNTH").is_ok_and(|v| v == "1"),
                }
                .main()
            })
            .ok();
        Self {
            tx,
            events,
            frames,
            join,
        }
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }

    /// Releases the camera, restarts the service and ends the thread.
    pub fn shutdown(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

struct Run {
    pipe: Pipeline,
    task: Task,
    cfg: Config,
    auth: Option<AuthMachine>,
    t0: Instant,
    last_analysis_ms: Option<u64>,
    fps_ema: f32,
}

/// Calibration data collected across wizard steps (derived values only).
#[derive(Default)]
struct CalAcc {
    background: Option<Vec<[f32; 3]>>,
    cal: Option<Calibration>,
    seated_min: f32,
    poses: [Vec<[f32; 3]>; 8],
    pose_done: [bool; 8],
    rear: Vec<[f32; 3]>,
}

struct Worker {
    rx: Receiver<Cmd>,
    ev: Sender<Event>,
    fr: SyncSender<FrameMsg>,
    ctx: egui::Context,
    pause: Option<ServicePause>,
    cam: Option<Camera>,
    run: Option<Run>,
    buf: Vec<u8>,
    pending: Option<Cmd>,
    acc: CalAcc,
    /// Debug-only synthetic frames (WOC_GUI_SYNTH=1) for UI testing without a camera.
    synth: bool,
}

/// Nearest-neighbour downscale of packed RGB8 to RGBA8 at about `PREVIEW_W` wide.
pub fn downscale(rgb: &[u8], w: u32, h: u32) -> Preview {
    let s = (w / PREVIEW_W).max(1) as usize;
    let (ow, oh) = (w as usize / s, h as usize / s);
    let mut rgba = Vec::with_capacity(ow * oh * 4);
    for y in 0..oh {
        for x in 0..ow {
            let i = ((y * s) * w as usize + x * s) * 3;
            rgba.extend_from_slice(&[rgb[i], rgb[i + 1], rgb[i + 2], 255]);
        }
    }
    Preview {
        w: ow as u32,
        h: oh as u32,
        rgba,
    }
}

enum RecErr {
    Aborted,
    Camera(String),
}

impl Worker {
    fn lost(e: &anyhow::Error) -> String {
        format!("Camera lost or busy: {e:#}. If the background service could not be paused (run as administrator), it is holding the camera.")
    }

    fn emit(&self, e: Event) {
        let _ = self.ev.send(e);
        self.ctx.request_repaint();
    }

    fn main(mut self) {
        loop {
            let cmd = match self.pending.take() {
                Some(c) => Some(c),
                None if self.run.is_some() => match self.rx.try_recv() {
                    Ok(c) => Some(c),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => break,
                },
                // Idle: block, no polling.
                None => match self.rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => break,
                },
            };
            match cmd {
                Some(Cmd::Quit) => break,
                Some(Cmd::Stop) => {
                    self.release();
                    self.emit(Event::Stopped);
                }
                Some(Cmd::Start(t)) => self.start(t),
                Some(Cmd::Record(step)) => self.record_step(step),
                Some(Cmd::CalFinish) => {
                    let r = self.finish_cal();
                    self.emit(Event::CalOutcome(r));
                }
                Some(Cmd::RecordEnroll { secs }) => self.record_enroll(secs),
                Some(Cmd::AuthStart) => self.auth_start(),
                None => self.live_frame(),
            }
        }
        self.release(); // camera first, then the service restarts
    }

    /// Drops the camera and pipeline, then lets the service resume.
    fn release(&mut self) {
        self.run = None;
        self.cam = None;
        self.buf.fill(0);
        self.buf = Vec::new();
        self.pause = None;
    }

    fn fail(&mut self, msg: String) {
        self.release();
        self.emit(Event::Failed(msg));
    }

    fn start(&mut self, task: Task) {
        if self.run.as_ref().is_some_and(|r| r.task == task) {
            let info = self.run.as_ref().map(|r| self.info(r));
            if let Some(i) = info {
                self.emit(Event::Started(Box::new(i)));
            }
            return;
        }
        self.run = None;
        self.acc = CalAcc::default();
        if self.pause.is_none() {
            self.emit(Event::Starting("Pausing the background service...".into()));
            match ServicePause::new() {
                Ok((p, note)) => {
                    self.pause = Some(p);
                    if let Some(n) = note {
                        self.emit(Event::Note(n));
                    }
                }
                Err(m) => return self.fail(m),
            }
        }
        self.emit(Event::Starting("Loading face models...".into()));
        let secrets = data::load_secrets_lenient();
        let snap = data::load_snapshot(cfg!(debug_assertions));
        let cfg = snap.cfg;
        let with = matches!(task, Task::Live | Task::Auth)
            .then_some(())
            .and(secrets.as_ref());
        let pipe = match Pipeline::load(&data::models_dir(), cfg.clone(), with) {
            Ok(p) => p,
            Err(e) => return self.fail(format!("Could not load models: {e:#}")),
        };
        if self.cam.is_none() && !self.synth {
            self.emit(Event::Starting("Opening the camera...".into()));
            match Camera::open(
                cfg.camera.device.as_deref(),
                cfg.camera.width,
                cfg.camera.height,
                cfg.camera.capture_fps,
            ) {
                Ok(c) => self.cam = Some(c),
                Err(e) => {
                    return self.fail(format!(
                        "Camera busy or unavailable: {e:#}. Another program (or the background service, if it could not be paused) may be using it."
                    ))
                }
            }
        }
        let auth = (task == Task::Auth).then(|| AuthMachine::new(pipe.auth_config()));
        let run = Run {
            pipe,
            task,
            cfg,
            auth,
            t0: Instant::now(),
            last_analysis_ms: None,
            fps_ema: 0.0,
        };
        let info = self.info(&run);
        self.run = Some(run);
        self.emit(Event::Started(Box::new(info)));
    }

    fn info(&self, r: &Run) -> StartInfo {
        let cal = (r.task == Task::Live)
            .then(data::load_secrets_lenient)
            .flatten()
            .and_then(|s| data::parse_calibration(&s.calibration_json));
        StartInfo {
            cfg: r.cfg.clone(),
            calibrated: r.pipe.is_calibrated(),
            enrolled: r.pipe.has_templates(),
            seat_roi: cal.as_ref().map(|c| c.seat_roi),
            rear_feature: cal.and_then(|c| c.rear_feature),
            camera_size: self.cam.as_ref().map_or((0, 0), |c| {
                let (w, h, _) = c.negotiated();
                (w, h)
            }),
            auth_cfg: r.auth.is_some().then(|| r.pipe.auth_config()),
            hand_model: r.pipe.has_hand_model(),
        }
    }

    /// Reads one frame into `buf`.
    fn grab(&mut self) -> Result<(u32, u32)> {
        if self.synth {
            std::thread::sleep(Duration::from_millis(66));
            let (w, h) = (640usize, 480usize);
            self.buf.resize(w * h * 3, 0);
            for i in 0..w * h {
                let px = [(i % w * 255 / w) as u8, (i / w * 255 / h) as u8, 90];
                self.buf[i * 3..i * 3 + 3].copy_from_slice(&px);
            }
            return Ok((w as u32, h as u32));
        }
        let cam = self.cam.as_mut().context("camera closed")?;
        cam.read_frame(&mut self.buf)
    }

    /// Sends the current frame as a preview. Dropped when the UI is behind
    /// rather than queueing memory.
    fn send_frame(&self, w: u32, h: u32, analysis: Option<Analysis>) {
        let preview = downscale(&self.buf, w, h);
        let _ = self.fr.try_send(FrameMsg {
            preview,
            analysis,
            auth: None,
        });
        self.ctx.request_repaint();
    }

    fn live_frame(&mut self) {
        let Some(run) = self.run.as_mut() else {
            // Camera open but no task yet: avoid spinning.
            std::thread::sleep(Duration::from_millis(20));
            return;
        };
        let task = run.task;
        let (w, h) = match self.grab() {
            Ok(x) => x,
            Err(e) => return self.fail(Self::lost(&e)),
        };
        if task == Task::Auth {
            return self.auth_frame(w, h);
        }
        if task != Task::Live {
            return self.send_frame(w, h, None);
        }
        let run = self.run.as_mut().expect("checked above");
        let t = run.t0.elapsed().as_millis() as u64;
        let interval = 1000 / run.cfg.camera.analysis_fps.max(1) as u64;
        if run.last_analysis_ms.is_some_and(|l| t < l + interval) {
            return self.send_frame(w, h, None);
        }
        let began = Instant::now();
        let (obs, faces) = run.pipe.observe(&self.buf, w, h, t);
        let assess = run.pipe.step(&obs);
        let ms = began.elapsed().as_secs_f32() * 1000.0;
        if let Some(l) = run.last_analysis_ms {
            let inst = 1000.0 / (t - l).max(1) as f32;
            run.fps_ema = if run.fps_ema == 0.0 {
                inst
            } else {
                run.fps_ema * 0.8 + inst * 0.2
            };
        }
        run.last_analysis_ms = Some(t);
        let fps = run.fps_ema;
        self.send_frame(
            w,
            h,
            Some(Analysis {
                faces,
                obs,
                assess,
                ms,
                fps,
            }),
        );
    }

    fn auth_start(&mut self) {
        let Some(run) = self.run.as_mut() else { return };
        let t = run.t0.elapsed().as_millis() as u64;
        let mut nonce = [0u8; 8];
        if getrandom::getrandom(&mut nonce).is_err() {
            return;
        }
        run.last_analysis_ms = None;
        if let Some(m) = run.auth.as_mut() {
            m.start_session(t, u64::from_le_bytes(nonce));
        }
    }

    /// One authorization frame, at most every 100 ms.
    fn auth_frame(&mut self, w: u32, h: u32) {
        let Some(run) = self.run.as_mut() else { return };
        let t = run.t0.elapsed().as_millis() as u64;
        if run.last_analysis_ms.is_some_and(|l| t < l + 100) {
            return self.send_frame(w, h, None);
        }
        run.last_analysis_ms = Some(t);
        let began = Instant::now();
        let Ok((frame, _hands)) = run.pipe.auth_frame(&self.buf, w, h, t, true) else {
            return self.send_frame(w, h, None);
        };
        let Some(machine) = run.auth.as_mut() else {
            return;
        };
        let status = machine.step(&frame);
        let ms = began.elapsed().as_secs_f32() * 1000.0;
        let preview = downscale(&self.buf, w, h);
        let _ = self.fr.try_send(FrameMsg {
            preview,
            analysis: None,
            auth: Some(AuthAnalysis { frame, status, ms }),
        });
        self.ctx.request_repaint();
    }

    /// Captures for `secs`, calling `f(pipe, rgb, w, h, t_ms)` per frame.
    fn capture(
        &mut self,
        secs: u64,
        samples: &dyn Fn() -> usize,
        mut f: impl FnMut(&mut Pipeline, &[u8], u32, u32, u64),
    ) -> Result<(), RecErr> {
        let start = Instant::now();
        let mut last_progress = Instant::now() - Duration::from_secs(1);
        while start.elapsed() < Duration::from_secs(secs) {
            match self.rx.try_recv() {
                Ok(c @ (Cmd::Stop | Cmd::Quit | Cmd::Start(_))) => {
                    self.pending = Some(c);
                    return Err(RecErr::Aborted);
                }
                Ok(_) | Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => return Err(RecErr::Aborted),
            }
            let (w, h) = self.grab().map_err(|e| RecErr::Camera(format!("{e:#}")))?;
            self.send_frame(w, h, None);
            let t = start.elapsed().as_millis() as u64;
            if let Some(run) = self.run.as_mut() {
                f(&mut run.pipe, &self.buf, w, h, t);
            }
            if last_progress.elapsed() >= Duration::from_millis(100) {
                last_progress = Instant::now();
                self.emit(Event::Progress {
                    frac: (start.elapsed().as_secs_f32() / secs as f32).min(1.0),
                    samples: samples(),
                });
            }
        }
        Ok(())
    }

    fn rec_failed(&mut self, e: RecErr) {
        match e {
            RecErr::Aborted => {}
            RecErr::Camera(m) => self.fail(format!("Camera lost or busy: {m}")),
        }
    }

    fn record_step(&mut self, step: CalStep) {
        if self.run.as_ref().is_none_or(|r| r.task != Task::Calibrate) {
            return self.emit(Event::StepDone {
                result: Err("Calibration is not active".into()),
            });
        }
        let r = match step {
            CalStep::Empty => self.step_empty(),
            CalStep::Seated => self.step_seated(),
            CalStep::Pose(i) => self.step_pose(i),
            CalStep::Rear => self.step_rear(),
        };
        match r {
            Ok(result) => self.emit(Event::StepDone { result }),
            Err(e) => self.rec_failed(e),
        }
    }

    fn min_score(&self) -> f32 {
        self.run
            .as_ref()
            .map_or(0.8, |r| r.cfg.recognition.min_face_score)
    }

    fn grid_dims() -> (u32, u32) {
        (16, 12)
    }

    fn step_empty(&mut self) -> Result<Result<String, String>, RecErr> {
        let (cols, rows) = Self::grid_dims();
        let mut grids: Vec<Vec<[f32; 3]>> = Vec::new();
        let mut faces_seen = 0u32;
        self.capture(CalStep::Empty.record_secs(), &|| 0, |p, rgb, w, h, _| {
            let img = RgbImage {
                width: w,
                height: h,
                data: rgb,
            };
            if !p
                .detector()
                .detect(&img, 0.7)
                .unwrap_or_default()
                .is_empty()
            {
                faces_seen += 1;
            }
            grids.push(block_grid(&img, cols, rows));
        })?;
        if grids.is_empty() || faces_seen > 0 {
            return Ok(Err(
                "A face was visible during the empty-seat step. Step fully out of view and repeat."
                    .into(),
            ));
        }
        let n = grids.len() as f32;
        let background: Vec<[f32; 3]> = (0..grids[0].len())
            .map(|i| {
                let mut m = [0f32; 3];
                for g in &grids {
                    for k in 0..3 {
                        m[k] += g[i][k] / n;
                    }
                }
                m
            })
            .collect();
        self.acc.background = Some(background);
        self.acc.cal = None;
        Ok(Ok(format!(
            "{} frames, no face visible: background recorded",
            grids.len()
        )))
    }

    fn step_seated(&mut self) -> Result<Result<String, String>, RecErr> {
        let Some(background) = self.acc.background.clone() else {
            return Ok(Err("Complete the empty-seat step first.".into()));
        };
        let (cols, rows) = Self::grid_dims();
        let absent_exit = self
            .run
            .as_ref()
            .map_or(0.15, |r| r.cfg.presence.absent_exit);
        let mut boxes = Vec::new();
        let mut grids = Vec::new();
        self.capture(CalStep::Seated.record_secs(), &|| 0, |p, rgb, w, h, _| {
            let img = RgbImage {
                width: w,
                height: h,
                data: rgb,
            };
            for f in p.detector().detect(&img, 0.7).unwrap_or_default() {
                boxes.push([
                    f.bbox[0] / w as f32,
                    f.bbox[1] / h as f32,
                    f.bbox[2] / w as f32,
                    f.bbox[3] / h as f32,
                ]);
            }
            grids.push(block_grid(&img, cols, rows));
        })?;
        let Some(seat_roi) = seat_roi_from_faces(&boxes) else {
            return Ok(Err(
                "No face detected while seated. Check lighting and that the camera sees you, then repeat.".into(),
            ));
        };
        let cal = Calibration {
            grid_cols: cols,
            grid_rows: rows,
            background,
            seat_roi,
            block_delta: 12.0,
            rear_threshold: None,
            rear_feature: None,
        };
        if let Err(e) = cal.validate() {
            return Ok(Err(e));
        }
        let seated_min = grids
            .iter()
            .map(|g| cal.body_presence(g))
            .fold(1.0, f32::min);
        self.acc.seated_min = seated_min;
        self.acc.cal = Some(cal);
        let weak = if seated_min <= absent_exit {
            " (weak: improve lighting or repeat)"
        } else {
            ""
        };
        Ok(Ok(format!(
            "{} face detections; seated body-presence min {seated_min:.2} (must stay above {absent_exit:.2}){weak}",
            boxes.len()
        )))
    }

    fn step_pose(&mut self, i: usize) -> Result<Result<String, String>, RecErr> {
        let min_score = self.min_score();
        let (mut frames, mut with_face) = (0u32, 0u32);
        let mut feats: Vec<[f32; 3]> = Vec::new();
        self.capture(CalStep::Pose(i).record_secs(), &|| 0, |p, rgb, w, h, _| {
            frames += 1;
            let img = RgbImage {
                width: w,
                height: h,
                data: rgb,
            };
            match p.frame_features(&img, min_score) {
                Ok((f, _)) if !f.is_empty() => with_face += 1,
                Ok((_, Some(v))) => feats.push(v),
                _ => {}
            }
        })?;
        let note = format!(
            "face visible in {with_face}/{frames} frames; {}",
            crate::logic::summary(&feats)
        );
        self.acc.poses[i] = feats;
        self.acc.pose_done[i] = true;
        Ok(Ok(note))
    }

    fn step_rear(&mut self) -> Result<Result<String, String>, RecErr> {
        let min_score = self.min_score();
        let mut rear: Vec<[f32; 3]> = Vec::new();
        let mut with_face = 0u32;
        self.capture(CalStep::Rear.record_secs(), &|| 0, |p, rgb, w, h, _| {
            let img = RgbImage {
                width: w,
                height: h,
                data: rgb,
            };
            match p.frame_features(&img, min_score) {
                Ok((f, _)) if !f.is_empty() => with_face += 1,
                Ok((_, Some(v))) => rear.push(v),
                _ => {}
            }
        })?;
        let note = format!(
            "{} frames without a face, {with_face} with a face; {}",
            rear.len(),
            crate::logic::summary(&rear)
        );
        self.acc.rear = rear;
        Ok(Ok(note))
    }

    fn finish_cal(&mut self) -> Result<Box<CalOutcome>, String> {
        let cal = self
            .acc
            .cal
            .clone()
            .ok_or("Complete the empty-seat and seated steps first.")?;
        if self.acc.pose_done.iter().any(|d| !d) {
            return Err("Complete all look-away steps first.".into());
        }
        let away: Vec<[f32; 3]> = self.acc.poses.iter().flatten().copied().collect();
        let rear = select_rear_feature(&away, &self.acc.rear);
        let absent_exit = self
            .run
            .as_ref()
            .map_or(0.15, |r| r.cfg.presence.absent_exit);
        Ok(Box::new(CalOutcome {
            cal,
            rear,
            seated_min: self.acc.seated_min,
            absent_exit,
        }))
    }

    fn record_enroll(&mut self, secs: u64) {
        const ENROLL_MIN_SCORE: f32 = 0.7;
        const ENROLL_MAX_YAW: f32 = 45.0;
        if self.run.as_ref().is_none_or(|r| r.task != Task::Enroll) {
            return self.emit(Event::EnrollDone(Err("Enrollment is not active".into())));
        }
        let samples = std::cell::RefCell::new(Vec::<Vec<f32>>::new());
        let (mut last, mut multi) = (0u64, 0u32);
        // Rejection reasons, so the user is told what to change.
        let (mut no_face, mut dim, mut turned, mut max_yaw) = (0u32, 0u32, 0u32, 0f32);
        let r = self.capture(secs, &|| samples.borrow().len(), |p, rgb, w, h, t| {
            if t < last + 300 || samples.borrow().len() >= 15 {
                return;
            }
            let img = RgbImage {
                width: w,
                height: h,
                data: rgb,
            };
            let Ok(faces) = p.detector().detect(&img, 0.5) else {
                return;
            };
            if faces.len() > 1 {
                multi += 1;
                return;
            }
            let Some(f) = faces.first() else {
                no_face += 1;
                return;
            };
            if f.score < ENROLL_MIN_SCORE {
                dim += 1;
                return;
            }
            let yaw = estimate_pose(f).yaw.abs();
            if yaw > ENROLL_MAX_YAW {
                turned += 1;
                max_yaw = max_yaw.max(yaw);
                return;
            }
            if let Ok(e) = p.recognizer().embed(&img, f) {
                samples.borrow_mut().push(e.to_vec());
                last = t;
            }
        });
        match r {
            Ok(()) => {
                let samples = samples.into_inner();
                if samples.len() < 5 {
                    let mut why = format!("Only {} usable frames (need 5).", samples.len());
                    if no_face > 0 {
                        why += &format!(" No face found in {no_face} frames - sit in view.");
                    }
                    if dim > 0 {
                        why += &format!(
                            " Face too unclear in {dim} frames - add light in front of you."
                        );
                    }
                    if turned > 0 {
                        why += &format!(" Head turned too far in {turned} frames (up to {max_yaw:.0} deg) - look straight into the camera.");
                    }
                    if multi > 0 {
                        why += &format!(" {multi} frames had more than one face.");
                    }
                    return self.emit(Event::EnrollDone(Err(why)));
                }
                self.emit(Event::EnrollDone(Ok((samples, multi))))
            }
            Err(e) => self.rec_failed(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscale_halves_640() {
        let (w, h) = (640u32, 480u32);
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        rgb[0..3].copy_from_slice(&[1, 2, 3]);
        let p = downscale(&rgb, w, h);
        assert_eq!((p.w, p.h), (320, 240));
        assert_eq!(p.rgba.len(), 320 * 240 * 4);
        assert_eq!(&p.rgba[0..4], &[1, 2, 3, 255]);
        // Small frames are passed through at full size.
        let q = downscale(&[9; 4 * 4 * 3], 4, 4);
        assert_eq!((q.w, q.h), (4, 4));
    }
}
