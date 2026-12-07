// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! Protected administration CLI. Every command requires an elevated
//! administrator token; every state-changing or diagnostic command also
//! requires a TOTP code (or a single-use recovery code).

#[cfg(not(windows))]
fn main() {
    eprintln!("woc-admin only runs on Windows");
}

#[cfg(windows)]
fn main() {
    const PAUSE: &str = "--pause-on-exit";
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let pause = args.iter().any(|a| a == PAUSE);
    args.retain(|a| a != PAUSE);
    let help = matches!(
        args.first().map(String::as_str),
        None | Some("help" | "-h" | "--help")
    );
    // Not elevated: relaunch through UAC in a new window instead of failing.
    if !help && !pause && !woc_win::session::is_elevated().unwrap_or(false) {
        match elevate::relaunch(&args, PAUSE) {
            Ok(code) => std::process::exit(code),
            Err(e) => {
                eprintln!("error: administrator rights are required and elevation failed: {e:#}");
                std::process::exit(1);
            }
        }
    }
    let r = admin::run(args);
    if let Err(e) = &r {
        eprintln!("error: {e:#}");
    }
    if pause {
        // The elevated window closes on exit; keep output readable.
        print!("\nPress Enter to close this window...");
        let _ = std::io::Write::flush(&mut std::io::stdout());
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    std::process::exit(if r.is_ok() { 0 } else { 1 });
}

#[cfg(windows)]
mod elevate {
    use anyhow::{bail, Result};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    /// Re-runs this executable with the same arguments via the UAC "runas"
    /// verb (the user approves the prompt), waits, and returns its exit code.
    pub fn relaunch(args: &[String], pause_flag: &str) -> Result<i32> {
        let exe = std::env::current_exe()?;
        let mut params: Vec<String> = args
            .iter()
            .map(|a| woc_win::process::quote_arg(a))
            .collect();
        params.push(pause_flag.to_string());
        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (file, p) = (wide(&exe.to_string_lossy()), wide(&params.join(" ")));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(p.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        println!("Administrator rights needed: approve the Windows prompt; woc-admin continues in a new window.");
        // SAFETY: info and the wide strings it points to outlive the call.
        unsafe { ShellExecuteExW(&mut info) }?;
        if info.hProcess.is_invalid() {
            bail!("no process handle returned");
        }
        let mut code = 1u32;
        // SAFETY: hProcess is a valid handle we own (SEE_MASK_NOCLOSEPROCESS).
        unsafe {
            WaitForSingleObject(info.hProcess, INFINITE);
            let _ = GetExitCodeProcess(info.hProcess, &mut code);
            let _ = CloseHandle(info.hProcess);
        }
        Ok(code as i32)
    }
}

#[cfg(windows)]
mod admin {
    use anyhow::{bail, ensure, Context, Result};
    use std::io::{BufRead, Write};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use woc_core::calibration::{seat_roi_from_faces, select_rear_feature, Calibration};
    use woc_core::config::{Config, Mode};
    use woc_core::identity::check_enrollment;
    use woc_core::launch::StartupApp;
    use woc_core::secrets::{AdminSecrets, ServiceSecrets};
    use woc_core::{hex, recovery, totp, unhex};
    use woc_service::pipeline::Pipeline;
    use woc_service::store;
    use woc_vision::{block_grid, estimate_pose, RgbImage};
    use woc_win::capture::Camera;

    const USAGE: &str = "woc-admin <command>
  setup                      first-time setup: TOTP enrollment, recovery codes, protected storage
  status                     show protection, enrollment and calibration status
  cameras                    list cameras and formats
  show-config                print the current configuration
  diagnose [seconds]         live orientation/decision readout (no images)       [TOTP]
  enroll [seconds]           enroll the owner's face (sit alone, look at screen) [TOTP]
  calibrate                  guided calibration of seat, poses and rear-facing   [TOTP]
  mode diagnostic|enforce    switch between report-only and locking              [TOTP]
  set <section.key> <value>  change one setting, e.g. set presence.rear_confirm_ms 900 [TOTP]
  app-add <name> <C:\\path.exe> [args..]  add a startup app                    [TOTP]
  app-remove <name>          remove a startup app                                [TOTP]
  export-config <file>       write config TOML to a file                         [TOTP]
  import-config <file>       validate and apply a config TOML file               [TOTP]
  recovery-codes             regenerate recovery codes                           [TOTP]
  forget-face                delete enrolled face templates                      [TOTP]
  repin-camera               pin the currently connected camera (after a port change) [TOTP]
  reset                      delete ALL WindyOpenCam data (config, secrets)      [TOTP]";

    fn now_unix() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    fn prompt(msg: &str) -> Result<String> {
        print!("{msg}");
        std::io::stdout().flush()?;
        let mut s = String::new();
        std::io::stdin().lock().read_line(&mut s)?;
        Ok(s.trim().to_string())
    }

    /// Second factor. Persists TOTP/recovery state on every attempt.
    fn authenticate() -> Result<AdminSecrets> {
        let mut a =
            store::load_admin_secrets()?.context("not set up; run `woc-admin setup` first")?;
        let secret = unhex(&a.totp_secret_hex).context("corrupt TOTP secret")?;
        let input = prompt("TOTP code (or recovery code): ")?;
        let ok = if input.len() == 6 {
            let r = totp::verify(&secret, &input, now_unix(), &mut a.totp_state);
            store::save_admin_secrets(&a)?;
            r.map_err(|e| anyhow::anyhow!("{e}"))?;
            true
        } else {
            if now_unix() < a.totp_state.locked_until {
                bail!("too many failures; try again later");
            }
            let mut digests: Vec<[u8; 32]> = a
                .recovery_digests
                .iter()
                .filter_map(|h| unhex(h).and_then(|v| v.try_into().ok()))
                .collect();
            let hit = recovery::consume(&mut digests, &input);
            a.recovery_digests = digests.iter().map(|d| hex(d)).collect();
            if !hit {
                totp::record_failure(&mut a.totp_state, now_unix());
            }
            store::save_admin_secrets(&a)?;
            if hit {
                println!(
                    "Recovery code accepted ({} left). Consider `woc-admin recovery-codes`.",
                    a.recovery_digests.len()
                );
            }
            hit
        };
        ensure!(ok, "authentication failed");
        Ok(a)
    }

    fn service_secrets() -> Result<ServiceSecrets> {
        store::load_service_secrets()?.context("service store missing; run `woc-admin setup`")
    }

    fn mac_key(s: &ServiceSecrets) -> Result<Vec<u8>> {
        unhex(&s.config_mac_key_hex).context("corrupt config MAC key")
    }

    fn load_cfg(s: &ServiceSecrets) -> Result<Config> {
        store::load_config(Some(&mac_key(s)?))
    }

    fn save_cfg(s: &ServiceSecrets, c: &Config) -> Result<()> {
        store::save_config(c, &mac_key(s)?)?;
        restart_service();
        Ok(())
    }

    fn open_service() -> Result<windows_service::service::Service> {
        use windows_service::service::ServiceAccess;
        use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
        let m = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
        Ok(m.open_service(
            store::SERVICE_NAME,
            ServiceAccess::STOP | ServiceAccess::START | ServiceAccess::QUERY_STATUS,
        )?)
    }

    /// Stops the service and waits until it has released the camera.
    /// Returns whether it was running.
    fn stop_service(s: &windows_service::service::Service) -> Result<bool> {
        use windows_service::service::ServiceState;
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

    /// Pauses the service while the admin tool uses the camera (this webcam
    /// cannot stream to two processes); restarts it when dropped.
    struct ServicePause(Option<windows_service::service::Service>);

    impl ServicePause {
        fn new() -> Self {
            match open_service().and_then(|s| stop_service(&s).map(|was| (s, was))) {
                Ok((s, true)) => {
                    println!("(Service paused while the camera is in use; auto-lock resumes afterwards.)");
                    Self(Some(s))
                }
                Ok((_, false)) => Self(None),
                Err(e) => {
                    println!("Note: could not pause the service ({e:#}); the camera may be busy.");
                    Self(None)
                }
            }
        }
    }

    impl Drop for ServicePause {
        fn drop(&mut self) {
            if let Some(s) = &self.0 {
                // Already restarted (e.g. by save_cfg after a settings change).
                if s.query_status().is_ok_and(|st| {
                    st.current_state != windows_service::service::ServiceState::Stopped
                }) {
                    return;
                }
                if let Err(e) = s.start::<&str>(&[]) {
                    println!("WARNING: could not restart the service ({e}); run: Start-Service WindyOpenCam");
                }
            }
        }
    }

    fn restart_service() {
        let r = (|| -> Result<()> {
            let s = open_service()?;
            stop_service(&s)?;
            s.start::<&str>(&[])?;
            Ok(())
        })();
        match r {
            Ok(()) => println!("Service restarted with the new settings."),
            Err(e) => {
                println!("Note: service not restarted ({e}). Changes apply at next service start.")
            }
        }
    }

    /// Captures frames for `secs`, calling `f(rgb, w, h, t_ms)` for each.
    fn capture(cfg: &Config, secs: u64, mut f: impl FnMut(&[u8], u32, u32, u64)) -> Result<()> {
        let mut cam = Camera::open(
            cfg.camera.device.as_deref(),
            cfg.camera.width,
            cfg.camera.height,
            cfg.camera.capture_fps,
        )?;
        let mut buf = Vec::new();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(secs) {
            let (w, h) = cam.read_frame(&mut buf)?;
            f(&buf, w, h, start.elapsed().as_millis() as u64);
        }
        buf.fill(0);
        Ok(())
    }

    fn countdown(msg: &str, secs: u64) -> Result<()> {
        prompt(&format!("{msg}\nPress Enter to start..."))?;
        for i in (1..=secs).rev() {
            print!("{i}.. ");
            std::io::stdout().flush()?;
            std::thread::sleep(Duration::from_secs(1));
        }
        println!("recording");
        Ok(())
    }

    fn setup() -> Result<()> {
        if store::load_admin_secrets()?.is_some() {
            bail!("already set up. Use `woc-admin reset` (TOTP) to start over.");
        }
        store::ensure_dirs()?;
        let secret = totp::generate_secret();
        println!("Add this account to your authenticator app (shown once, keep it private):\n");
        println!(
            "  {}\n  manual key: {}\n",
            totp::provisioning_uri(&secret, "admin"),
            totp::base32(&secret)
        );
        let mut a = AdminSecrets::default();
        a.version = 1;
        a.totp_secret_hex = hex(&secret);
        let mut confirmed = false;
        for _ in 0..3 {
            let code = prompt("Enter the current 6-digit code to confirm: ")?;
            match totp::verify(&secret, &code, now_unix(), &mut a.totp_state) {
                Ok(()) => {
                    confirmed = true;
                    break;
                }
                Err(e) => println!("  {e}"),
            }
        }
        ensure!(confirmed, "TOTP not confirmed; nothing was saved");
        let (codes, digests) = recovery::generate();
        a.recovery_digests = digests.iter().map(|d| hex(d)).collect();
        store::save_admin_secrets(&a)?;
        println!("\nRecovery codes (single use; store offline; shown once):");
        for c in &codes {
            println!("  {c}");
        }
        let mut s = store::load_service_secrets()?.unwrap_or_default();
        if s.config_mac_key_hex.is_empty() {
            s.version = 1;
            s.config_mac_key_hex = store::new_mac_key_hex();
            store::save_service_secrets(&s)?;
        }
        // Always start from defaults: never sign a config that existed before setup.
        let mut cfg = Config::default();
        let console = woc_win::session::active_console_session_id();
        cfg.owner_sid = woc_win::session::session_user_sid(console).ok().flatten();
        match (&cfg.owner_sid, woc_win::session::session_user(console).ok().flatten()) {
            (Some(_), Some(user)) => println!("\nOwner account: {user} (only this account is monitored and gets startup apps)"),
            _ => println!("\nWARNING: could not determine the console user; monitoring any user, startup apps disabled."),
        }
        store::save_config(&cfg, &mac_key(&s)?)?;
        println!("\nSetup complete. Mode is DIAGNOSTIC (no locking). Next: `woc-admin calibrate`, `woc-admin enroll`.");
        Ok(())
    }

    fn status() -> Result<()> {
        println!("data dir:   {}", store::data_dir().display());
        println!("set up:     {}", store::load_admin_secrets()?.is_some());
        match store::load_service_secrets()? {
            Some(s) => {
                println!("enrolled:   {} face templates", s.owner_templates.len());
                println!("calibrated: {}", !s.calibration_json.is_empty());
                match load_cfg(&s) {
                    Ok(c) => println!(
                        "mode:       {:?}\nstartup apps: {}",
                        c.mode,
                        c.startup.len()
                    ),
                    Err(e) => println!("config:     INVALID ({e:#})"),
                }
            }
            None => println!("service store: missing"),
        }
        println!("service SID: {}", store::service_sid()?);
        Ok(())
    }

    fn diagnose(secs: u64) -> Result<()> {
        let _pause = ServicePause::new();
        let s = service_secrets()?;
        let cfg = load_cfg(&s)?;
        let mut p = Pipeline::load(&store::models_dir(), cfg.clone(), Some(&s))?;
        let interval = 1000 / cfg.camera.analysis_fps.max(1) as u64;
        let mut last = 0u64;
        println!(
            "calibrated={} enrolled={} mode={:?}  (Ctrl+C to stop)",
            p.is_calibrated(),
            p.has_templates(),
            cfg.mode
        );
        capture(&cfg, secs, |rgb, w, h, t| {
            if t < last + interval {
                return;
            }
            last = t;
            let (o, d) = p.observe(rgb, w, h, t);
            let a = p.step(&o);
            let faces: Vec<String> = d
                .iter()
                .map(|f| {
                    format!(
                        "[s{:.2} yaw{:+.0} pitch{:+.0} sim{}]",
                        f.score,
                        f.yaw,
                        f.pitch,
                        f.similarity.map_or("-".into(), |v| format!("{v:.2}"))
                    )
                })
                .collect();
            println!(
                "{:>6}ms {:<18} body={:.2} skin={} held={}ms {} {}",
                t,
                format!("{:?}", a.state),
                o.body_presence,
                o.rear_evidence.map_or("-".into(), |v| format!("{v:.2}")),
                a.held_ms,
                faces.join(" "),
                a.lock
                    .map_or(String::new(), |r| format!("=> WOULD LOCK: {r:?}"))
            );
        })
    }

    fn enroll(secs: u64) -> Result<()> {
        let _pause = ServicePause::new();
        let mut s = service_secrets()?;
        let cfg = load_cfg(&s)?;
        let p = Pipeline::load(&store::models_dir(), cfg.clone(), None)?;
        countdown(
            "Sit alone in front of the camera, face the screen, move your head slightly.",
            3,
        )?;
        let mut samples: Vec<Vec<f32>> = Vec::new();
        let mut last = 0u64;
        let mut multi = 0;
        capture(&cfg, secs, |rgb, w, h, t| {
            if t < last + 300 || samples.len() >= 15 {
                return;
            }
            let img = RgbImage {
                width: w,
                height: h,
                data: rgb,
            };
            let Ok(faces) = p.detector().detect(&img, 0.9) else {
                return;
            };
            if faces.len() > 1 {
                multi += 1;
                return;
            }
            if let Some(f) = faces.first() {
                if estimate_pose(f).yaw.abs() <= 20.0 {
                    if let Ok(e) = p.recognizer().embed(&img, f) {
                        samples.push(e.to_vec());
                        last = t;
                    }
                }
            }
        })?;
        if multi > 0 {
            println!("Note: {multi} frames had more than one face and were ignored.");
        }
        check_enrollment(&samples, 5, 0.5).map_err(anyhow::Error::msg)?;
        s.owner_templates = samples;
        store::save_service_secrets(&s)?;
        println!(
            "Enrolled {} templates (embeddings only; no images stored).",
            s.owner_templates.len()
        );
        restart_service();
        Ok(())
    }

    /// Median of each rear signal [skin, weak face, exit yaw] for display.
    fn summary(v: &[[f32; 3]]) -> String {
        if v.is_empty() {
            return String::new();
        }
        let med = |i: usize| {
            let mut c: Vec<f32> = v.iter().map(|x| x[i]).collect();
            c.sort_by(|a, b| a.total_cmp(b));
            c[c.len() / 2]
        };
        format!(
            "; no-face medians: skin {:.2}, weak-face {:.2}, exit-yaw {:.2}",
            med(0),
            med(1),
            med(2)
        )
    }

    fn calibrate() -> Result<()> {
        let _pause = ServicePause::new();
        let mut s = service_secrets()?;
        let mut cfg = load_cfg(&s)?;
        // Pin the camera so a different (e.g. spoofing) device is not picked up later.
        if cfg.camera.device.is_none() {
            let cams = woc_win::capture::list_cameras()?;
            let cam = cams.first().context("no camera found")?;
            println!("Pinning camera: {}", cam.name);
            cfg.camera.device = Some(cam.symbolic_link.clone());
        }
        let mut p = Pipeline::load(&store::models_dir(), cfg.clone(), None)?;
        let (cols, rows) = (16u32, 12u32);
        let detect = |rgb: &[u8], w, h| {
            p.detector()
                .detect(
                    &RgbImage {
                        width: w,
                        height: h,
                        data: rgb,
                    },
                    0.7,
                )
                .unwrap_or_default()
        };

        countdown(
            "STEP 1/4  Leave the seat: step completely out of the camera's view.",
            5,
        )?;
        let mut grids: Vec<Vec<[f32; 3]>> = Vec::new();
        let mut faces_seen = 0;
        capture(&cfg, 3, |rgb, w, h, _| {
            if !detect(rgb, w, h).is_empty() {
                faces_seen += 1;
            }
            grids.push(block_grid(
                &RgbImage {
                    width: w,
                    height: h,
                    data: rgb,
                },
                cols,
                rows,
            ));
        })?;
        ensure!(
            !grids.is_empty() && faces_seen == 0,
            "a face was visible during the empty-seat step; repeat calibration"
        );
        let n = grids.len() as f32;
        let background: Vec<[f32; 3]> = (0..grids[0].len())
            .map(|i| {
                let mut m = [0f32; 3];
                for g in &grids {
                    for k in 0..3 {
                        m[k] += g[i][k] / n;
                    }
                }
                m
            })
            .collect();

        countdown("STEP 2/4  Sit normally and look at your main monitor.", 3)?;
        let mut boxes = Vec::new();
        let mut seated_grids = Vec::new();
        capture(&cfg, 4, |rgb, w, h, _| {
            for f in detect(rgb, w, h) {
                boxes.push([
                    f.bbox[0] / w as f32,
                    f.bbox[1] / h as f32,
                    f.bbox[2] / w as f32,
                    f.bbox[3] / h as f32,
                ]);
            }
            seated_grids.push(block_grid(
                &RgbImage {
                    width: w,
                    height: h,
                    data: rgb,
                },
                cols,
                rows,
            ));
        })?;
        let seat_roi = seat_roi_from_faces(&boxes)
            .context("no face detected while seated; check lighting and camera")?;
        let mut cal = Calibration {
            grid_cols: cols,
            grid_rows: rows,
            background,
            seat_roi,
            block_delta: 12.0,
            rear_threshold: None,
            rear_feature: None,
        };
        cal.validate().map_err(anyhow::Error::msg)?;
        let seated: Vec<f32> = seated_grids.iter().map(|g| cal.body_presence(g)).collect();
        let seated_min = seated.iter().copied().fold(1.0, f32::min);
        println!(
            "  seated body-presence min {seated_min:.2} (must stay above {:.2})",
            cfg.presence.absent_exit
        );

        let poses = [
            "look at your LEFT monitor",
            "look at your RIGHT/other monitor",
            "look at your UPPER monitor",
            "look DOWN at the keyboard",
            "look at your phone in your lap",
            "look UP at the ceiling",
            "lean FORWARD",
            "lean BACK",
        ];
        // Signals are measured exactly as the service does at runtime.
        let mut away: Vec<[f32; 3]> = Vec::new();
        let min_score = cfg.recognition.min_face_score;
        for (i, pose) in poses.iter().enumerate() {
            countdown(
                &format!(
                    "STEP 3/4 ({}/{})  Face your main monitor; when recording starts, {pose} and hold it.",
                    i + 1,
                    poses.len()
                ),
                2,
            )?;
            let (mut frames, mut with_face) = (0, 0);
            let mut feats: Vec<[f32; 3]> = Vec::new();
            capture(&cfg, 5, |rgb, w, h, _| {
                frames += 1;
                let img = RgbImage {
                    width: w,
                    height: h,
                    data: rgb,
                };
                match p.frame_features(&img, min_score) {
                    Ok((f, _)) if !f.is_empty() => with_face += 1,
                    Ok((_, Some(v))) => feats.push(v),
                    _ => {}
                }
            })?;
            println!(
                "  face visible in {with_face}/{frames} frames{}",
                summary(&feats)
            );
            away.extend(feats);
        }

        countdown("STEP 4/4  Face your main monitor; when recording starts, SLOWLY turn your head/chair fully around and stay turned.", 3)?;
        let mut rear: Vec<[f32; 3]> = Vec::new();
        let mut rear_face_frames = 0;
        capture(&cfg, 6, |rgb, w, h, _| {
            let img = RgbImage {
                width: w,
                height: h,
                data: rgb,
            };
            match p.frame_features(&img, min_score) {
                Ok((f, _)) if !f.is_empty() => rear_face_frames += 1,
                Ok((_, Some(v))) => rear.push(v),
                _ => {}
            }
        })?;
        println!(
            "  rear-facing frames: {} without face, {rear_face_frames} with a face{}",
            rear.len(),
            summary(&rear)
        );

        match select_rear_feature(&away, &rear) {
            Ok((f, t)) => {
                println!("  rear-facing signal: {f:?}, threshold {t:.3}");
                cal.rear_threshold = Some(t);
                cal.rear_feature = Some(f);
                cfg.presence.rear_threshold = t;
            }
            Err(e) => {
                println!("  WARNING: {e}");
                cal.rear_threshold = None;
                cal.rear_feature = None;
                cfg.presence.rear_threshold = 0.0; // rear detection off; uncertainty timeout applies
            }
        }
        if seated_min <= cfg.presence.absent_exit {
            println!("  WARNING: seated presence is weak; absence detection may misfire. Improve lighting or repeat.");
        }
        s.calibration_json = serde_json::to_string(&cal)?;
        store::save_service_secrets(&s)?;
        save_cfg(&s, &cfg)?;
        println!("Calibration saved (derived values only; no images). Verify with `woc-admin diagnose 60`.");
        Ok(())
    }

    /// Sets a dotted key in the config via its TOML representation, then validates.
    fn set_key(cfg: &Config, key: &str, value: &str) -> Result<Config> {
        let mut doc: toml::Value = toml::from_str(&cfg.to_toml())?;
        let parsed: toml::Value = toml::from_str(&format!("v = {value}"))
            .map(|t: toml::Table| t["v"].clone())
            .unwrap_or_else(|_| toml::Value::String(value.to_string()));
        let mut cur = &mut doc;
        let parts: Vec<&str> = key.split('.').collect();
        for p in &parts[..parts.len() - 1] {
            cur = cur
                .get_mut(*p)
                .with_context(|| format!("unknown section `{p}`"))?;
        }
        let last = parts[parts.len() - 1];
        let t = cur.as_table_mut().context("not a section")?;
        ensure!(
            t.contains_key(last) || key == "camera.device",
            "unknown key `{key}`"
        );
        t.insert(last.to_string(), parsed);
        Config::from_toml(&toml::to_string(&doc)?).map_err(anyhow::Error::msg)
    }

    pub fn run(args: Vec<String>) -> Result<()> {
        let cmd = args.first().map(String::as_str).unwrap_or("help");
        if matches!(cmd, "help" | "-h" | "--help") {
            println!("{USAGE}");
            return Ok(());
        }
        ensure!(
            woc_win::session::is_elevated()?,
            "run woc-admin from an elevated (Administrator) terminal"
        );
        let arg = |i: usize| args.get(i).map(String::as_str);
        match cmd {
            // Hidden: used by woc-gui as a crash watchdog. Only ever STARTS the
            // service (the safe direction), so it needs no TOTP.
            "restart-after" => {
                let pid: u32 = arg(1)
                    .and_then(|v| v.parse().ok())
                    .context("restart-after <pid>")?;
                use windows::Win32::Foundation::CloseHandle;
                use windows::Win32::System::Threading::{
                    OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
                };
                // SAFETY: plain handle open/wait/close on a pid.
                if let Ok(h) = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
                    unsafe {
                        WaitForSingleObject(h, INFINITE);
                        let _ = CloseHandle(h);
                    }
                }
                std::thread::sleep(Duration::from_secs(1));
                let s = open_service()?;
                if s.query_status()?.current_state
                    == windows_service::service::ServiceState::Stopped
                {
                    s.start::<&str>(&[])?;
                }
                Ok(())
            }
            // Rewrites config.toml in the current schema after an update. The
            // MAC over the old bytes is verified first and values are unchanged,
            // so this is not a settings change and needs no TOTP.
            "migrate-config" => {
                let s = service_secrets()?;
                let c = load_cfg(&s)?;
                store::save_config(&c, &mac_key(&s)?)?;
                println!("config.toml migrated to the current format (values unchanged).");
                Ok(())
            }
            "setup" => setup(),
            "status" => status(),
            "cameras" => {
                for c in woc_win::capture::list_cameras()? {
                    println!("{}\n  {}", c.name, c.symbolic_link);
                }
                Ok(())
            }
            "show-config" => {
                println!("{}", load_cfg(&service_secrets()?)?.to_toml());
                Ok(())
            }
            _ => {
                let _auth = authenticate()?;
                let s = service_secrets()?;
                match cmd {
                    "diagnose" => {
                        diagnose(arg(1).and_then(|v| v.parse().ok()).unwrap_or(60).min(3600))
                    }
                    "enroll" => enroll(
                        arg(1)
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(8)
                            .clamp(4, 30),
                    ),
                    "calibrate" => calibrate(),
                    "mode" => {
                        let mut c = load_cfg(&s)?;
                        c.mode = match arg(1) {
                            Some("diagnostic") => Mode::Diagnostic,
                            Some("enforce") => {
                                ensure!(
                                    !s.calibration_json.is_empty(),
                                    "calibrate before enabling enforce mode"
                                );
                                Mode::Enforce
                            }
                            _ => bail!("mode diagnostic|enforce"),
                        };
                        save_cfg(&s, &c)
                    }
                    "set" => {
                        let (Some(k), Some(v)) = (arg(1), arg(2)) else {
                            bail!("set <section.key> <value>")
                        };
                        let c = set_key(&load_cfg(&s)?, k, v)?;
                        ensure!(
                            c.mode != Mode::Enforce || !s.calibration_json.is_empty(),
                            "calibrate before enabling enforce mode"
                        );
                        save_cfg(&s, &c)
                    }
                    "app-add" => {
                        let (Some(name), Some(path)) = (arg(1), arg(2)) else {
                            bail!("app-add <name> <path> [args..]")
                        };
                        let mut c = load_cfg(&s)?;
                        ensure!(
                            !c.startup.iter().any(|a| a.name == name),
                            "an app named `{name}` exists"
                        );
                        let app = StartupApp {
                            name: name.into(),
                            path: path.into(),
                            args: args[3..].to_vec(),
                            order: c.startup.len() as i32,
                            ..Default::default()
                        };
                        app.validate().map_err(anyhow::Error::msg)?;
                        ensure!(app.path.is_file(), "{} does not exist", app.path.display());
                        c.startup.push(app);
                        save_cfg(&s, &c)
                    }
                    "app-remove" => {
                        let mut c = load_cfg(&s)?;
                        let n = c.startup.len();
                        c.startup.retain(|a| Some(a.name.as_str()) != arg(1));
                        ensure!(c.startup.len() < n, "no such app");
                        save_cfg(&s, &c)
                    }
                    "export-config" => {
                        let f = arg(1).context("export-config <file>")?;
                        std::fs::write(f, load_cfg(&s)?.to_toml())?;
                        Ok(())
                    }
                    "import-config" => {
                        let f = arg(1).context("import-config <file>")?;
                        let text = std::fs::read_to_string(f)?;
                        let c = Config::from_toml(&text).map_err(anyhow::Error::msg)?;
                        ensure!(
                            c.mode != Mode::Enforce || !s.calibration_json.is_empty(),
                            "calibrate before enabling enforce mode"
                        );
                        save_cfg(&s, &c)
                    }
                    "recovery-codes" => {
                        let mut a = store::load_admin_secrets()?.context("not set up")?;
                        let (codes, digests) = recovery::generate();
                        a.recovery_digests = digests.iter().map(|d| hex(d)).collect();
                        store::save_admin_secrets(&a)?;
                        println!("New recovery codes (old ones are now invalid):");
                        codes.iter().for_each(|c| println!("  {c}"));
                        Ok(())
                    }
                    "repin-camera" => {
                        let mut c = load_cfg(&s)?;
                        let cams = woc_win::capture::list_cameras()?;
                        let cam = cams.first().context("no camera found")?;
                        println!("Pinning camera: {}", cam.name);
                        c.camera.device = Some(cam.symbolic_link.clone());
                        save_cfg(&s, &c)
                    }
                    "forget-face" => {
                        let mut s = s;
                        s.owner_templates.clear();
                        store::save_service_secrets(&s)?;
                        restart_service();
                        println!("Face templates deleted.");
                        Ok(())
                    }
                    "reset" => {
                        ensure!(
                            prompt("Type RESET to delete all WindyOpenCam data: ")? == "RESET",
                            "cancelled"
                        );
                        for p in [
                            store::config_path(),
                            store::config_mac_path(),
                            store::service_store_path(),
                            store::admin_store_path(),
                        ] {
                            let _ = std::fs::remove_file(p);
                        }
                        restart_service();
                        println!("All data removed. The service now runs with defaults (diagnostic mode).");
                        Ok(())
                    }
                    _ => bail!("unknown command `{cmd}`\n{USAGE}"),
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn set_key_validates() {
            let c = Config::default();
            assert_eq!(
                set_key(&c, "presence.rear_confirm_ms", "900")
                    .unwrap()
                    .presence
                    .rear_confirm_ms,
                900
            );
            assert!(set_key(&c, "presence.rear_confirm_ms", "5").is_err());
            assert!(set_key(&c, "presence.nope", "5").is_err());
            assert!(set_key(&c, "nope.x", "5").is_err());
            assert_eq!(set_key(&c, "mode", "enforce").unwrap().mode, Mode::Enforce);
        }
    }
}
