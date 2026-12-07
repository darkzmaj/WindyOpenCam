// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Application state, gate (setup / TOTP), event pump and window shell.

use crate::auth::{self, PendingSetup};
use crate::data::{self, Snapshot};
use crate::logic::{desired_task, idle_expired, CalWizard, Nav, Phase, Task, NAV};
use crate::svc::{self, SvcState};
use crate::worker::{self, Analysis, AuthAnalysis, CalOutcome, Event, StartInfo};
use eframe::egui::{self, Color32, RichText, TextureHandle};
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;
use woc_core::config::Config;
use woc_core::identity::check_enrollment;
use woc_core::presence::{Reason, State};
use zeroize::Zeroizing;

#[derive(Clone, Debug, PartialEq)]
pub enum WState {
    Idle,
    Starting(String),
    Running,
    Failed(String),
    Stopping,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SetupStep {
    Intro,
    Secret,
    Codes,
}

pub struct LoginUi {
    pub code: Zeroizing<String>,
    pub error: Option<String>,
}

pub struct SetupUi {
    pub step: SetupStep,
    pub pending: PendingSetup,
    pub qr: Option<TextureHandle>,
    pub code: Zeroizing<String>,
    pub error: Option<String>,
    pub fails: u32,
    pub codes: Zeroizing<Vec<String>>,
    pub owner: Option<String>,
    pub ack: bool,
}

pub enum Gate {
    Login(LoginUi),
    Setup(Box<SetupUi>),
    Open,
}

#[derive(Default)]
pub struct LiveState {
    pub tex: Option<TextureHandle>,
    pub info: Option<StartInfo>,
    pub analysis: Option<Analysis>,
    pub auth: Option<AuthAnalysis>,
    pub last_head: Option<[f32; 4]>,
    pub lock: Option<(Reason, f64)>,
    pub history: VecDeque<String>,
    pub last_state: Option<State>,
}

#[derive(Default)]
pub struct CalUi {
    pub wiz: CalWizard,
    pub progress: f32,
    pub outcome: Option<Box<CalOutcome>>,
    pub finishing: bool,
    pub saved: bool,
    pub error: Option<String>,
}

pub struct EnrollUi {
    pub phase: Phase,
    pub progress: f32,
    pub samples: usize,
    pub multi: u32,
    pub result: Option<Result<Vec<Vec<f32>>, String>>,
    pub saved: bool,
    pub forget_confirm: bool,
}

impl Default for EnrollUi {
    fn default() -> Self {
        Self {
            phase: Phase::Ready,
            progress: 0.0,
            samples: 0,
            multi: 0,
            result: None,
            saved: false,
            forget_confirm: false,
        }
    }
}

#[derive(Default)]
pub struct SettingsUi {
    pub draft: Config,
    pub base: Config,
    pub new_name: String,
    pub new_path: String,
    pub new_args: String,
    pub add_err: Option<String>,
}

pub enum Job {
    Mode,
    Settings,
    CalSave,
    EnrollSave,
    Forget,
    Camera,
    Repin,
}

pub struct JobMsg {
    pub kind: Job,
    pub res: Result<String, String>,
}

pub struct App {
    pub ctx: egui::Context,
    pub dev: bool,
    pub fatal: Option<String>,
    pub gate: Gate,
    pub nav: Nav,
    pub snap: Snapshot,
    pub worker: Option<worker::Handle>,
    pub wstate: WState,
    pub cur_task: Option<Task>,
    pub note: Option<String>,
    pub live: LiveState,
    pub cal: CalUi,
    pub enroll: EnrollUi,
    pub settings: SettingsUi,
    pub jobs_tx: Sender<JobMsg>,
    pub jobs_rx: Receiver<JobMsg>,
    pub busy: u32,
    pub toast: Option<(bool, String)>,
    pub svc: SvcState,
    pub svc_polled: f64,
    pub camera: Option<String>,
    pub confirm_enforce: bool,
    pub now: f64,
    pub last_input: f64,
    pub autolock_off: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, dev: bool, fatal: Option<String>) -> Self {
        let (jobs_tx, jobs_rx) = channel();
        let mut fatal = fatal;
        let gate = if dev {
            Gate::Open
        } else {
            match woc_service::store::load_admin_secrets() {
                Ok(Some(_)) => Gate::Login(LoginUi {
                    code: Zeroizing::new(String::new()),
                    error: None,
                }),
                Ok(None) => Gate::Setup(Box::new(SetupUi::new())),
                Err(e) => {
                    fatal.get_or_insert(format!("Cannot read the protected store: {e:#}"));
                    Gate::Login(LoginUi {
                        code: Zeroizing::new(String::new()),
                        error: None,
                    })
                }
            }
        };
        let mut app = Self {
            ctx: cc.egui_ctx.clone(),
            dev,
            fatal,
            gate,
            nav: Nav::Overview,
            snap: Snapshot::default(),
            worker: None,
            wstate: WState::Idle,
            cur_task: None,
            note: None,
            live: LiveState::default(),
            cal: CalUi::default(),
            enroll: EnrollUi::default(),
            settings: SettingsUi::default(),
            jobs_tx,
            jobs_rx,
            busy: 0,
            toast: None,
            svc: SvcState::Unknown("not checked".into()),
            svc_polled: f64::NEG_INFINITY,
            camera: None,
            confirm_enforce: false,
            now: 0.0,
            last_input: 0.0,
            autolock_off: false,
        };
        if matches!(app.gate, Gate::Open) {
            app.opened();
        }
        #[cfg(debug_assertions)]
        if dev {
            // Debug-only test hook: start on a given tab.
            app.nav = match std::env::var("WOC_GUI_NAV").as_deref() {
                Ok("live") => Nav::Live,
                Ok("cal") => Nav::Calibration,
                Ok("enroll") => Nav::Enrollment,
                Ok("settings") => Nav::Settings,
                Ok("auth") => Nav::AuthTest,
                _ => Nav::Overview,
            };
        }
        app
    }

