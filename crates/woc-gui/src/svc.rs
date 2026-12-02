// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Windows service control: status, pause while the GUI holds the camera
//! (this webcam cannot stream to two processes), restart after changes.

use anyhow::{bail, Result};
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

/// Starts `woc-admin restart-after <our pid>` (installed next to us) which
/// waits for this process to exit and then starts the service if stopped.
fn spawn_restart_watchdog() {
    let Some(admin) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("woc-admin.exe")))
    else {
        return;
    };
    if admin.is_file() {
        let _ = woc_win::process::spawn_detached(
            &admin,
            &["restart-after".into(), std::process::id().to_string()],
            None,
            true,
        );
    }
}

/// Pauses the service while the GUI uses the camera; restarts it when dropped.
pub struct ServicePause(Option<Service>);

impl ServicePause {
    /// Returns the guard and an optional note for the user.
    pub fn new() -> (Self, Option<String>) {
        match open_control().and_then(|s| stop_service(&s).map(|was| (s, was))) {
            Ok((s, true)) => {
                // Crash safety: release builds abort on panic, so Drop may never
                // run. A detached watchdog restarts the service once we exit.
                spawn_restart_watchdog();
                (
                Self(Some(s)),
                Some("Background service paused while the camera is in use; auto-lock resumes when you leave the camera tabs.".into()),
            )
            }
            Ok((_, false)) => (Self(None), None),
            Err(e) => (
                Self(None),
                Some(format!(
                    "Could not pause the service ({e:#}); the camera may be busy."
                )),
            ),
        }
    }
}

impl Drop for ServicePause {
    fn drop(&mut self) {
        if let Some(s) = &self.0 {
            if s.query_status()
                .is_ok_and(|st| st.current_state != ServiceState::Stopped)
            {
                return;
            }
            let _ = s.start::<&str>(&[]);
        }
    }
}

/// Restarts the service so it reads new settings.
pub fn restart() -> Result<()> {
    let s = open_control()?;
    stop_service(&s)?;
    s.start::<&str>(&[])?;
    Ok(())
}
