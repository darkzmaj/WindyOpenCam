// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! WindyOpenCam native admin app: status, live view, calibration, enrollment
//! and settings behind the same elevation + TOTP boundary as `woc-admin`.

#![windows_subsystem = "windows"]

#[cfg(not(windows))]
fn main() {
    eprintln!("woc-gui only runs on Windows");
}

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod auth;
#[cfg(windows)]
mod data;
#[cfg(windows)]
mod logic;
#[cfg(windows)]
mod svc;
#[cfg(windows)]
mod views;
#[cfg(windows)]
mod worker;

#[cfg(windows)]
mod elevate {
    use anyhow::{bail, Result};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    /// Starts this executable again through the UAC "runas" verb and returns
    /// without waiting; the caller then exits.
    pub fn relaunch() -> Result<()> {
        let exe = std::env::current_exe()?;
        let file: Vec<u16> = exe
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        // One-shot marker so a failed elevation cannot loop.
        let params: Vec<u16> = "--elevated".encode_utf16().chain(Some(0)).collect();
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // SAFETY: info and the wide string it points to outlive the call.
        unsafe { ShellExecuteExW(&mut info) }?;
        if info.hProcess.is_invalid() {
            bail!("no process handle returned");
        }
        // SAFETY: hProcess is a valid handle we own (SEE_MASK_NOCLOSEPROCESS).
        unsafe {
            let _ = CloseHandle(info.hProcess);
        }
        Ok(())
    }
}

/// Dev bypass (skip elevation and TOTP) exists in debug builds only.
#[cfg(all(windows, debug_assertions))]
fn dev_mode() -> bool {
    std::env::var("WOC_GUI_DEV").is_ok_and(|v| v == "1")
}
#[cfg(all(windows, not(debug_assertions)))]
fn dev_mode() -> bool {
    false
}

#[cfg(windows)]
fn main() -> eframe::Result {
    let dev = dev_mode();
    let mut fatal = None;
    if !dev && !woc_win::session::is_elevated().unwrap_or(false) {
        if std::env::args().any(|a| a == "--elevated") {
            fatal = Some("Administrator rights are required, but the elevated relaunch is still not elevated. Not relaunching again.".into());
        } else {
            match elevate::relaunch() {
                Ok(()) => return Ok(()),
                Err(e) => fatal = Some(format!("Administrator rights are required: {e:#}")),
            }
        }
    }
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("WindyOpenCam")
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([820.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "WindyOpenCam",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, dev, fatal)))),
    )
}