    /// Called once the gate opens.
    pub fn opened(&mut self) {
        self.reload();
        self.refresh_camera();
    }

    pub fn reload(&mut self) {
        self.snap = data::load_snapshot(self.dev);
        let dirty = self.settings.draft != self.settings.base;
        self.settings.base = self.snap.cfg.clone();
        if dirty {
            self.settings.draft.mode = self.snap.cfg.mode;
        } else {
            self.settings.draft = self.snap.cfg.clone();
        }
    }

    pub fn refresh_camera(&mut self) {
        let pinned = self.snap.cfg.camera.device.clone();
        self.spawn_job(Job::Camera, move || {
            Ok(data::camera_name(pinned.as_deref())?.unwrap_or_default())
        });
    }

    pub fn spawn_job(
        &mut self,
        kind: Job,
        f: impl FnOnce() -> anyhow::Result<String> + Send + 'static,
    ) {
        self.busy += 1;
        let (tx, ctx) = (self.jobs_tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let res = f().map_err(|e| format!("{e:#}"));
            let _ = tx.send(JobMsg { kind, res });
            ctx.request_repaint();
        });
    }

    /// True when no camera session is active, so the service can be restarted.
    pub fn can_restart(&self) -> bool {
        self.cur_task.is_none() && matches!(self.wstate, WState::Idle | WState::Failed(_))
    }

    fn poll_jobs(&mut self) {
        while let Ok(m) = self.jobs_rx.try_recv() {
            self.busy = self.busy.saturating_sub(1);
            match (m.kind, m.res) {
                (Job::Camera, Ok(name)) => {
                    self.camera = (!name.is_empty()).then_some(name);
                }
                (Job::Camera, Err(e)) => {
                    self.toast = Some((false, format!("Camera lookup failed: {e}")))
                }
                (k, Ok(msg)) => {
                    if matches!(k, Job::CalSave) {
                        self.cal.saved = true;
                    }
                    if matches!(k, Job::EnrollSave) {
                        self.enroll.saved = true;
                    }
                    self.toast = Some((true, msg));
                    self.reload();
                }
                (_, Err(e)) => self.toast = Some((false, e)),
            }
            self.svc_polled = f64::NEG_INFINITY;
        }
    }

    fn poll_worker(&mut self) {
        let Some(w) = &self.worker else { return };
        let events: Vec<Event> = w.events.try_iter().collect();
        let frames: Vec<worker::FrameMsg> = w.frames.try_iter().collect();
        for e in events {
            self.on_event(e);
        }
        if self.wstate != WState::Running {
            return;
        }
        // Show the newest preview; process every analysis so none is lost.
        let n = frames.len();
        for (i, mut f) in frames.into_iter().enumerate() {
            if i + 1 == n {
                self.show_frame(&f.preview);
            }
            if let Some(a) = f.analysis.take() {
                self.on_analysis(a);
            }
            if let Some(a) = f.auth.take() {
                self.live.auth = Some(a);
            }
            f.preview.rgba.fill(0);
        }
    }

    fn show_frame(&mut self, p: &worker::Preview) {
        let img = egui::ColorImage::from_rgba_unmultiplied([p.w as usize, p.h as usize], &p.rgba);
        match &mut self.live.tex {
            Some(t) => t.set(img, egui::TextureOptions::LINEAR),
            None => {
                self.live.tex = Some(self.ctx.load_texture(
                    "preview",
                    img,
                    egui::TextureOptions::LINEAR,
                ))
            }
        }
    }

    fn on_analysis(&mut self, a: Analysis) {
        let now = self.now;
        if let Some(best) = a
            .faces
            .iter()
            .max_by(|x, y| (x.bbox[2] * x.bbox[3]).total_cmp(&(y.bbox[2] * y.bbox[3])))
        {
            self.live.last_head = Some(best.bbox);
        } else if !a.assess.body_present {
            self.live.last_head = None;
        }
        if self.live.last_state != Some(a.assess.state) {
            self.live.last_state = Some(a.assess.state);
            let h = &mut self.live.history;
            h.push_front(format!(
                "{:>7.1}s  {}",
                now,
                crate::logic::state_text(a.assess.state)
            ));
            h.truncate(8);
        }
        if let Some(r) = a.assess.lock {
            self.live.lock = Some((r, now));
            self.live.history.push_front(format!(
                "{:>7.1}s  WOULD LOCK: {}",
                now,
                crate::logic::reason_text(r)
            ));
            self.live.history.truncate(8);
        }
        self.live.analysis = Some(a);
    }

    fn on_event(&mut self, e: Event) {
        #[cfg(debug_assertions)]
        if let Some(path) = std::env::var_os("WOC_GUI_LOG") {
            use std::io::Write;
            let line = match &e {
                Event::Starting(m) => format!("starting: {m}"),
                Event::Started(i) => format!(
                    "started: calibrated={} enrolled={} cam={:?}",
                    i.calibrated, i.enrolled, i.camera_size
                ),
                Event::Failed(m) => format!("failed: {m}"),
                Event::Note(n) => format!("note: {n}"),
                Event::Stopped => "stopped".into(),
                _ => "event".into(),
            };
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(f, "{line}");
            }
        }
        match e {
            Event::Starting(m) => self.wstate = WState::Starting(m),
            Event::Started(info) => {
                self.live.info = Some(*info);
                self.live.analysis = None;
                self.live.auth = None;
                self.live.last_head = None;
                self.live.last_state = None;
                self.live.history.clear();
                self.wstate = WState::Running;
            }
            Event::Failed(m) => {
                self.wstate = WState::Failed(m);
                self.reset_cal_unless_finished();
                self.enroll = EnrollUi::default();
            }
            Event::Note(n) => self.note = Some(n),
            Event::Stopped => {
                if self.cur_task.is_none() {
                    self.wstate = WState::Idle;
                    self.live.tex = None;
                }
            }
            Event::Progress { frac, samples } => {
                self.cal.progress = frac;
                self.enroll.progress = frac;
                self.enroll.samples = samples;
            }
            Event::StepDone { result } => match result {
                Ok(note) => {
                    self.cal.error = None;
                    self.cal.wiz.recorded(true, note);
                }
                Err(e) => {
                    self.cal.error = Some(e);
                    self.cal.wiz.recorded(false, String::new());
                }
            },
            Event::CalOutcome(r) => {
                self.cal.finishing = false;
                match r {
                    Ok(o) => self.cal.outcome = Some(o),
                    Err(e) => self.cal.error = Some(e),
                }
            }
            Event::EnrollDone(r) => {
                self.enroll.phase = Phase::Review { ok: false };
                self.enroll.result = Some(match r {
                    Ok((samples, multi)) => {
                        self.enroll.multi = multi;
                        check_enrollment(&samples, 5, 0.5).map(|_| samples)
                    }
                    Err(e) => Err(e),
                });
                if matches!(self.enroll.result, Some(Ok(_))) {
                    self.enroll.phase = Phase::Review { ok: true };
                }
            }
        }
    }

    /// An in-progress wizard cannot continue without the camera, but a finished,
    /// unsaved result must survive tab switches until saved or "Start over".
    fn reset_cal_unless_finished(&mut self) {
        if self.cal.outcome.is_none() || self.cal.saved {
            self.cal = CalUi::default();
        }
    }

    /// Starts/stops the camera worker to match the visible tab.
    fn sync_camera(&mut self, ctx: &egui::Context) {
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        let want = if matches!(self.gate, Gate::Open) {
            desired_task(self.nav, minimized)
        } else {
            None
        };
        if want == self.cur_task {
            return;
        }
        self.cur_task = want;
        self.reset_cal_unless_finished();
        self.enroll = EnrollUi::default();
        self.note = None;
        match want {
            Some(t) => {
                let w = self
                    .worker
                    .get_or_insert_with(|| worker::Handle::spawn(ctx.clone()));
                w.send(worker::Cmd::Start(t));
                self.wstate = WState::Starting("Starting...".into());
            }
            None => {
                if let Some(w) = &self.worker {
                    w.send(worker::Cmd::Stop);
                    self.wstate = WState::Stopping;
                } else {
                    self.wstate = WState::Idle;
                }
            }
        }
    }

    /// Releases the camera after a long period without user input.
    fn idle_check(&mut self, ctx: &egui::Context) {
        if svc::take_autolock_off() {
            self.autolock_off = true;
        }
        if ctx.input(|i| i.pointer.any_down() || !i.events.is_empty()) {
            self.last_input = self.now;
        }
        if self.cur_task.is_none() {
            self.last_input = self.now;
        } else if idle_expired(true, self.last_input, self.now) {
            // sync_camera then releases the camera and resumes the service.
            self.nav = Nav::Overview;
            self.toast = Some((
                true,
                "Camera released after 10 minutes idle; auto-lock resumed".into(),
            ));
        } else {
            ctx.request_repaint_after(Duration::from_secs(30));
        }
    }

    fn poll_service(&mut self, ctx: &egui::Context) {
        if self.nav == Nav::Overview && self.now - self.svc_polled >= 2.0 {
            self.svc_polled = self.now;
            self.svc = svc::status();
            if self.svc == SvcState::Running {
                self.autolock_off = false;
            }
        }
        if self.nav == Nav::Overview {
            ctx.request_repaint_after(Duration::from_secs(2));
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.now = ctx.input(|i| i.time);
        self.poll_jobs();
        self.poll_worker();
        self.sync_camera(ctx);
        self.poll_service(ctx);
        self.idle_check(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.now = ui.input(|i| i.time);
        if let Some(msg) = self.fatal.clone() {
            return self.fatal_ui(ui, &msg);
        }
        match &self.gate {
            Gate::Login(_) => self.login_ui(ui),
            Gate::Setup(_) => self.setup_ui(ui),
            Gate::Open => self.main_ui(ui),
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(mut w) = self.worker.take() {
            w.shutdown(); // releases the camera and restarts the service
        }
    }
}

impl SetupUi {
    pub fn new() -> Self {
        Self {
            step: SetupStep::Intro,
            pending: PendingSetup::new(),
            qr: None,
            code: Zeroizing::new(String::new()),
            error: None,
            fails: 0,
            codes: Zeroizing::new(Vec::new()),
            owner: None,
            ack: false,
        }
    }
}

/// QR modules (true = dark) and side length, or None if the text is too long.
pub fn qr_matrix(text: &str) -> Option<(usize, Vec<bool>)> {
    let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
    let n = code.width();
    Some((
        n,
        code.to_colors()
            .into_iter()
            .map(|c| c == qrcode::Color::Dark)
            .collect(),
    ))
}

fn qr_image(text: &str) -> Option<egui::ColorImage> {
    const SCALE: usize = 6;
    const QUIET: usize = 4;
    let (n, dark) = qr_matrix(text)?;
    let side = (n + 2 * QUIET) * SCALE;
    let mut px = vec![Color32::WHITE; side * side];
    for (i, d) in dark.iter().enumerate() {
        if *d {
            let (mx, my) = ((i % n + QUIET) * SCALE, (i / n + QUIET) * SCALE);
            for y in my..my + SCALE {
                px[y * side + mx..y * side + mx + SCALE].fill(Color32::BLACK);
            }
        }
    }
    Some(egui::ColorImage::new([side, side], px))
}

fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.vertical_centered(|ui| {
        ui.add_space(40.0);
        egui::Frame::group(ui.style())
            .inner_margin(24.0)
            .show(ui, |ui| {
                ui.set_max_width(520.0);
                ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), add)
                    .inner
            })
            .inner
    })
    .inner
}

