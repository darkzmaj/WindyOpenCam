// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Settings storage and status probes for the app. Saves go through the same
//! `woc_service::store` functions (DPAPI secrets, MAC-signed config, ACLs) as
//! the service reads.

use anyhow::{Context, Result};
use woc_core::config::{Config, Mode};
use woc_core::secrets::ServiceSecrets;
use woc_core::unhex;
use woc_service::store;

/// The two settings the app exposes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub enabled: bool,
    pub lock_after_s: u32,
}

pub const LOCK_AFTER_RANGE: std::ops::RangeInclusive<u32> = 2..=600;

impl Settings {
    pub fn from_config(c: &Config) -> Self {
        Self {
            enabled: c.mode == Mode::Enforce && c.presence.leave_only,
            lock_after_s: (c.presence.no_face_ms / 1000) as u32,
        }
    }

    /// Applies these settings: auto-lock only when nobody is in view; every
    /// other lock reason and the thumbs-up features are switched off.
    pub fn apply(&self, c: &mut Config) {
        c.mode = if self.enabled {
            Mode::Enforce
        } else {
            Mode::Diagnostic
        };
        c.presence.leave_only = true;
        c.presence.no_face_ms = u64::from(
            self.lock_after_s
                .clamp(*LOCK_AFTER_RANGE.start(), *LOCK_AFTER_RANGE.end()),
        ) * 1000;
        c.post_unlock.enabled = false;
        c.authorization.enabled = false;
    }
}

/// Service secrets, created on first use (config MAC key only; no 2FA).
fn secrets() -> Result<ServiceSecrets> {
    if let Some(s) = store::load_service_secrets()? {
        if !s.config_mac_key_hex.is_empty() {
            return Ok(s);
        }
    }
    store::ensure_dirs()?;
    let mut s = store::load_service_secrets()?.unwrap_or_default();
    s.version = 1;
    s.config_mac_key_hex = store::new_mac_key_hex();
    store::save_service_secrets(&s)?;
    Ok(s)
}

fn mac_key(s: &ServiceSecrets) -> Result<Vec<u8>> {
    unhex(&s.config_mac_key_hex).context("corrupt config MAC key")
}

/// Current config, or defaults with a note when it cannot be read (saving
/// then replaces it).
pub fn load() -> Result<(Config, Option<String>)> {
    let s = secrets()?;
    Ok(match store::load_config(Some(&mac_key(&s)?)) {
        Ok(c) => (c, None),
        Err(e) => (
            Config::default(),
            Some(format!(
                "Saved settings could not be read ({e:#}); saving replaces them."
            )),
        ),
    })
}

/// Saves the settings. Also pins the connected camera if the pinned one is
/// gone, and records the signed-in user as the owner on first save.
pub fn save(set: Settings) -> Result<()> {
    let s = secrets()?;
    let key = mac_key(&s)?;
    let mut c = store::load_config(Some(&key)).unwrap_or_default();
    set.apply(&mut c);
    let cams = woc_win::capture::list_cameras()?;
    let pinned_present = c.camera.device.as_deref().is_some_and(|d| {
        cams.iter()
            .any(|cam| cam.symbolic_link.eq_ignore_ascii_case(d))
    });
    if !pinned_present {
        c.camera.device = cams.first().map(|cam| cam.symbolic_link.clone());
    }
    if c.owner_sid.is_none() {
        let console = woc_win::session::active_console_session_id();
        c.owner_sid = woc_win::session::session_user_sid(console).ok().flatten();
    }
    store::save_config(&c, &key)
}

/// Name of the pinned camera if connected, else of the first connected camera.
pub fn camera_name(pinned: Option<&str>) -> Option<String> {
    let cams = woc_win::capture::list_cameras().ok()?;
    pinned
        .and_then(|p| {
            cams.iter()
                .find(|c| c.symbolic_link.eq_ignore_ascii_case(p))
        })
        .or(cams.first())
        .map(|c| c.name.clone())
}

/// Whether the signed-in user has Windows Hello Face enrolled (WinBio
/// `EnrolledFactors` bit 0x2 = facial features). None if unknown.
pub fn hello_face_enrolled() -> Option<bool> {
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};
    let console = woc_win::session::active_console_session_id();
    let sid = woc_win::session::session_user_sid(console).ok().flatten()?;
    let key = HSTRING::from(format!(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\WinBio\AccountInfo\{sid}"
    ));
    let (mut v, mut n) = (0u32, 4u32);
    // SAFETY: v/n are valid out-pointers sized for a DWORD.
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &key,
            &HSTRING::from("EnrolledFactors"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut n),
        )
    };
    Some(r.is_ok() && v & 0x2 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_switch_off_other_features() {
        let mut c = Config::default();
        c.post_unlock.enabled = true;
        c.authorization.enabled = true;
        let s = Settings {
            enabled: true,
            lock_after_s: 5,
        };
        s.apply(&mut c);
        assert_eq!(Settings::from_config(&c), s);
        assert!(c.presence.leave_only && !c.post_unlock.enabled && !c.authorization.enabled);
        assert!(c.validate().is_ok());
        Settings {
            enabled: false,
            lock_after_s: 9_999,
        }
        .apply(&mut c);
        assert_eq!(c.mode, Mode::Diagnostic);
        assert_eq!(c.presence.no_face_ms, 600_000);
        assert!(c.validate().is_ok());
    }
}
