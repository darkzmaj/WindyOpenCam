// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Windows service control: status, pause while the GUI holds the camera
//! (this webcam cannot stream to two processes), restart after changes.

use anyhow::{bail, Result};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows_service::service::{Service, ServiceAccess, ServiceState};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use woc_service::store::SERVICE_NAME;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SvcState {
    Running,
    Stopped,
    Transitioning,
    NotInstalled,
    Unknown(String),
}

fn open(access: ServiceAccess) -> Result<Service> {
    let m = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    Ok(m.open_service(SERVICE_NAME, access)?)
}

/// Read-only status query (works without administrator rights).
pub fn status() -> SvcState {
    match open(ServiceAccess::QUERY_STATUS).and_then(|s| Ok(s.query_status()?)) {
        Ok(st) => match st.current_state {
            ServiceState::Running => SvcState::Running,
            ServiceState::Stopped => SvcState::Stopped,
            _ => SvcState::Transitioning,
        },
        Err(e) => {
            let missing = e
                .chain()
                .filter_map(|c| c.downcast_ref::<windows_service::Error>())
                .any(|w| {
                    matches!(w, windows_service::Error::Winapi(io) if io.raw_os_error() == Some(1060))
                });
            if missing {
                SvcState::NotInstalled
            } else {
                SvcState::Unknown(format!("{e:#}"))
            }
        }
    }
}

fn open_control() -> Result<Service> {
    open(ServiceAccess::STOP | ServiceAccess::START | ServiceAccess::QUERY_STATUS)
}

/// Stops the service and waits until it has released the camera.
/// Returns whether it was running.
fn stop_service(s: &Service) -> Result<bool> {
    if s.query_status()?.current_state == ServiceState::Stopped {
        return Ok(false);
    }
    let _ = s.stop();
    for _ in 0..100 {
        if s.query_status()?.current_state == ServiceState::Stopped {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("service did not stop within 10 s")
}

/// Red warning shown when the service could not be started again.
pub const AUTOLOCK_OFF_MSG: &str = "Auto-lock is OFF: the service could not be restarted \u{2014} run `Start-Service WindyOpenCam` (admin)";

static WATCHDOG_SPAWNED: AtomicBool = AtomicBool::new(false);
static AUTOLOCK_OFF: AtomicBool = AtomicBool::new(false);

/// True exactly once per flag (first caller wins).
fn claim_once(flag: &AtomicBool) -> bool {
    !flag.swap(true, Ordering::SeqCst)
}

/// True once if a service start failed since the last call.
pub fn take_autolock_off() -> bool {
    AUTOLOCK_OFF.swap(false, Ordering::SeqCst)
}

fn admin_exe() -> Option<PathBuf> {
    let p = std::env::current_exe()
        .ok()?
        .parent()?
        .join("woc-admin.exe");
    p.is_file().then_some(p)
}

/// Starts `woc-admin restart-after <our pid>` (installed next to us) which
/// waits for this process to exit and then starts the service if stopped.
/// Spawned at most once per GUI process.
fn ensure_watchdog() {
    let Some(admin) = admin_exe() else { return };
    if claim_once(&WATCHDOG_SPAWNED) {
        let _ = woc_win::process::spawn_detached(
            &admin,
            &["restart-after".into(), std::process::id().to_string()],
            None,
            true,
        );
    }
}

/// Starts the service (3 tries); on failure makes sure the watchdog exists and
/// raises the auto-lock-off flag.
fn start_with_retry(s: &Service) -> Result<()> {
    for i in 0..3 {
        if s.query_status()
            .is_ok_and(|st| st.current_state != ServiceState::Stopped)
        {
            return Ok(());
        }
        if s.start::<&str>(&[]).is_ok() {
            return Ok(());
        }
        if i < 2 {
            std::thread::sleep(Duration::from_millis(1500));
        }
    }
    ensure_watchdog();
    AUTOLOCK_OFF.store(true, Ordering::SeqCst);
    bail!("{AUTOLOCK_OFF_MSG}")
}

/// Pauses the service while the GUI uses the camera; restarts it when dropped.
pub struct ServicePause(Option<Service>);

impl ServicePause {
    /// Returns the guard and an optional note for the user; Err means the
    /// camera must not be opened (the service was left untouched).
    pub fn new() -> std::result::Result<(Self, Option<String>), String> {
        if admin_exe().is_none() {
            return Err("woc-admin.exe was not found next to woc-gui.exe, so the service cannot be paused safely (auto-lock could be left off). Camera tabs are disabled; reinstall WindyOpenCam.".into());
        }
        let s = open_control()
            .map_err(|e| format!("Could not pause the service ({e:#}); the camera may be busy."))?;
        let running = s
            .query_status()
            .map_err(|e| format!("Could not query the service ({e}); the camera may be busy."))?
            .current_state
            != ServiceState::Stopped;
        if !running {
            return Ok((Self(None), None));
        }
        // Crash safety: release builds abort on panic, so Drop may never run.
        // The watchdog must exist before the stop is requested.
        ensure_watchdog();
        let r = stop_service(&s);
        // Keep the guard even if the stop timed out so Drop restarts it.
        let guard = Self(Some(s));
        Ok(match r {
            Ok(_) => (guard, Some("Background service paused while the camera is in use; auto-lock resumes when you leave the camera tabs.".into())),
            Err(e) => (guard, Some(format!("Could not pause the service ({e:#}); the camera may be busy."))),
        })
    }
}

impl Drop for ServicePause {
    fn drop(&mut self) {
        if let Some(s) = &self.0 {
            let _ = start_with_retry(s);
        }
    }
}

/// Restarts the service so it reads new settings.
pub fn restart() -> Result<()> {
    let s = open_control()?;
    ensure_watchdog();
    stop_service(&s).inspect_err(|_| {
        // A stop may have been requested; make sure it comes back.
        let _ = start_with_retry(&s);
    })?;
    start_with_retry(&s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watchdog_claimed_once() {
        let f = AtomicBool::new(false);
        assert!(claim_once(&f));
        assert!(!claim_once(&f));
        assert!(!claim_once(&f));
    }
}
