// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Storage access shared by the UI and the worker. All saves go through the
//! same `woc_service::store` functions as `woc-admin`.

use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use woc_core::calibration::{Calibration, RearFeature};
use woc_core::config::{Config, Mode};
use woc_core::secrets::ServiceSecrets;
use woc_core::unhex;
use woc_service::store;

/// Read-only view of what is stored, for display.
#[derive(Clone, Default)]
pub struct Snapshot {
    pub cfg: Config,
    /// False when the config could not be loaded (Apply is then disabled so a
    /// default config never overwrites an unreadable real one).
    pub cfg_ok: bool,
    pub calibration: Option<Calibration>,
    pub templates: usize,
    pub warning: Option<String>,
}

impl Snapshot {
    pub fn calibrated(&self) -> bool {
        self.calibration.is_some()
    }
}

pub fn parse_calibration(json: &str) -> Option<Calibration> {
    serde_json::from_str::<Calibration>(json)
        .ok()
        .filter(|c| c.validate().is_ok())
}

fn mac_key(s: &ServiceSecrets) -> Result<Vec<u8>> {
    unhex(&s.config_mac_key_hex).context("corrupt config MAC key")
}

/// Service secrets + config, or defaults in dev mode / on error (with a warning).
pub fn load_snapshot(dev: bool) -> Snapshot {
    let mut snap = Snapshot::default();
    match store::load_service_secrets() {
        Ok(Some(s)) => {
            snap.templates = s.owner_templates.len();
            snap.calibration = parse_calibration(&s.calibration_json);
            match mac_key(&s).and_then(|k| store::load_config(Some(&k))) {
                Ok(c) => {
                    snap.cfg = c;
                    snap.cfg_ok = true;
                }
                Err(e) => snap.warning = Some(format!("Config could not be loaded: {e:#}")),
            }
        }
        Ok(None) => snap.warning = Some("Service store missing (run setup).".into()),
        Err(e) => snap.warning = Some(format!("Service store unreadable: {e:#}")),
    }
    if dev && !snap.cfg_ok {
        snap.cfg_ok = true; // dev: editable defaults; saves will fail without rights
    }
    snap
}

/// Secrets for the pipeline (None when unreadable, e.g. dev mode unelevated).
pub fn load_secrets_lenient() -> Option<ServiceSecrets> {
    store::load_service_secrets().ok().flatten()
}

fn secrets() -> Result<ServiceSecrets> {
    store::load_service_secrets()?.context("service store missing; run setup")
}

fn load_cfg(s: &ServiceSecrets) -> Result<Config> {
    store::load_config(Some(&mac_key(s)?))
}

/// Validates and writes the config. The caller restarts the service.
pub fn save_config(cfg: &Config) -> Result<()> {
    let s = secrets()?;
    if cfg.mode == Mode::Enforce && s.calibration_json.is_empty() {
        bail!("calibrate before enabling enforce mode");
    }
    store::save_config(cfg, &mac_key(&s)?)
}

pub fn set_mode(mode: Mode) -> Result<()> {
    let s = secrets()?;
    let mut c = load_cfg(&s)?;
    c.mode = mode;
    if mode == Mode::Enforce && s.calibration_json.is_empty() {
        bail!("calibrate before enabling enforce mode");
    }
    store::save_config(&c, &mac_key(&s)?)
}

/// Pins the first connected camera (after the pinned one was replaced), like
/// `woc-admin repin-camera`. Returns its name.
pub fn repin_camera() -> Result<String> {
    let s = secrets()?;
    let mut c = load_cfg(&s)?;
    let cams = woc_win::capture::list_cameras()?;
    let cam = cams.first().context("no camera connected")?;
    c.camera.device = Some(cam.symbolic_link.clone());
    store::save_config(&c, &mac_key(&s)?)?;
    Ok(cam.name.clone())
}

/// Saves the calibration (and the derived rear threshold) like `woc-admin calibrate`.
pub fn save_calibration(cal: &Calibration, rear: Option<(RearFeature, f32)>) -> Result<()> {
    let mut s = secrets()?;
    let mut cfg = load_cfg(&s)?;
    if cfg.camera.device.is_none() {
        // Pin the camera so a different (e.g. spoofing) device is not picked up later.
        let cams = woc_win::capture::list_cameras()?;
        cfg.camera.device = Some(
            cams.first()
                .context("no camera found")?
                .symbolic_link
                .clone(),
        );
    }
    let mut cal = cal.clone();
    match rear {
        Some((f, t)) => {
            cal.rear_threshold = Some(t);
            cal.rear_feature = Some(f);
            cfg.presence.rear_threshold = t;
        }
        None => {
            cal.rear_threshold = None;
            cal.rear_feature = None;
            cfg.presence.rear_threshold = 0.0; // rear detection off; uncertainty timeout applies
        }
    }
    cal.validate().map_err(anyhow::Error::msg)?;
    s.calibration_json = serde_json::to_string(&cal)?;
    store::save_service_secrets(&s)?;
    store::save_config(&cfg, &mac_key(&s)?)
}

pub fn save_enrollment(samples: Vec<Vec<f32>>) -> Result<()> {
    let mut s = secrets()?;
    let enrolling = !samples.is_empty();
    s.owner_templates = samples;
    store::save_service_secrets(&s)?;
    // v0.1 configs used a 25 deg identity gate, too narrow for an off-centre
    // camera (the owner looking at the screen is never "frontal"). Raise it
    // to the current default when enrolling.
    let mut cfg = load_cfg(&s)?;
    let wanted = woc_core::config::RecognitionConfig::default().frontal_max_yaw;
    if enrolling && cfg.recognition.frontal_max_yaw < wanted {
        cfg.recognition.frontal_max_yaw = wanted;
        store::save_config(&cfg, &mac_key(&s)?)?;
    }
    Ok(())
}

pub fn forget_face() -> Result<()> {
    save_enrollment(Vec::new())
}

/// First camera's name, or the pinned one when configured.
pub fn camera_name(pinned: Option<&str>) -> Result<Option<String>> {
    let cams = woc_win::capture::list_cameras()?;
    Ok(match pinned {
        Some(link) => cams
            .iter()
            .find(|c| c.symbolic_link.eq_ignore_ascii_case(link))
            .map(|c| c.name.clone()),
        None => cams.first().map(|c| c.name.clone()),
    })
}

/// `models` next to the exe (installed), else the repo's `models` (dev runs
/// from `target\debug`), else the install directory.
pub fn models_dir() -> PathBuf {
    let probe = "face_detection_yunet_2023mar.onnx";
    let mut cands = vec![store::models_dir()];
    if let Ok(exe) = std::env::current_exe() {
        for up in exe.ancestors().skip(1).take(4) {
            cands.push(up.join("models"));
        }
    }
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        cands.push(PathBuf::from(pf).join("WindyOpenCam").join("models"));
    }
    cands
        .iter()
        .find(|d| d.join(probe).is_file())
        .cloned()
        .unwrap_or_else(store::models_dir)
}
