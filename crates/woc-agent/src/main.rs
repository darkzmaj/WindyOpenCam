// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Per-user session agent. Started at logon (HKLM Run key). It holds no
//! privileges: it locks the workstation when the verified service says so and
//! launches the admin-configured startup apps with the user's own token.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    agent::run();
}

#[cfg(windows)]
mod agent {
    use std::time::Duration;
    use woc_core::launch::{plan, StartupApp, Trigger};
    use woc_service::log::Logger;
    use woc_service::store;

    const MAX_LINE: usize = 256;
    /// Keyboard/mouse input this recent means someone is actively using the
    /// session (locally or through remote control), so a camera-based lock is
    /// skipped; the service retries while the lock condition persists.
    const ACTIVE_INPUT_MS: u32 = 2_000;

    fn ms_since_last_input() -> Option<u32> {
        use windows::Win32::System::SystemInformation::GetTickCount;
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        let mut li = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // SAFETY: li is a properly sized LASTINPUTINFO.
        unsafe { GetLastInputInfo(&mut li) }
            .as_bool()
            .then(|| unsafe { GetTickCount() }.wrapping_sub(li.dwTime))
    }

    fn single_instance() -> bool {
        use windows::core::w;
        use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::CreateMutexW;
        // SAFETY: static name; the handle is intentionally leaked for the process lifetime.
        match unsafe { CreateMutexW(None, true, w!("Local\\WindyOpenCamAgent")) } {
            Ok(_) => {
                // SAFETY: reads the calling thread's last-error value.
                let e = unsafe { GetLastError() };
                e != ERROR_ALREADY_EXISTS
            }
            Err(_) => false,
        }
    }

    fn logger() -> Logger {
        let dir = std::env::var_os("LOCALAPPDATA")
            .map(|d| std::path::PathBuf::from(d).join("WindyOpenCam"));
        let path = dir.and_then(|d| {
            std::fs::create_dir_all(&d)
                .ok()
                .map(|_| d.join("agent.log"))
        });
        Logger::new(path, false)
    }

    fn launch(apps: &[StartupApp], launched: &mut [bool], trigger: Trigger, log: &Logger) {
        let running = woc_win::process::running_image_paths().unwrap_or_default();
        for i in plan(apps, trigger, launched, &running) {
            let a = &apps[i];
            if a.delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(a.delay_ms));
            }
            match woc_win::process::spawn_detached(
                &a.path,
                &a.args,
                a.working_dir.as_deref(),
                a.minimized,
            ) {
                Ok(pid) => log.log(&format!("launched '{}' pid={pid}", a.name)),
                Err(e) => log.log(&format!("launch '{}' failed: {e:#}", a.name)),
            }
            launched[i] = true; // once per session even on failure (no retry storms)
        }
    }

    pub fn run() {
        if !single_instance() {
            return;
        }
        let log = logger();
        // Config is readable by Users and writable only by admins; the agent
        // cannot verify the MAC (key is service-only) but validates content.
        let cfg = match store::load_config(None) {
            Ok(c) => c,
            Err(e) => {
                log.log(&format!("config invalid, startup apps disabled: {e:#}"));
                woc_core::config::Config::default()
            }
        };
        // Startup apps belong to the owner account only: launching a
        // machine-wide list for every user would let one user plant code that
        // runs as another.
        let me = woc_win::session::current_user_sid().ok();
        let apps = if cfg.owner_sid.is_some() && cfg.owner_sid == me {
            cfg.startup.clone()
        } else {
            Vec::new()
        };
        let mut launched = vec![false; apps.len()];
        launch(&apps, &mut launched, Trigger::Logon, &log);

        let svc_sid = match store::service_sid() {
            Ok(s) => s,
            Err(e) => {
                log.log(&format!("cannot resolve service SID: {e:#}"));
                return;
            }
        };
        let mut last_err: Option<String> = None;
        loop {
            match woc_win::pipe::connect_verified(&svc_sid) {
                Ok(mut conn) => {
                    log.log("connected to service");
                    loop {
                        match conn.recv_line(MAX_LINE) {
                            Ok(l) if l.starts_with("lock ") => {
                                // Someone at the keyboard is exactly the threat for these reasons:
                                // never skip them for active input.
                                let always = matches!(&l[5..], "unverified_unlock" | "intruder");
                                if let Some(idle) = ms_since_last_input()
                                    .filter(|&i| !always && i < ACTIVE_INPUT_MS)
                                {
                                    log.log(&format!("lock ({}) skipped: active input {idle} ms ago (in use, e.g. remote control)", &l[5..]));
                                    continue;
                                }
                                let r = woc_win::session::lock_workstation();
                                log.log(&format!(
                                    "lock ({}) -> {:?}",
                                    &l[5..],
                                    r.map_err(|e| e.to_string())
                                ));
                            }
                            Ok(l) if l == "unlocked" => {
                                launch(&apps, &mut launched, Trigger::EveryUnlock, &log)
                            }
                            Ok(_) => {} // unknown lines are ignored
                            Err(e) => {
                                log.log(&format!("pipe closed: {e:#}"));
                                break;
                            }
                        }
                    }
                }
                Err(e) => {
                    let msg = format!("service not available: {e:#}");
                    if last_err.as_deref() != Some(msg.as_str()) {
                        log.log(&msg); // log changes only, not every retry
                        last_err = Some(msg);
                    }
                    std::thread::sleep(Duration::from_secs(3));
                    continue;
                }
            }
            last_err = None;
            std::thread::sleep(Duration::from_secs(3));
        }
    }
}
