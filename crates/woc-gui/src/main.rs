// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! WindyOpenCam app: camera / Windows Hello status and the auto-lock settings.
//! Runs elevated (settings are administrator-only); no extra login.

#![windows_subsystem = "windows"]

#[cfg(not(windows))]
fn main() {
    eprintln!("woc-gui only runs on Windows");
}

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod data;
#[cfg(windows)]
mod svc;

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

#[cfg(windows)]
fn main() -> eframe::Result {
    if !woc_win::session::is_elevated().unwrap_or(false) {
        // One-shot marker so a refused elevation cannot loop.
        if !std::env::args().any(|a| a == "--elevated") && elevate::relaunch().is_ok() {
            return Ok(());
        }
        return Ok(());
    }
    let icon = eframe::egui::IconData {
        rgba: include_bytes!("../../../assets/icon64.rgba").to_vec(),
        width: 64,
        height: 64,
    };
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("WindyOpenCam")
            .with_icon(icon)
            .with_inner_size([560.0, 430.0])
            .with_min_inner_size([480.0, 380.0]),
        ..Default::default()
    };
    eframe::run_native(
        "WindyOpenCam",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
