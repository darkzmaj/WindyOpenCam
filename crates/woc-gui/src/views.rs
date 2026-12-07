// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! The six tabs. All drawing; decisions live in `logic.rs`.

use crate::app::{App, Job, WState};
use crate::logic::{
    auth_face_color, auth_steps, build_app, classify_face, classify_hand, confirm_ms_for,
    face_class_name, face_color, fraction, hand_color, hold_text, move_app, next_step, phase_hint,
    reason_text, settings_errors, state_color, state_text, Phase, Progress, StepState, HAND_BONES,
};
use crate::svc::{self, SvcState};
use crate::worker::Cmd;
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, FontId, Rect, RichText, Sense, Stroke, StrokeKind, Ui,
};
use woc_core::auth::{AuthConfig, AuthStatus, Hold, Phase as AuthPhase};
use woc_core::config::Mode;

const RED: Color32 = Color32::from_rgb(225, 80, 70);
const GREEN: Color32 = Color32::from_rgb(60, 180, 90);
const AMBER: Color32 = Color32::from_rgb(225, 170, 40);

fn dot(ui: &mut Ui, color: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
    ui.painter().circle_filled(r.center(), 6.0, color);
}

fn status_row(ui: &mut Ui, color: Color32, label: &str, value: &str) {
    ui.horizontal(|ui| {
        dot(ui, color);
        ui.label(RichText::new(label).strong());
        ui.label(value);
    });
}

/// Horizontal bar with value fill and labelled threshold marks.
fn meter(ui: &mut Ui, value: f32, max: f32, marks: &[(f32, Color32)], fill: Color32, text: &str) {
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width().min(300.0), 20.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 3.0, Color32::from_gray(40));
    let f = (value / max).clamp(0.0, 1.0);
    p.rect_filled(
        Rect::from_min_size(rect.min, vec2(rect.width() * f, rect.height())),
        3.0,
        fill,
    );
    for (m, c) in marks {
        let x = rect.left() + rect.width() * (m / max).clamp(0.0, 1.0);
        p.line_segment(
            [pos2(x, rect.top()), pos2(x, rect.bottom())],
            Stroke::new(2.0, *c),
        );
    }
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(12.0),
        Color32::WHITE,
    );
}

