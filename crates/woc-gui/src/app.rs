// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! The app: one screen with status (camera, Windows Hello Face, service) and
//! the two settings (auto-lock on/off, lock after N seconds).

use crate::data::{self, Settings, LOCK_AFTER_RANGE};
use crate::svc::{self, SvcState};
use eframe::egui::{self, Color32, RichText};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

const GREEN: Color32 = Color32::from_rgb(34, 197, 94);
const RED: Color32 = Color32::from_rgb(239, 68, 68);
const AMBER: Color32 = Color32::from_rgb(245, 158, 11);

/// Status probes, refreshed in the background (camera enumeration and the
/// service query can take a moment).
#[derive(Default)]
struct Status {
    camera: Option<String>,
    hello_face: Option<bool>,
    service: Option<SvcState>,
}

pub struct App {
    saved: Settings,
    edit: Settings,
    pinned: Option<String>,
    note: Option<String>,
    status: Status,
    status_rx: Receiver<Status>,
    result_tx: Sender<Result<String, String>>,
    result_rx: Receiver<Result<String, String>>,
    message: Option<(bool, String)>,
    saving: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (cfg, mut note) = match data::load() {
            Ok(v) => v,
            Err(e) => (
                Default::default(),
                Some(format!("Settings unavailable: {e:#}")),
            ),
        };
        if note.is_none() && !cfg.presence.leave_only {
            note = Some("Press Save once to switch to the simple mode (lock only when nobody is in front of the PC).".into());
        }
        let saved = Settings::from_config(&cfg);
        let pinned = cfg.camera.device.clone();
        let (status_tx, status_rx) = channel();
        let (ctx, probe_pin) = (cc.egui_ctx.clone(), pinned.clone());
        std::thread::spawn(move || loop {
            let st = Status {
                camera: data::camera_name(probe_pin.as_deref()),
                hello_face: data::hello_face_enrolled(),
                service: Some(svc::status()),
            };
            if status_tx.send(st).is_err() {
                return;
            }
            ctx.request_repaint();
            std::thread::sleep(Duration::from_secs(2));
        });
        let (result_tx, result_rx) = channel();
        Self {
            saved,
            edit: saved,
            pinned,
            note,
            status: Status::default(),
            status_rx,
            result_tx,
            result_rx,
            message: None,
            saving: false,
        }
    }

    fn save(&mut self, ctx: &egui::Context) {
        self.saving = true;
        self.message = None;
        let (set, tx, ctx) = (self.edit, self.result_tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = data::save(set)
                .and_then(|()| svc::restart())
                .map(|()| "Saved. Auto-lock uses the new settings now.".to_string())
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(r);
            ctx.request_repaint();
        });
    }
}

fn row(ui: &mut egui::Ui, ok: Option<bool>, label: &str, value: &str) {
    let color = match ok {
        Some(true) => GREEN,
        Some(false) => RED,
        None => AMBER,
    };
    ui.label(RichText::new("\u{25CF}").color(color));
    ui.label(RichText::new(label).strong());
    ui.label(value);
    ui.end_row();
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let Some(st) = self.status_rx.try_iter().last() {
            self.status = st;
        }
        if let Ok(r) = self.result_rx.try_recv() {
            self.saving = false;
            if r.is_ok() {
                self.saved = self.edit;
                self.note = None;
            }
            self.message = Some(match r {
                Ok(m) => (true, m),
                Err(e) => (false, e),
            });
        }
        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(8.0);
            ui.heading(RichText::new("WindyOpenCam").size(26.0));
            ui.label("Locks this PC when nobody is in front of it. Unlocking is done by Windows Hello Face.");
            ui.add_space(14.0);

            egui::Grid::new("status").num_columns(3).spacing([10.0, 8.0]).show(ui, |ui| {
                let cam = &self.status.camera;
                row(
                    ui,
                    Some(cam.is_some()),
                    "Camera",
                    cam.as_deref().unwrap_or("not connected"),
                );
                match self.status.hello_face {
                    Some(true) => row(ui, Some(true), "Windows Hello Face", "set up"),
                    Some(false) => row(ui, Some(false), "Windows Hello Face", "not set up"),
                    None => row(ui, None, "Windows Hello Face", "checking..."),
                }
                let (ok, text) = match &self.status.service {
                    Some(SvcState::Running) => (Some(true), "running".to_string()),
                    Some(SvcState::Stopped) => (Some(false), "stopped".to_string()),
                    Some(SvcState::NotInstalled) => (Some(false), "not installed".to_string()),
                    Some(SvcState::Transitioning) => (None, "starting...".to_string()),
                    Some(SvcState::Unknown(e)) => (None, e.clone()),
                    None => (None, "checking...".to_string()),
                };
                row(ui, ok, "Background service", &text);
            });
            if self.status.hello_face == Some(false)
                && ui.button("Set up Windows Hello Face...").clicked()
            {
                let _ = std::process::Command::new("explorer.exe")
                    .arg("ms-settings:signinoptions")
                    .spawn();
            }

            ui.add_space(18.0);
            ui.separator();
            ui.add_space(10.0);
            ui.checkbox(
                &mut self.edit.enabled,
                RichText::new("Lock this PC when nobody is in front of it").size(16.0),
            );
            ui.add_space(6.0);
            ui.add_enabled_ui(self.edit.enabled, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Lock after");
                    ui.add(
                        egui::DragValue::new(&mut self.edit.lock_after_s)
                            .range(LOCK_AFTER_RANGE)
                            .suffix(" s"),
                    );
                    ui.label("with nobody in view");
                });
            });
            ui.label(
                RichText::new(
                    "Looking away, down or up does not lock. After a remote unlock (e.g. TeamViewer) with nobody at the desk it waits until someone is back.",
                )
                .weak(),
            );

            ui.add_space(14.0);
            let dirty = self.edit != self.saved || self.note.is_some();
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(dirty && !self.saving, egui::Button::new(RichText::new("Save").size(16.0)))
                    .clicked()
                {
                    self.save(&ctx);
                }
                if self.saving {
                    ui.spinner();
                    ui.label("Saving and restarting the service...");
                }
            });
            if let Some(n) = &self.note {
                ui.colored_label(AMBER, n);
            }
            if let Some((ok, m)) = &self.message {
                ui.colored_label(if *ok { GREEN } else { RED }, m);
            }
            if self.status.camera.is_some() && self.pinned.is_none() {
                ui.label(RichText::new("The connected camera is selected when you save.").weak());
            }
        });
    }
}