impl App {
    fn fatal_ui(&mut self, ui: &mut egui::Ui, msg: &str) {
        egui::CentralPanel::default().show(ui, |ui| {
            card(ui, |ui| {
                ui.heading("WindyOpenCam cannot start");
                ui.add_space(8.0);
                ui.colored_label(Color32::from_rgb(220, 80, 70), msg);
                ui.add_space(12.0);
                if ui.button("Close").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
    }

    fn login_ui(&mut self, ui: &mut egui::Ui) {
        let Gate::Login(l) = &mut self.gate else {
            return;
        };
        let mut submit = false;
        egui::CentralPanel::default().show(ui, |ui| {
            card(ui, |ui| {
                ui.heading("WindyOpenCam administration");
                ui.add_space(6.0);
                ui.label("Enter the 6-digit code from your authenticator app, or a recovery code.");
                ui.add_space(10.0);
                let r = ui.add(
                    egui::TextEdit::singleline(&mut *l.code)
                        .password(true)
                        .desired_width(260.0)
                        .hint_text("code"),
                );
                if !r.has_focus() && ui.memory(|m| m.focused().is_none()) {
                    r.request_focus();
                }
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.add_space(8.0);
                if ui.button("Unlock").clicked() || enter {
                    submit = true;
                }
                if let Some(e) = &l.error {
                    ui.add_space(8.0);
                    ui.colored_label(Color32::from_rgb(220, 80, 70), e);
                }
            });
        });
        if submit {
            let input = std::mem::take(&mut l.code);
            match auth::login(&input) {
                Ok(left) => {
                    self.gate = Gate::Open;
                    self.opened();
                    if let Some(n) = left {
                        self.toast = Some((
                            true,
                            format!("Recovery code accepted ({n} left). Regenerate with `woc-admin recovery-codes`."),
                        ));
                    }
                }
                Err(e) => {
                    if let Gate::Login(l) = &mut self.gate {
                        l.error = Some(e);
                    }
                }
            }
        }
    }

    fn setup_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut finish = false;
        let mut confirm = false;
        let mut start = false;
        {
            let Gate::Setup(s) = &mut self.gate else {
                return;
            };
            egui::CentralPanel::default().show(ui, |ui| {
                card(ui, |ui| {
                    ui.heading("First-time setup");
                    ui.add_space(8.0);
                    match s.step {
                        SetupStep::Intro => {
                            ui.label("No protection is set up yet. This creates an authenticator (TOTP) secret, recovery codes and the protected storage. The service starts in Diagnostic mode: it never locks until you switch to Enforce.");
                            ui.add_space(10.0);
                            start = ui.button("Start setup").clicked();
                        }
                        SetupStep::Secret => {
                            ui.label("1. Scan this QR code with your authenticator app (shown once, keep it private):");
                            if s.qr.is_none() {
                                if let Some(img) = qr_image(&s.pending.uri) {
                                    s.qr = Some(ctx.load_texture("qr", img, egui::TextureOptions::NEAREST));
                                }
                            }
                            if let Some(t) = &s.qr {
                                ui.add(egui::Image::new(t).fit_to_exact_size(egui::vec2(220.0, 220.0)));
                            }
                            ui.label("Or enter this key manually:");
                            ui.add(egui::Label::new(RichText::new(&s.pending.key).monospace().size(15.0)).selectable(true));
                            ui.add_space(8.0);
                            ui.label("2. Enter the current 6-digit code to confirm:");
                            let r = ui.add(egui::TextEdit::singleline(&mut *s.code).desired_width(120.0).char_limit(6));
                            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            ui.add_space(6.0);
                            if ui.button("Confirm").clicked() || enter {
                                confirm = true;
                            }
                            if let Some(e) = &s.error {
                                ui.colored_label(Color32::from_rgb(220, 80, 70), e);
                            }
                        }
                        SetupStep::Codes => {
                            ui.label("Setup complete. Recovery codes (single use). Store them offline. They are shown only once:");
                            ui.add_space(6.0);
                            for c in s.codes.iter() {
                                ui.add(egui::Label::new(RichText::new(c).monospace().size(16.0)).selectable(true));
                            }
                            ui.add_space(6.0);
                            match &s.owner {
                                Some(u) => ui.label(format!("Owner account: {u} (only this account is monitored and gets startup apps)")),
                                None => ui.colored_label(Color32::from_rgb(220, 160, 40), "Could not determine the console user: monitoring any user, startup apps disabled."),
                            };
                            ui.add_space(8.0);
                            ui.checkbox(&mut s.ack, "I saved the recovery codes");
                            ui.add_enabled_ui(s.ack, |ui| {
                                finish = ui.button("Continue").clicked();
                            });
                        }
                    }
                });
            });
        }
        if start {
            if let Gate::Setup(s) = &mut self.gate {
                s.step = SetupStep::Secret;
            }
        }
        if confirm {
            self.confirm_setup();
        }
        if finish {
            self.gate = Gate::Open;
            self.opened();
        }
    }

    fn confirm_setup(&mut self) {
        let Gate::Setup(s) = &mut self.gate else {
            return;
        };
        let code = std::mem::take(&mut s.code);
        match auth::confirm_code(&s.pending, &code, auth::now_unix()) {
            Ok(state) => match auth::write_setup(&s.pending, state) {
                Ok((codes, owner)) => {
                    s.codes = Zeroizing::new(codes);
                    s.owner = owner;
                    s.step = SetupStep::Codes;
                    s.error = None;
                }
                Err(e) => s.error = Some(format!("Setup failed: {e:#}")),
            },
            Err(e) => {
                s.fails += 1;
                if s.fails >= 3 {
                    // Same limit as the CLI: start over with a fresh secret.
                    s.pending = PendingSetup::new();
                    s.qr = None;
                    s.fails = 0;
                    s.error = Some(
                        "Too many wrong codes. A new secret was generated: scan the new QR code."
                            .into(),
                    );
                } else {
                    s.error = Some(e);
                }
            }
        }
    }

    fn main_ui(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("nav")
            .resizable(false)
            .exact_size(190.0)
            .show(ui, |ui| {
                ui.add_space(8.0);
                ui.heading("WindyOpenCam");
                ui.add_space(8.0);
                for (n, label) in NAV {
                    let sel = self.nav == n;
                    if ui
                        .add_sized(
                            [170.0, 32.0],
                            egui::Button::selectable(sel, RichText::new(label).size(15.0)),
                        )
                        .clicked()
                    {
                        self.nav = n;
                    }
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.add_space(8.0);
                    if self.dev {
                        ui.colored_label(
                            Color32::from_rgb(220, 160, 40),
                            "DEV MODE: no elevation, no TOTP",
                        );
                    }
                    if self.busy > 0 {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("working...");
                        });
                    }
                });
            });
        egui::CentralPanel::default().show(ui, |ui| {
            if self.autolock_off {
                ui.colored_label(Color32::from_rgb(225, 80, 70), svc::AUTOLOCK_OFF_MSG);
                ui.separator();
            }
            if let Some((ok, msg)) = self.toast.clone() {
                let col = if ok {
                    Color32::from_rgb(60, 180, 90)
                } else {
                    Color32::from_rgb(225, 80, 70)
                };
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(col, msg);
                    if ui.small_button("dismiss").clicked() {
                        self.toast = None;
                    }
                });
                ui.separator();
            }
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| match self.nav {
                    Nav::Overview => self.overview_ui(ui),
                    Nav::Live => self.live_ui(ui),
                    Nav::Calibration => self.calibration_ui(ui),
                    Nav::Enrollment => self.enrollment_ui(ui),
                    Nav::Settings => self.settings_ui(ui),
                    Nav::AuthTest => self.auth_ui(ui),
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_for_provisioning_uri() {
        let p = PendingSetup::new();
        let (n, dark) = qr_matrix(&p.uri).expect("uri fits in a QR code");
        assert!(n >= 21 && dark.len() == n * n);
        assert!(dark.iter().any(|d| *d) && dark.iter().any(|d| !*d));
        let img = qr_image(&p.uri).unwrap();
        assert_eq!(img.resolution()[0], img.resolution()[1]);
    }
}