fn outlined_text(p: &egui::Painter, pos: egui::Pos2, anchor: Align2, text: &str, color: Color32) {
    let font = FontId::proportional(12.0);
    p.text(
        pos + vec2(1.0, 1.0),
        anchor,
        text,
        font.clone(),
        Color32::BLACK,
    );
    p.text(pos, anchor, text, font, color);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Overlay {
    None,
    Live,
    Auth,
}

impl App {
    /// Face boxes and hand skeletons of the authorization view.
    fn draw_auth_overlay(&self, p: &egui::Painter, rect: Rect) {
        let (Some(a), Some(cfg)) = (
            &self.live.auth,
            self.live.info.as_ref().and_then(|i| i.auth_cfg.as_ref()),
        ) else {
            return;
        };
        let at = |x: f32, y: f32| rect.min + vec2(x * rect.width(), y * rect.height());
        for f in &a.frame.faces {
            let col = auth_face_color(f, cfg.match_threshold);
            let r = Rect::from_min_max(
                at(f.bbox[0], f.bbox[1]),
                at(f.bbox[0] + f.bbox[2], f.bbox[1] + f.bbox[3]),
            );
            p.rect_stroke(r, 2.0, Stroke::new(2.5, col), StrokeKind::Inside);
            for l in f.landmarks {
                p.circle_filled(at(l[0], l[1]), 2.5, Color32::from_rgb(120, 230, 255));
            }
            let sim = f.similarity.map_or("-".to_string(), |s| format!("{s:.2}"));
            outlined_text(
                p,
                r.left_top() + vec2(0.0, -2.0),
                Align2::LEFT_BOTTOM,
                &format!("sim {sim}"),
                col,
            );
        }
        for h in &a.frame.hands {
            let strict = self.snap.cfg.authorization.strict;
            let col = hand_color(classify_hand(h, a.frame.faces.first(), strict));
            // Say why a hand is not attributed to the face (shown at the wrist).
            let why = match a.frame.faces.first() {
                None => Some("face not visible while your hand is up"),
                Some(_) if !strict => None,
                Some(f) => woc_core::auth::association_issue(h, f),
            };
            if let Some(why) = why {
                let w = h.landmarks[0];
                outlined_text(
                    p,
                    at(w[0], w[1]) + vec2(0.0, 6.0),
                    Align2::CENTER_TOP,
                    why,
                    Color32::from_rgb(255, 170, 60),
                );
            }
            for (i, j) in HAND_BONES {
                let (u, v) = (h.landmarks[i], h.landmarks[j]);
                p.line_segment([at(u[0], u[1]), at(v[0], v[1])], Stroke::new(2.0, col));
            }
            for l in h.landmarks {
                p.circle_filled(at(l[0], l[1]), 3.0, col);
            }
        }
    }

    /// Shows camera state; returns true when frames are flowing.
    fn camera_header(&mut self, ui: &mut Ui) -> bool {
        match self.wstate.clone() {
            WState::Running => {
                if let Some(n) = &self.note {
                    ui.weak(n);
                }
                true
            }
            WState::Starting(m) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(m);
                });
                false
            }
            WState::Failed(m) => {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.colored_label(RED, RichText::new("Camera unavailable").strong().size(18.0));
                    ui.label(m);
                    if let Some(n) = &self.note {
                        ui.weak(n);
                    }
                    if ui.button("Retry").clicked() {
                        self.cur_task = None; // next pass restarts the worker
                    }
                });
                false
            }
            WState::Idle | WState::Stopping => {
                ui.label("Camera idle.");
                false
            }
        }
    }

    /// Draws the preview texture; with `overlays`, the pipeline annotations.
    fn draw_preview(&self, ui: &mut Ui, width: f32, overlay: Overlay) {
        let Some(tex) = &self.live.tex else { return };
        let ts = tex.resolution_vec2();
        let size = vec2(width, width * ts.y / ts.x);
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let p = ui.painter_at(rect);
        p.image(
            tex.id(),
            rect,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        if overlay == Overlay::None {
            return;
        }
        let at = |x: f32, y: f32| rect.min + vec2(x * rect.width(), y * rect.height());
        let nrect = |b: [f32; 4]| Rect::from_min_max(at(b[0], b[1]), at(b[0] + b[2], b[1] + b[3]));
        if overlay == Overlay::Auth {
            self.draw_auth_overlay(&p, rect);
            return;
        }
        if let Some(r) = self.live.info.as_ref().and_then(|i| i.seat_roi) {
            p.rect_stroke(
                nrect(r),
                2.0,
                Stroke::new(1.5, Color32::from_rgb(80, 180, 255)),
                StrokeKind::Inside,
            );
            outlined_text(
                &p,
                nrect(r).left_bottom() + vec2(4.0, -4.0),
                Align2::LEFT_BOTTOM,
                "seat",
                Color32::from_rgb(80, 180, 255),
            );
        }
        let (Some(a), Some(info)) = (&self.live.analysis, &self.live.info) else {
            return;
        };
        if a.faces.is_empty() {
            if let Some(h) = self.live.last_head {
                p.rect_stroke(
                    nrect(h),
                    2.0,
                    Stroke::new(1.5, Color32::from_rgb(200, 120, 255)),
                    StrokeKind::Inside,
                );
                outlined_text(
                    &p,
                    nrect(h).left_top() + vec2(2.0, 2.0),
                    Align2::LEFT_TOP,
                    "last head",
                    Color32::from_rgb(200, 120, 255),
                );
            }
        }
        for f in &a.faces {
            let class = classify_face(f, &info.cfg.recognition);
            let col = face_color(class);
            let r = nrect(f.bbox);
            p.rect_stroke(r, 2.0, Stroke::new(2.5, col), StrokeKind::Inside);
            for l in f.landmarks {
                p.circle_filled(at(l[0], l[1]), 2.5, Color32::from_rgb(120, 230, 255));
            }
            let sim = f.similarity.map_or("-".to_string(), |s| format!("{s:.2}"));
            outlined_text(
                &p,
                r.left_top() + vec2(0.0, -2.0),
                Align2::LEFT_BOTTOM,
                &format!("{} s{:.2} sim {sim}", face_class_name(class), f.score),
                col,
            );
            outlined_text(
                &p,
                r.left_bottom() + vec2(0.0, 2.0),
                Align2::LEFT_TOP,
                &format!("yaw {:+.0} pitch {:+.0}", f.yaw, f.pitch),
                col,
            );
        }
    }

    // ------------------------------------------------------------ Overview

    pub fn overview_ui(&mut self, ui: &mut Ui) {
        ui.heading("Overview");
        let running = match &self.svc {
            SvcState::Running => Some(true),
            SvcState::Stopped | SvcState::NotInstalled => Some(false),
            _ => None,
        };
        let prog = Progress {
            set_up: true,
            service_running: running,
            camera_found: (self.busy == 0 || self.camera.is_some())
                .then_some(self.camera.is_some()),
            calibrated: self.snap.calibrated(),
            enrolled: self.snap.templates > 0,
            mode: self.snap.cfg.mode,
        };
        ui.add_space(6.0);
        egui::Frame::group(ui.style())
            .fill(Color32::from_rgb(30, 60, 100))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("What to do next")
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.label(
                    RichText::new(next_step(&prog))
                        .size(16.0)
                        .color(Color32::WHITE),
                );
            });
        ui.add_space(10.0);
        if let Some(w) = &self.snap.warning {
            ui.colored_label(AMBER, w);
        }
        egui::Frame::group(ui.style()).show(ui, |ui| {
            let (c, t) = match &self.svc {
                SvcState::Running => (GREEN, "running".to_string()),
                SvcState::Stopped => (RED, "stopped".into()),
                SvcState::Transitioning => (AMBER, "starting/stopping".into()),
                SvcState::NotInstalled => (RED, "not installed".into()),
                SvcState::Unknown(e) => (AMBER, format!("unknown ({e})")),
            };
            status_row(ui, c, "Background service", &t);
            let cam = match &self.camera {
                Some(n) => (GREEN, n.clone()),
                None if self.busy > 0 => (AMBER, "checking...".into()),
                None => (RED, "no camera found".into()),
            };
            ui.horizontal(|ui| {
                status_row(ui, cam.0, "Camera", &cam.1);
                if ui.small_button("Refresh").clicked() {
                    self.refresh_camera();
                }
                // The pinned camera is gone (replaced/unplugged): offer to pin the connected one.
                if self.camera.is_none() && self.busy == 0 && ui.button("Use new camera").clicked()
                {
                    self.spawn_job(Job::Repin, || {
                        let name = crate::data::repin_camera()?;
                        Ok(format!(
                            "Camera pinned: {name}. Now recalibrate and re-enroll."
                        ))
                    });
                }
            });
            let cal = self.snap.calibrated();
            status_row(
                ui,
                if cal { GREEN } else { AMBER },
                "Calibrated",
                if cal {
                    "yes"
                } else {
                    "no - open the Calibration tab"
                },
            );
            let n = self.snap.templates;
            status_row(
                ui,
                if n > 0 { GREEN } else { AMBER },
                "Face enrolled",
                &if n > 0 {
                    format!("yes ({n} templates, no images stored)")
                } else {
                    "no - open the Enrollment tab".into()
                },
            );
            if self.snap.cfg.owner_sid.is_none() {
                status_row(
                    ui,
                    AMBER,
                    "Owner account",
                    "not recorded: any user is monitored, startup apps disabled",
                );
            }
        });
        ui.add_space(10.0);
        self.mode_ui(ui);
    }

    fn mode_ui(&mut self, ui: &mut Ui) {
        let mode = self.snap.cfg.mode;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(RichText::new("Mode").strong());
            let (txt, col) = match mode {
                Mode::Diagnostic => ("DIAGNOSTIC - decisions are shown but Windows is never locked", AMBER),
                Mode::Enforce => ("ENFORCE - Windows locks when a lock decision is confirmed", GREEN),
            };
            ui.colored_label(col, RichText::new(txt).size(16.0));
            ui.add_space(6.0);
            let idle = self.busy == 0 && self.snap.cfg_ok;
            match mode {
                Mode::Diagnostic => {
                    let cal = self.snap.calibrated();
                    if !cal {
                        ui.colored_label(AMBER, "Enforce needs calibration first.");
                    }
                    if !self.confirm_enforce {
                        if ui.add_enabled(cal && idle, egui::Button::new("Switch to Enforce...")).clicked() {
                            self.confirm_enforce = true;
                        }
                    } else {
                        ui.label("Enforce makes the service lock this PC (Win+L) when you turn fully around, leave the seat, an unknown person sits in front, or the camera disappears. It never unlocks Windows. Check Live view in Diagnostic mode first: every \"WOULD LOCK\" there is a real lock in Enforce mode.");
                        ui.horizontal(|ui| {
                            if ui.add_enabled(idle, egui::Button::new("Yes, enforce")).clicked() {
                                self.confirm_enforce = false;
                                self.change_mode(Mode::Enforce);
                            }
                            if ui.button("Cancel").clicked() {
                                self.confirm_enforce = false;
                            }
                        });
                    }
                }
                Mode::Enforce => {
                    if ui.add_enabled(idle, egui::Button::new("Switch back to Diagnostic")).clicked() {
                        self.change_mode(Mode::Diagnostic);
                    }
                }
            }
        });
    }

    fn change_mode(&mut self, mode: Mode) {
        let restart = self.can_restart();
        self.spawn_job(Job::Mode, move || {
            crate::data::set_mode(mode)?;
            if restart {
                svc::restart()?;
            }
            Ok(format!(
                "Mode set to {mode:?}{}",
                if restart { "; service restarted" } else { "" }
            ))
        });
    }

    // ------------------------------------------------------------ Live view

    pub fn live_ui(&mut self, ui: &mut Ui) {
        ui.heading("Live view");
        if !self.camera_header(ui) {
            return;
        }
        let (Some(info), tex) = (self.live.info.clone(), self.live.tex.is_some()) else {
            return;
        };
        if !tex {
            ui.label("Waiting for the first frame...");
            return;
        }
        self.banner_ui(ui);
        ui.add_space(8.0);
        let side = 310.0;
        let avail = ui.available_width();
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                self.draw_preview(ui, (avail - side - 24.0).clamp(320.0, 800.0), Overlay::Live)
            });
            ui.vertical(|ui| {
                ui.set_width(side);
                self.side_panel(ui, &info);
            });
        });
        ui.add_space(4.0);
        ui.weak("Green: owner   Yellow: unverified   Red: confident unknown   Grey: outside seat   Blue: seat region   Purple: last head");
    }

    fn banner_ui(&mut self, ui: &mut Ui) {
        let (state, lock_recent) = match &self.live.analysis {
            Some(a) => (
                Some(a.assess.state),
                self.live.lock.filter(|(_, t)| self.now - t < 10.0),
            ),
            None => (None, None),
        };
        let (text, col) = match state {
            Some(s) => (state_text(s), state_color(s)),
            None => ("Analysing...", Color32::from_gray(70)),
        };
        egui::Frame::new().fill(col).corner_radius(6.0).inner_margin(12.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).size(28.0).strong().color(Color32::WHITE));
            let enforce = self.live.info.as_ref().is_some_and(|i| i.cfg.mode == Mode::Enforce);
            ui.label(RichText::new(if enforce {
                "Mode: ENFORCE (paused while this window uses the camera: nothing is locked from here)"
            } else {
                "Mode: DIAGNOSTIC (nothing is locked)"
            }).color(Color32::from_white_alpha(200)));
        });
        if let Some((r, _)) = lock_recent {
            ui.add_space(4.0);
            egui::Frame::new()
                .fill(Color32::from_rgb(180, 30, 30))
                .corner_radius(6.0)
                .inner_margin(10.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(format!("WOULD LOCK: {}", reason_text(r)))
                            .size(24.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                });
        }
    }

    fn side_panel(&mut self, ui: &mut Ui, info: &crate::worker::StartInfo) {
        let p = &info.cfg.presence;
        ui.label(
            RichText::new(format!(
                "{} | {}",
                if info.calibrated {
                    "calibrated"
                } else {
                    "NOT calibrated"
                },
                if info.enrolled {
                    "face enrolled"
                } else {
                    "NO face enrolled"
                }
            ))
            .color(if info.calibrated && info.enrolled {
                GREEN
            } else {
                AMBER
            }),
        );
        let Some(a) = &self.live.analysis else { return };
        ui.add_space(6.0);
        ui.label(RichText::new("Body presence").strong());
        meter(
            ui,
            a.obs.body_presence,
            1.0,
            &[(p.absent_enter, RED), (p.absent_exit, GREEN)],
            Color32::from_rgb(70, 120, 190),
            &format!(
                "{:.2}   (absent < {:.2}, present > {:.2})",
                a.obs.body_presence, p.absent_enter, p.absent_exit
            ),
        );
        ui.add_space(6.0);
        let feat = info
            .rear_feature
            .map_or("none (rear detection off)", |f| match f {
                woc_core::calibration::RearFeature::Skin => "skin in head box",
                woc_core::calibration::RearFeature::WeakFace => "weak face score",
                woc_core::calibration::RearFeature::ExitYaw => "exit yaw",
            });
        ui.label(RichText::new(format!("Rear evidence - {feat}")).strong());
        match a.obs.rear_evidence {
            Some(v) => meter(
                ui,
                v,
                1.0,
                &[(p.rear_threshold, RED)],
                Color32::from_rgb(160, 100, 190),
                &format!("{v:.2}   (rear at <= {:.2})", p.rear_threshold),
            ),
            None => {
                ui.weak(format!(
                    "n/a (a face is visible or no head seen yet); threshold {:.2}",
                    p.rear_threshold
                ));
            }
        }
        ui.add_space(6.0);
        let confirm = confirm_ms_for(a.assess.state, p);
        ui.label(RichText::new("Time held toward lock").strong());
        match confirm {
            Some(c) => meter(
                ui,
                fraction(a.assess.held_ms, c),
                1.0,
                &[],
                AMBER,
                &format!("{} / {} ms", a.assess.held_ms.min(c), c),
            ),
            None => {
                ui.weak("no lock condition running");
            }
        }
        ui.add_space(6.0);
        ui.label(format!(
            "Analysis: {:.1} fps, {:.0} ms per frame ({}x{} camera)",
            a.fps, a.ms, info.camera_size.0, info.camera_size.1
        ));
        ui.label(format!(
            "Owner visible: {}   Body present: {}",
            yn(a.assess.owner_visible),
            yn(a.assess.body_present)
        ));
        ui.label(format!(
            "Match threshold {:.2}, unknown below {:.2}",
            info.cfg.recognition.match_threshold, info.cfg.recognition.unknown_threshold
        ));
        ui.add_space(6.0);
        ui.label(RichText::new(format!("Faces ({})", a.faces.len())).strong());
        for f in &a.faces {
            let c = classify_face(f, &info.cfg.recognition);
            ui.colored_label(
                face_color(c),
                format!(
                    "{}: yaw {:+.0} pitch {:+.0} score {:.2} sim {}",
                    face_class_name(c),
                    f.yaw,
                    f.pitch,
                    f.score,
                    f.similarity.map_or("-".into(), |s| format!("{s:.2}"))
                ),
            );
        }
        ui.add_space(6.0);
        ui.label(RichText::new("Recent events").strong());
        for h in &self.live.history {
            ui.label(RichText::new(h).monospace().size(11.0));
        }
    }

    // ------------------------------------------------------------ Calibration

    pub fn calibration_ui(&mut self, ui: &mut Ui) {
        ui.heading("Calibration");
        if !self.camera_header(ui) {
            return;
        }
        let now = self.now;
        // Countdown elapsed: start recording.
        if let Some(step) = self.cal.wiz.tick(now) {
            self.cal.progress = 0.0;
            if let Some(w) = &self.worker {
                w.send(Cmd::Record(step));
            }
        }
        if self.cal.wiz.phase.remaining(now).is_some() || self.cal.wiz.phase == Phase::Recording {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(250.0);
                ui.label(RichText::new("Steps").strong());
                let w = &self.cal.wiz;
                for (i, s) in w.steps.iter().enumerate() {
                    let col = if w.notes[i].is_some() {
                        GREEN
                    } else if i == w.idx && w.started && !w.finished {
                        AMBER
                    } else {
                        Color32::from_gray(110)
                    };
                    ui.horizontal(|ui| {
                        dot(ui, col);
                        ui.label(format!("{}. {}", i + 1, s.title()));
                    });
                    if let Some(n) = &w.notes[i] {
                        ui.label(RichText::new(n).small().weak());
                    }
                }
                ui.add_space(8.0);
                self.draw_preview(ui, 240.0, Overlay::None);
            });
            ui.vertical(|ui| self.cal_main(ui));
        });
    }

    fn cal_main(&mut self, ui: &mut Ui) {
        let now = self.now;
        let w = &mut self.cal.wiz;
        if !w.started {
            ui.label(RichText::new("Guided calibration").size(26.0).strong());
            ui.label("You will leave the seat, sit normally, look at other places, and finally turn around. Each step shows what to do and counts down before recording. Only coarse derived values are stored, never images.");
            ui.add_space(8.0);
            if ui
                .button(RichText::new("Start calibration").size(18.0))
                .clicked()
            {
                w.start();
            }
            return;
        }
        if w.finished {
            self.cal_summary(ui);
            return;
        }
        let step = w.step();
        ui.label(
            RichText::new(format!(
                "Step {} of {}: {}",
                w.idx + 1,
                w.steps.len(),
                step.title()
            ))
            .size(26.0)
            .strong(),
        );
        ui.add_space(4.0);
        ui.label(RichText::new(step.instruction()).size(20.0));
        ui.add_space(12.0);
        match w.phase {
            Phase::Ready => {
                if ui
                    .button(RichText::new("Start this step").size(18.0))
                    .clicked()
                {
                    w.begin(now);
                }
            }
            Phase::Countdown { .. } => {
                let r = w.phase.remaining(now).unwrap_or(0.0);
                ui.label(
                    RichText::new(format!("{}", r.ceil() as i64))
                        .size(72.0)
                        .strong()
                        .color(AMBER),
                );
                ui.label("Get into position...");
            }
            Phase::Recording => {
                ui.label(
                    RichText::new("RECORDING - hold the pose")
                        .size(24.0)
                        .strong()
                        .color(RED),
                );
                ui.add(
                    egui::ProgressBar::new(self.cal.progress)
                        .desired_width(360.0)
                        .show_percentage(),
                );
            }
            Phase::Review { ok } => {
                if ok {
                    if let Some(n) = &w.notes[w.idx] {
                        ui.colored_label(GREEN, n);
                    }
                    let last = w.idx + 1 == w.steps.len();
                    if ui
                        .button(RichText::new(if last { "Finish" } else { "Next step" }).size(18.0))
                        .clicked()
                    {
                        w.advance();
                        if w.finished {
                            self.cal.finishing = true;
                            if let Some(h) = &self.worker {
                                h.send(Cmd::CalFinish);
                            }
                        }
                    }
                    if ui.small_button("Repeat this step").clicked() {
                        w.retry();
                    }
                } else {
                    if let Some(e) = &self.cal.error {
                        ui.colored_label(RED, e);
                    }
                    if ui.button(RichText::new("Try again").size(18.0)).clicked() {
                        w.retry();
                    }
                }
            }
        }
    }

    fn cal_summary(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Calibration result").size(26.0).strong());
        if self.cal.finishing {
            ui.spinner();
            return;
        }
        if let Some(e) = &self.cal.error {
            ui.colored_label(RED, e);
        }
        let Some(o) = self.cal.outcome.as_ref() else {
            if ui.button("Start over").clicked() {
                self.cal = Default::default();
            }
            return;
        };
        ui.label(format!(
            "Seat region: x {:.2} y {:.2} w {:.2} h {:.2}",
            o.cal.seat_roi[0], o.cal.seat_roi[1], o.cal.seat_roi[2], o.cal.seat_roi[3]
        ));
        let weak = o.seated_min <= o.absent_exit;
        ui.colored_label(
            if weak { AMBER } else { GREEN },
            format!(
                "Seated body presence min {:.2} (must stay above {:.2})",
                o.seated_min, o.absent_exit
            ),
        );
        if weak {
            ui.colored_label(AMBER, "Seated presence is weak: absence detection may misfire. Improve lighting or repeat.");
        }
        let rear = o.rear.clone();
        match &rear {
            Ok((f, t)) => {
                ui.colored_label(
                    GREEN,
                    format!("Rear-facing signal: {f:?}, threshold {t:.3}"),
                );
            }
            Err(e) => {
                ui.colored_label(AMBER, format!("WARNING: {e}"));
            }
        }
        ui.add_space(10.0);
        let cal = o.cal.clone();
        ui.horizontal(|ui| {
            let can = !self.cal.saved && self.busy == 0;
            if ui.add_enabled(can, egui::Button::new(RichText::new("Save calibration").size(18.0))).clicked() {
                let rear = rear.ok();
                self.spawn_job(Job::CalSave, move || {
                    crate::data::save_calibration(&cal, rear)?;
                    Ok("Calibration saved (derived values only). The service restarts when you leave the camera tabs.".into())
                });
            }
            if ui.button("Start over").clicked() {
                self.cal = Default::default();
            }
        });
        if self.cal.saved {
            ui.colored_label(GREEN, "Saved. Verify in Live view.");
        }
    }

    // ------------------------------------------------------------ Enrollment

    pub fn enrollment_ui(&mut self, ui: &mut Ui) {
        ui.heading("Enrollment");
        if !self.camera_header(ui) {
            return;
        }
        let now = self.now;
        if self.enroll.phase.tick(now) {
            self.enroll.progress = 0.0;
            self.enroll.samples = 0;
            self.enroll.multi = 0;
            if let Some(w) = &self.worker {
                w.send(Cmd::RecordEnroll { secs: 8 });
            }
        }
        if self.enroll.phase.remaining(now).is_some() || self.enroll.phase == Phase::Recording {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| self.draw_preview(ui, 380.0, Overlay::None));
            ui.vertical(|ui| self.enroll_main(ui));
        });
    }

    fn enroll_main(&mut self, ui: &mut Ui) {
        let now = self.now;
        let n = self.snap.templates;
        ui.label(
            RichText::new(if n > 0 {
                format!("Face enrolled ({n} templates)")
            } else {
                "No face enrolled".to_string()
            })
            .size(20.0)
            .strong(),
        );
        ui.add_space(6.0);
        match self.enroll.phase {
            Phase::Ready => {
                ui.label(RichText::new("Sit alone, look straight INTO THE CAMERA lens, and move your head very slightly.").size(18.0));
                ui.label("About 8 seconds. Only 128-number embeddings are stored, never images.");
                ui.add_space(6.0);
                if ui
                    .button(RichText::new("Start enrollment").size(18.0))
                    .clicked()
                {
                    self.enroll.result = None;
                    self.enroll.saved = false;
                    self.enroll.phase.begin(now, 3.0);
                }
            }
            Phase::Countdown { .. } => {
                let r = self.enroll.phase.remaining(now).unwrap_or(0.0);
                ui.label(
                    RichText::new(format!("{}", r.ceil() as i64))
                        .size(72.0)
                        .strong()
                        .color(AMBER),
                );
            }
            Phase::Recording => {
                ui.label(
                    RichText::new("RECORDING - look at the screen, move slightly")
                        .size(22.0)
                        .strong()
                        .color(RED),
                );
                ui.add(
                    egui::ProgressBar::new(self.enroll.progress)
                        .desired_width(360.0)
                        .show_percentage(),
                );
                ui.label(format!("Samples: {} / 15", self.enroll.samples));
            }
            Phase::Review { .. } => self.enroll_result(ui),
        }
        ui.add_space(14.0);
        ui.separator();
        ui.label(RichText::new("Forget face").strong());
        ui.checkbox(
            &mut self.enroll.forget_confirm,
            "Delete the enrolled face templates",
        );
        if ui
            .add_enabled(
                self.enroll.forget_confirm && n > 0 && self.busy == 0,
                egui::Button::new("Forget face"),
            )
            .clicked()
        {
            self.enroll.forget_confirm = false;
            let restart = self.can_restart();
            self.spawn_job(Job::Forget, move || {
                crate::data::forget_face()?;
                if restart {
                    svc::restart()?;
                }
                Ok("Face templates deleted.".into())
            });
        }
    }

    fn enroll_result(&mut self, ui: &mut Ui) {
        let multi = self.enroll.multi;
        match &self.enroll.result {
            Some(Ok(s)) => {
                ui.colored_label(
                    GREEN,
                    format!(
                        "{} samples captured and consistent with each other.",
                        s.len()
                    ),
                );
                if multi > 0 {
                    ui.weak(format!(
                        "{multi} frames with more than one face were ignored."
                    ));
                }
                let samples = s.clone();
                ui.horizontal(|ui| {
                    if ui.add_enabled(!self.enroll.saved && self.busy == 0, egui::Button::new(RichText::new("Save enrollment").size(18.0))).clicked() {
                        self.spawn_job(Job::EnrollSave, move || {
                            crate::data::save_enrollment(samples)?;
                            Ok("Face enrolled (embeddings only). The service restarts when you leave the camera tabs.".into())
                        });
                    }
                    if ui.button("Redo").clicked() {
                        self.enroll.phase = Phase::Ready;
                        self.enroll.result = None;
                    }
                });
                if self.enroll.saved {
                    ui.colored_label(
                        GREEN,
                        "Saved. Verify in Live view: your face box should turn green.",
                    );
                }
            }
            Some(Err(e)) => {
                ui.colored_label(RED, format!("Enrollment not usable: {e}"));
                if multi > 0 {
                    ui.weak(format!("{multi} frames had more than one face."));
                }
                if ui.button(RichText::new("Try again").size(18.0)).clicked() {
                    self.enroll.phase = Phase::Ready;
                    self.enroll.result = None;
                }
            }
            None => {}
        }
    }

    // ------------------------------------------------------------ Settings

    pub fn settings_ui(&mut self, ui: &mut Ui) {
        ui.heading("Settings");
        if !self.snap.cfg_ok {
            ui.colored_label(
                RED,
                "The current config could not be loaded, so editing is disabled.",
            );
            if let Some(w) = &self.snap.warning {
                ui.label(w);
            }
            return;
        }
        let calibrated = self.snap.calibrated();
        let s = &mut self.settings;
        let c = &mut s.draft;
        fn ms(ui: &mut Ui, label: &str, v: &mut u64, r: std::ops::RangeInclusive<u64>, tip: &str) {
            ui.label(label).on_hover_text(tip);
            ui.add(egui::DragValue::new(v).range(r).suffix(" ms").speed(10.0));
            ui.end_row();
        }
        fn f(ui: &mut Ui, label: &str, v: &mut f32, r: std::ops::RangeInclusive<f32>, tip: &str) {
            ui.label(label).on_hover_text(tip);
            ui.add(
                egui::DragValue::new(v)
                    .range(r)
                    .speed(0.005)
                    .fixed_decimals(2),
            );
            ui.end_row();
        }
        ui.collapsing("Camera", |ui| {
            egui::Grid::new("camera").num_columns(2).show(ui, |ui| {
                ui.label("Analysis rate (fps)")
                    .on_hover_text("Frames analysed per second. Higher = smoother tracking and faster reactions, more CPU");
                ui.add(egui::DragValue::new(&mut c.camera.analysis_fps).range(1..=30));
                ui.end_row();
                ui.label("Capture rate (fps)").on_hover_text("Rate requested from the camera; must be >= analysis rate");
                ui.add(egui::DragValue::new(&mut c.camera.capture_fps).range(1..=60));
                ui.end_row();
            });
        });
        ui.collapsing("Key presence", |ui| {
            ui.checkbox(&mut c.presence.leave_only, "Lock only when I am fully out of camera view")
                .on_hover_text("Locks only when no face is visible and the seat no longer looks like you. Ignores head turns, unmatched faces, camera loss and the after-unlock check");
            egui::Grid::new("presence").num_columns(2).show(ui, |ui| {
                let p = &mut c.presence;
                ms(
                    ui,
                    "Gone after no face for",
                    &mut p.no_face_ms,
                    2_000..=600_000,
                    "Lock-only-when-not-in-view mode: no face visible at all for this long locks",
                );
                f(
                    ui,
                    "Seat change counted as gone",
                    &mut p.gone_change,
                    0.05..=1.0,
                    "How different the seat must look compared with when you were last seen. Looking away changes little; higher = fewer false locks",
                );
                ms(
                    ui,
                    "Rear-facing confirm",
                    &mut p.rear_confirm_ms,
                    300..=10_000,
                    "How long a turned-around head must be held before locking",
                );
                ms(
                    ui,
                    "Empty seat confirm",
                    &mut p.absent_confirm_ms,
                    300..=60_000,
                    "How long the seat must be empty before locking",
                );
                f(
                    ui,
                    "Absent below",
                    &mut p.absent_enter,
                    0.0..=1.0,
                    "Body presence below this = seat empty",
                );
                f(
                    ui,
                    "Present above",
                    &mut p.absent_exit,
                    0.0..=1.0,
                    "Body presence above this = seat occupied",
                );
                f(
                    ui,
                    "Face counts as present from",
                    &mut p.presence_face_score,
                    0.2..=1.0,
                    "Detector confidence at which a (lowered or partly hidden) face still counts as you being there. Lower = fewer locks when looking down",
                );
                f(
                    ui,
                    "Rear threshold",
                    &mut p.rear_threshold,
                    0.0..=1.0,
                    "Set by calibration; 0 disables rear detection",
                );
                ms(
                    ui,
                    "Uncertainty timeout",
                    &mut p.uncertain_max_ms,
                    5_000..=3_600_000,
                    "Body present but no face and not rear-facing for this long locks",
                );
                ms(
                    ui,
                    "Camera failure",
                    &mut p.camera_fail_ms,
                    1_000..=600_000,
                    "No frames for this long counts as camera unavailable",
                );
                ms(
                    ui,
                    "Intruder confirm",
                    &mut p.intruder_confirm_ms,
                    300..=60_000,
                    "Confident unknown frontal face for this long locks",
                );
            });
        });
        ui.collapsing("Recognition", |ui| {
            egui::Grid::new("recog").num_columns(2).show(ui, |ui| {
                let r = &mut c.recognition;
                f(
                    ui,
                    "Match threshold",
                    &mut r.match_threshold,
                    0.0..=1.0,
                    "Similarity at or above = owner",
                );
                f(
                    ui,
                    "Unknown below",
                    &mut r.unknown_threshold,
                    0.0..=1.0,
                    "Similarity below = confidently someone else",
                );
                f(
                    ui,
                    "Frontal max yaw",
                    &mut r.frontal_max_yaw,
                    5.0..=60.0,
                    "Identity is only checked within this head angle (degrees)",
                );
                f(
                    ui,
                    "Min face score",
                    &mut r.min_face_score,
                    0.0..=1.0,
                    "Detector confidence for a confident face",
                );
            });
        });
        ui.collapsing("Authorization (thumbs-up)", |ui| {
            ui.checkbox(&mut c.authorization.enabled, "Enable thumbs-up authorization while Windows is locked");
            ui.label(RichText::new("Runs face + liveness + fresh thumbs-up check while Windows is locked; camera stays on while locked; diagnostic only - Windows unlock still uses your PIN.").weak());
        });
        ui.collapsing("After Windows unlock", |ui| {
            egui::Grid::new("unlock").num_columns(2).show(ui, |ui| {
                let u = &mut c.post_unlock;
                ui.label("Verify owner after unlock");
                ui.checkbox(&mut u.enabled, "");
                ui.end_row();
                ms(
                    ui,
                    "Window",
                    &mut u.window_ms,
                    2_000..=120_000,
                    "Owner must be recognised within this time or the PC re-locks",
                );
                ui.label("Require thumbs-up after unlock").on_hover_text(
                    "Owner face AND a fresh thumbs-up within the window, or the PC re-locks",
                );
                ui.checkbox(&mut u.require_thumbs_up, "");
                ui.end_row();
                ui.label("Max consecutive re-locks");
                ui.add(egui::DragValue::new(&mut u.max_relocks).range(1..=10));
                ui.end_row();
            });
        });
        ui.collapsing("Startup apps", |ui| {
            let mut remove = None;
            let mut mv = None;
            let n = c.startup.len();
            for (i, a) in c.startup.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut a.enabled, "");
                    ui.label(RichText::new(&a.name).strong());
                    ui.label(a.path.display().to_string());
                    if ui
                        .add_enabled(i > 0, egui::Button::new("Up").small())
                        .clicked()
                    {
                        mv = Some((i, true));
                    }
                    if ui
                        .add_enabled(i + 1 < n, egui::Button::new("Down").small())
                        .clicked()
                    {
                        mv = Some((i, false));
                    }
                    if ui.small_button("Remove").clicked() {
                        remove = Some(i);
                    }
                });
                if a.validate().is_err() || !a.path.is_file() {
                    ui.colored_label(RED, "  path invalid or missing");
                }
            }
            if let Some((i, up)) = mv {
                move_app(&mut c.startup, i, up);
            }
            if let Some(i) = remove {
                c.startup.remove(i);
                move_app(&mut c.startup, 0, true);
            }
            if c.startup.is_empty() {
                ui.weak("No startup apps.");
            }
            ui.separator();
            ui.label("Add app (launched for the owner account after logon):");
            egui::Grid::new("addapp").num_columns(2).show(ui, |ui| {
                ui.label("Name");
                ui.text_edit_singleline(&mut s.new_name);
                ui.end_row();
                ui.label("Path to .exe");
                ui.add(egui::TextEdit::singleline(&mut s.new_path).desired_width(380.0));
                ui.end_row();
                ui.label("Arguments");
                ui.text_edit_singleline(&mut s.new_args);
                ui.end_row();
            });
            if ui.button("Add").clicked() {
                let exists = std::path::Path::new(s.new_path.trim().trim_matches('"')).is_file();
                match build_app(&s.new_name, &s.new_path, &s.new_args, &c.startup, exists) {
                    Ok(app) => {
                        c.startup.push(app);
                        s.new_name.clear();
                        s.new_path.clear();
                        s.new_args.clear();
                        s.add_err = None;
                    }
                    Err(e) => s.add_err = Some(e),
                }
            }
            if let Some(e) = &s.add_err {
                ui.colored_label(RED, e);
            }
        });
        let errors = settings_errors(&s.draft, calibrated);
        let dirty = s.draft != s.base;
        ui.add_space(10.0);
        for e in &errors {
            ui.colored_label(RED, e);
        }
        let draft = s.draft.clone();
        let idle = matches!(self.wstate, WState::Idle | WState::Failed(_))
            && self.cur_task.is_none()
            && self.busy == 0;
        ui.horizontal(|ui| {
            if ui.add_enabled(dirty && errors.is_empty() && idle, egui::Button::new(RichText::new("Apply and restart service").size(16.0))).clicked() {
                self.spawn_job(Job::Settings, move || {
                    crate::data::save_config(&draft)?;
                    svc::restart().map_err(|e| anyhow::anyhow!("Settings saved, but the service was not restarted ({e:#}); changes apply at next service start"))?;
                    Ok("Settings applied; service restarted.".into())
                });
            }
            if ui.add_enabled(dirty, egui::Button::new("Revert")).clicked() {
                self.settings.draft = self.settings.base.clone();
            }
        });
    }

    // ------------------------------------------------------------ Authorization

    pub fn auth_ui(&mut self, ui: &mut Ui) {
        ui.heading("Authorization test");
        ui.label("Simulates a locked session: face + liveness + a fresh thumbs-up. Diagnostic only: Windows is never unlocked (sign-in still uses your PIN).");
        ui.add_space(4.0);
        if !self.camera_header(ui) {
            return;
        }
        let Some(info) = self.live.info.clone() else {
            return;
        };
        if !info.hand_model {
            ui.colored_label(RED, "Hand model missing (handpose_estimation_mediapipe_2023feb.onnx): gestures cannot be detected.");
        }
        if !info.enrolled {
            ui.colored_label(
                AMBER,
                "No face enrolled: the face can never be verified. Enroll first.",
            );
        }
        if !info.cfg.authorization.enabled {
            ui.weak("Note: authorization is disabled in Settings, so the service itself does not run this while locked. The test still works.");
        }
        let status = self.live.auth.as_ref().map(|a| a.status.clone());
        let started = status
            .as_ref()
            .is_some_and(|s| s.phase != AuthPhase::Inactive);
        ui.add_space(6.0);
        let label = match &status {
            Some(s) if s.phase == AuthPhase::Authorized => "Start a new test",
            _ if started => "Restart test",
            _ => "Start test",
        };
        if ui.button(RichText::new(label).size(18.0)).clicked() {
            if let Some(w) = &self.worker {
                w.send(Cmd::AuthStart);
            }
        }
        ui.add_space(8.0);
        let Some(cfg) = info.auth_cfg.clone() else {
            return;
        };
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                self.draw_preview(ui, 460.0, Overlay::Auth);
                ui.weak("Hand: green = thumbs-up on your face, orange = thumbs-up not attached, grey = other");
            });
            ui.vertical(|ui| {
                ui.set_width(340.0);
                self.auth_checklist(ui, status.as_ref(), &cfg);
            });
        });
    }

    fn auth_checklist(&self, ui: &mut Ui, status: Option<&AuthStatus>, cfg: &AuthConfig) {
        let phase = status.map_or(AuthPhase::Inactive, |s| s.phase);
        let steps = auth_steps(phase);
        let mark = |ui: &mut Ui, st: StepState| match st {
            StepState::Done => dot(ui, GREEN),
            StepState::Active => dot(ui, AMBER),
            StepState::Pending => dot(ui, Color32::from_gray(90)),
        };
        let face = self.live.auth.as_ref().and_then(|a| a.frame.faces.first());
        ui.horizontal(|ui| {
            mark(ui, steps[0]);
            ui.label(RichText::new("1. Look at the camera").strong());
        });
        match face.and_then(|f| f.similarity) {
            Some(s) if s >= cfg.match_threshold => {
                ui.colored_label(
                    GREEN,
                    format!(
                        "   face verified (similarity {s:.2} >= {:.2})",
                        cfg.match_threshold
                    ),
                );
            }
            Some(s) => {
                ui.colored_label(
                    RED,
                    format!(
                        "   not verified (similarity {s:.2} < {:.2})",
                        cfg.match_threshold
                    ),
                );
            }
            None => {
                ui.weak("   face not verified yet");
            }
        }
        ui.horizontal(|ui| {
            mark(ui, steps[1]);
            ui.label(RichText::new("2. A moment without a thumbs-up").strong());
        });
        ui.weak("   so the thumbs-up is fresh, not already held up");
        ui.horizontal(|ui| {
            mark(ui, steps[2]);
            ui.label(RichText::new("3. Give a clear thumbs-up and hold it").strong());
        });
        let g = status.map_or(0, |s| s.gesture_frames);
        meter(
            ui,
            g as f32,
            cfg.gesture_frames as f32,
            &[],
            AMBER,
            &format!("{g} / {} frames", cfg.gesture_frames),
        );
        ui.add_space(6.0);
        ui.label(RichText::new("Liveness (face movement)").strong());
        let live = status.map_or(0.0, |s| s.liveness);
        meter(
            ui,
            live,
            cfg.min_jitter * 3.0,
            &[(cfg.min_jitter, GREEN)],
            Color32::from_rgb(70, 120, 190),
            &format!("{live:.4}   (needs >= {:.4})", cfg.min_jitter),
        );
        ui.add_space(10.0);
        ui.label(RichText::new("4. Result").strong());
        let (text, col) = match status {
            Some(s) if s.phase == AuthPhase::Authorized => (
                "AUTHORIZED (diagnostic - Windows unlock not performed)".to_string(),
                Color32::from_rgb(30, 130, 60),
            ),
            Some(s) if s.hold != Hold::None => (
                hold_text(s.hold).to_string(),
                Color32::from_rgb(190, 100, 20),
            ),
            Some(s) => (phase_hint(s.phase).to_string(), Color32::from_gray(70)),
            None => (
                phase_hint(AuthPhase::Inactive).to_string(),
                Color32::from_gray(70),
            ),
        };
        egui::Frame::new()
            .fill(col)
            .corner_radius(6.0)
            .inner_margin(10.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(text)
                        .size(20.0)
                        .strong()
                        .color(Color32::WHITE),
                );
            });
        if let Some(a) = &self.live.auth {
            ui.weak(format!(
                "{:.0} ms per frame, {} hand(s) seen",
                a.ms,
                a.frame.hands.len()
            ));
        }
    }
}

fn yn(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}
