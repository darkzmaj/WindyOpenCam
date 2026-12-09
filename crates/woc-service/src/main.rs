// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 WindyOpenCam contributors
//! WindyOpenCam service. Run under the SCM as LocalService, or with
//! `--console` for a foreground diagnostic run (never locks, no pipe).

#[cfg(not(windows))]
fn main() {
    eprintln!("woc-service only runs on Windows");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    if std::env::args().any(|a| a == "--console") {
        let (_tx, rx) = std::sync::mpsc::channel();
        return svc::worker(rx, true);
    }
    svc::dispatch()
}

#[cfg(windows)]
mod svc {
    use anyhow::Result;
    use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use windows_service::service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType, SessionChangeReason,
    };
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_service::{define_windows_service, service_dispatcher};
    use woc_core::config::{Config, Mode};
    use woc_service::log::Logger;
    use woc_service::pipeline::Pipeline;
    use woc_service::store;
    use woc_win::capture::Camera;
    use woc_win::pipe::PipeServer;

    pub enum Ctl {
        Stop,
        Locked(u32),
        Unlocked(u32),
    }

    define_windows_service!(ffi_main, service_main);

    pub fn dispatch() -> Result<()> {
        service_dispatcher::start(store::SERVICE_NAME, ffi_main)?;
        Ok(())
    }

    fn service_main(_args: Vec<std::ffi::OsString>) {
        let _ = run();
    }

    fn run() -> Result<()> {
        let (tx, rx) = std::sync::mpsc::channel::<Ctl>();
        let txh: Sender<Ctl> = tx.clone();
        let handler = move |c| match c {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = txh.send(Ctl::Stop);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::SessionChange(p) => {
                let id = p.notification.session_id;
                let _ = match p.reason {
                    SessionChangeReason::SessionLock
                    | SessionChangeReason::SessionLogoff
                    | SessionChangeReason::ConsoleDisconnect => txh.send(Ctl::Locked(id)),
                    SessionChangeReason::SessionUnlock | SessionChangeReason::SessionLogon => {
                        txh.send(Ctl::Unlocked(id))
                    }
                    _ => Ok(()),
                };
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        };
        let h = service_control_handler::register(store::SERVICE_NAME, handler)?;
        let status = |state, accept| ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accept,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::from_secs(5),
            process_id: None,
        };
        h.set_service_status(status(
            ServiceState::Running,
            ServiceControlAccept::STOP
                | ServiceControlAccept::SHUTDOWN
                | ServiceControlAccept::SESSION_CHANGE,
        ))?;
        let r = worker(rx, false);
        drop(tx);
        h.set_service_status(status(ServiceState::Stopped, ServiceControlAccept::empty()))?;
        r
    }

    /// One bounded queue per connected client; a dedicated writer thread per
    /// client does the blocking pipe write, so a client that never reads can
    /// only stall its own thread, never the decision loop.
    /// Keyed by the client's session id: one client per session, the newest
    /// replaces the older one, so other sessions cannot exhaust slots and the
    /// owner's agent always gets in.
    type Clients = Arc<Mutex<Vec<(u32, SyncSender<String>)>>>;

    const STORM_WINDOW_MS: u64 = 15_000;
    const STORM_COUNT: u32 = 3;
    const STORM_SUSPEND_MS: u64 = 3_600_000;
    const MAX_CLIENTS: usize = 16;
    const LOCK_RETRY_MS: u64 = 3_000;

    /// Sends to all clients; returns how many in `session` received it.
    fn broadcast(clients: &Clients, line: &str, session: u32) -> usize {
        let mut g = clients.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|(_, tx)| tx.try_send(line.to_string()).is_ok()); // full or closed → drop client
        g.iter().filter(|(s, _)| *s == session).count()
    }

    /// Pipe server thread. Creation is retried forever: if another process
    /// squats the name, the error is logged loudly and creation is retried
    /// (the squatter cannot pass the agent's owner check meanwhile).
    fn start_pipe(log: Arc<Logger>) -> Clients {
        let clients: Clients = Arc::default();
        let c2 = clients.clone();
        std::thread::spawn(move || {
            let mut warned = false;
            loop {
                let srv = match store::service_sid()
                    .and_then(|sid| PipeServer::create(&store::sddl_pipe(&sid)))
                {
                    Ok(s) => s,
                    Err(e) => {
                        if !warned {
                            log.log(&format!(
                                "ERROR cannot create pipe (squatted?): {e:#}; retrying"
                            ));
                            warned = true;
                        }
                        std::thread::sleep(Duration::from_secs(2));
                        continue;
                    }
                };
                log.log("pipe ready");
                loop {
                    match srv.accept() {
                        Ok(mut conn) => {
                            let Ok(session) = conn.client_session_id() else {
                                continue;
                            };
                            let mut g = c2.lock().unwrap_or_else(|e| e.into_inner());
                            g.retain(|(s, _)| *s != session); // replace this session's older client
                            if g.len() >= MAX_CLIENTS {
                                continue; // conn dropped (closed)
                            }
                            let (tx, rx) = std::sync::mpsc::sync_channel::<String>(8);
                            g.push((session, tx));
                            std::thread::spawn(move || {
                                for line in rx {
                                    if conn.send_line(&line).is_err() {
                                        break;
                                    }
                                }
                            });
                        }
                        Err(e) => {
                            log.log(&format!("pipe accept error: {e:#}"));
                            std::thread::sleep(Duration::from_millis(200));
                        }
                    }
                }
            }
        });
        clients
    }

    /// True if the session belongs to the configured owner (or no owner is set).
    fn owner_session(cfg: &Config, id: u32) -> bool {
        match &cfg.owner_sid {
            None => true,
            // A failed lookup monitors (the safe direction) rather than silently not monitoring.
            Some(owner) => match woc_win::session::session_user_sid(id) {
                Ok(Some(sid)) => &sid == owner,
                Ok(None) => false,
                Err(_) => true,
            },
        }
    }

    /// Loads config + secrets, applying the tamper policy.
    fn load(log: &Logger) -> (Config, Option<woc_core::secrets::ServiceSecrets>) {
        let secrets = match store::load_service_secrets() {
            Ok(s) => s,
            Err(e) => {
                log.log(&format!("ERROR service store unreadable: {e:#}"));
                None
            }
        };
        let key = secrets
            .as_ref()
            .and_then(|s| woc_core::unhex(&s.config_mac_key_hex));
        let cfg = match store::load_config(key.as_deref()) {
            Ok(c) => c,
            Err(e) => {
                // Tampered (MAC mismatch): keep enforcing if calibrated, so an
                // attacker cannot disable locking by corrupting the file.
                // MAC-valid but unparseable (schema change after an update):
                // report-only defaults, never surprise-lock the owner.
                let tampered = e.downcast_ref::<store::ConfigTampered>().is_some();
                log.log(&format!(
                    "ERROR {e:#}; using defaults ({})",
                    if tampered {
                        "tamper policy"
                    } else {
                        "diagnostic"
                    }
                ));
                let mut c = Config::default();
                let cal = secrets.as_ref().and_then(|s| {
                    serde_json::from_str::<woc_core::calibration::Calibration>(&s.calibration_json)
                        .ok()
                });
                if let (true, Some(cal)) = (tampered, cal) {
                    c.mode = Mode::Enforce;
                    c.presence.rear_threshold = cal.rear_threshold.unwrap_or(0.0);
                    // keep calibrated threshold
                }
                c
            }
        };
        (cfg, secrets)
    }

    pub fn worker(rx: Receiver<Ctl>, console: bool) -> Result<()> {
        let log_path = (!console).then(|| store::log_dir().join("service.log"));
        let log = Arc::new(Logger::new(log_path, console));
        let (cfg, secrets) = load(&log);
        let mut pipeline = match Pipeline::load(&store::models_dir(), cfg.clone(), secrets.as_ref())
        {
            Ok(p) => p,
            Err(e) => {
                log.log(&format!("FATAL cannot load models: {e:#}"));
                return Err(e);
            }
        };
        // Leave-only mode needs no calibration (seat region follows the face).
        let enforce = cfg.mode == Mode::Enforce
            && (pipeline.is_calibrated() || cfg.presence.leave_only)
            && !console;
        if cfg.mode == Mode::Enforce && !enforce {
            log.log("WARN enforce requested but not calibrated (or console run): running in diagnostic mode");
        }
        log.log(&format!(
            "started mode={} calibrated={} enrolled={}",
            if enforce { "enforce" } else { "diagnostic" },
            pipeline.is_calibrated(),
            pipeline.has_templates()
        ));
        let clients = (!console).then(|| start_pipe(log.clone()));

        let console_session = woc_win::session::active_console_session_id();
        let mut paused = !console
            && (woc_win::session::is_session_locked(console_session).unwrap_or(true)
                || !owner_session(&cfg, console_session));
        let mut last_ping = Instant::now();
        let mut monitored = console_session;
        let epoch = Instant::now();
        let now_ms = || epoch.elapsed().as_millis() as u64;
        let frame_interval = Duration::from_millis(1000 / cfg.camera.analysis_fps.max(1) as u64);
        let mut cam: Option<Camera> = None;
        let mut buf = Vec::new();
        let mut next_open = Instant::now();
        let mut last_state = None;
        let mut last_analyse = Instant::now() - frame_interval;
        let mut last_unlock_ms: Option<u64> = None;
        let mut quick_relocks = 0u32;
        let mut lock_sent_ms: Option<u64> = None;
        let mut suspended_until: Option<u64> = None;
        // Diagnostics: seat change vs the last owner-visible frame, faces seen.
        let (mut last_seat, mut last_faces): (Option<f32>, usize) = (None, 0);
        let mut last_seat_log = Instant::now();
        if paused {
            pipeline.monitor.on_session_locked();
        }
        // Thumbs-up authorization while locked (diagnostic backend only).
        use woc_core::auth::{AuthMachine, UnlockBackend};
        let backend = woc_core::auth::DiagnosticRgbBackend;
        let auth_enabled = !console
            && cfg.authorization.enabled
            && pipeline.has_templates()
            && pipeline.has_hand_model();
        if cfg.authorization.enabled && !auth_enabled {
            log.log(
                "WARN authorization enabled but face not enrolled or hand models missing; disabled",
            );
        }
        if cfg.post_unlock.require_thumbs_up && !auth_enabled {
            log.log("WARN post-unlock thumbs-up needs authorization enabled + enrolled face + hand models; using face-only check");
            pipeline.monitor.disable_thumbs_gate();
        }
        // With the post-unlock gate the camera is released while locked, so
        // Windows Hello can use it; the thumbs-up is checked after unlock.
        let locked_auth =
            auth_enabled && !(cfg.post_unlock.enabled && cfg.post_unlock.require_thumbs_up);
        let mut auth = AuthMachine::new(pipeline.auth_config());
        let mut last_phase = None;
        let new_nonce = || {
            let mut b = [0u8; 8];
            // No session at all if the OS CSPRNG fails (never a predictable nonce).
            getrandom::getrandom(&mut b)
                .ok()
                .map(|_| u64::from_le_bytes(b))
        };
        if paused && locked_auth {
            if let Some(n) = new_nonce() {
                auth.start_session(now_ms(), n);
            }
        }
        // Owner check of the console session, cached (WTS + account lookups are not free).
        let console_owner_now =
            || owner_session(&cfg, woc_win::session::active_console_session_id());
        let mut console_owner = (Instant::now(), console_owner_now());

        // Watchdog: a camera read can block forever (device re-enumerated,
        // stream taken by another client). If the loop stops for 15 s, exit
        // so the service manager restarts the service (failure actions).
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        let wd_start = Instant::now();
        let beat = Arc::new(AtomicU64::new(0));
        {
            let (beat, log) = (beat.clone(), log.clone());
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(2));
                let now = wd_start.elapsed().as_millis() as u64;
                if now.saturating_sub(beat.load(Relaxed)) > 15_000 {
                    log.log("WARN main loop stalled for 15 s (camera hang): exiting for restart");
                    std::process::exit(3);
                }
            });
        }

        loop {
            beat.store(wd_start.elapsed().as_millis() as u64, Relaxed);
            // Authorization only while the OWNER's session is on the console
            // (stops when another user switches in).
            if console_owner.0.elapsed() >= Duration::from_secs(2) {
                console_owner = (Instant::now(), console_owner_now());
            }
            let auth_active = paused && locked_auth && console_owner.1;
            if paused && !auth_active && auth.phase() != woc_core::auth::Phase::Inactive {
                auth.end_session();
            }
            // Control messages; block briefly while paused, poll while running.
            let msg = if paused && !auth_active {
                rx.recv_timeout(Duration::from_secs(1))
            } else {
                rx.try_recv().map_err(|e| match e {
                    std::sync::mpsc::TryRecvError::Empty => RecvTimeoutError::Timeout,
                    std::sync::mpsc::TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
                })
            };
            match msg {
                Ok(Ctl::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                // Pause only for events of the monitored (console) session, so
                // another user's logoff cannot stop monitoring of the owner.
                Ok(Ctl::Locked(id))
                    if id == monitored || id == woc_win::session::active_console_session_id() =>
                {
                    // Storm guard counts only real locks that we caused shortly after an unlock.
                    let t = now_ms();
                    if lock_sent_ms.is_some_and(|s| t.saturating_sub(s) < 5_000) {
                        if last_unlock_ms.is_some_and(|u| t.saturating_sub(u) < STORM_WINDOW_MS) {
                            quick_relocks += 1;
                        } else {
                            quick_relocks = 0;
                        }
                    }
                    lock_sent_ms = None;
                    paused = true;
                    pipeline.monitor.on_session_locked();
                    if let (true, Some(n)) = (locked_auth, new_nonce()) {
                        auth.start_session(now_ms(), n); // fresh session, fresh gesture
                        log.log("session locked: presence paused; authorization session started");
                    } else {
                        cam = None; // release the camera while locked
                        log.log("session locked: paused");
                    }
                }
                Ok(Ctl::Unlocked(id))
                    if id == woc_win::session::active_console_session_id()
                        && !owner_session(&cfg, id) =>
                {
                    log.log("non-owner session on console: not monitoring");
                }
                Ok(Ctl::Unlocked(id)) if id == woc_win::session::active_console_session_id() => {
                    paused = false;
                    monitored = id;
                    auth.end_session(); // no result survives an unlock
                    last_unlock_ms = Some(now_ms());
                    pipeline.monitor.on_session_unlocked(now_ms());
                    if pipeline.monitor.thumbs_gate_pending() {
                        if let Some(n) = new_nonce() {
                            auth.start_session(now_ms(), n); // gesture must be fresh, after the unlock
                            log.log("post-unlock: waiting for owner face + thumbs-up");
                        }
                    }
                    if let Some(c) = &clients {
                        broadcast(c, "unlocked", monitored);
                    }
                    log.log("session unlocked: monitoring");
                }
                _ => {}
            }
            if last_ping.elapsed() >= Duration::from_secs(5) {
                if let Some(c) = &clients {
                    broadcast(c, "ping", monitored); // prunes disconnected clients
                }
                last_ping = Instant::now();
            }
            if paused && !auth_active {
                cam = None; // never hold the camera while locked unless authorizing
                continue;
            }

            if cam.is_none() && Instant::now() >= next_open {
                match Camera::open(
                    cfg.camera.device.as_deref(),
                    cfg.camera.width,
                    cfg.camera.height,
                    cfg.camera.capture_fps,
                ) {
                    Ok(c) => {
                        log.log("camera opened");
                        cam = Some(c);
                    }
                    Err(e) => {
                        log.log(&format!("camera open failed: {e:#}"));
                        if cfg.camera.device.is_some() {
                            log.log("hint: the pinned camera was not found (moved to another USB port?). Run `woc-admin repin-camera`.");
                        }
                        next_open = Instant::now() + Duration::from_secs(2);
                    }
                }
            }
            let assessment = match cam.as_mut() {
                Some(c) => match c.read_frame(&mut buf) {
                    Ok((w, h)) => {
                        if last_analyse.elapsed() < frame_interval {
                            continue; // drop frames between analyses
                        }
                        last_analyse = Instant::now();
                        if paused {
                            // Locked: authorization only (presence monitoring is paused).
                            let device_ok = cfg.camera.device.is_some();
                            match pipeline.auth_frame(&buf, w, h, now_ms(), device_ok) {
                                Ok((fr, _)) => {
                                    let st = auth.step(&fr);
                                    if last_phase != Some((st.phase, st.hold)) {
                                        log.log(&format!(
                                            "auth phase={:?} hold={:?} gesture_frames={}",
                                            st.phase, st.hold, st.gesture_frames
                                        ));
                                        last_phase = Some((st.phase, st.hold));
                                    }
                                    if st.authorized {
                                        let r = backend.on_authorized(st.session);
                                        log.log(&format!("AUTHORIZED (face + liveness + fresh thumbs-up) backend={} -> {}", backend.name(), r.err().unwrap_or_else(|| "ok".into())));
                                    }
                                }
                                Err(e) => log.log(&format!("auth frame error: {e:#}")),
                            }
                            buf.fill(0);
                            continue;
                        }
                        // Post-unlock gate: owner face + fresh thumbs-up confirms the unlock.
                        if pipeline.monitor.thumbs_gate_pending()
                            && auth.phase() != woc_core::auth::Phase::Inactive
                        {
                            let device_ok = cfg.camera.device.is_some();
                            if let Ok((fr, _)) =
                                pipeline.auth_frame(&buf, w, h, now_ms(), device_ok)
                            {
                                if auth.step(&fr).authorized {
                                    pipeline.monitor.confirm_unlock();
                                    auth.end_session();
                                    log.log("post-unlock: CONFIRMED (owner face + thumbs-up)");
                                }
                            }
                        } else if !paused && auth.phase() != woc_core::auth::Phase::Inactive {
                            auth.end_session(); // window over: no result survives
                        }
                        let (obs, _) = pipeline.observe(&buf, w, h, now_ms());
                        last_seat = obs.seat_change;
                        last_faces = obs.faces.len();
                        pipeline.step(&obs)
                    }
                    Err(e) => {
                        log.log(&format!("camera read failed: {e:#}"));
                        cam = None;
                        next_open = Instant::now() + Duration::from_millis(500);
                        pipeline.camera_lost(now_ms())
                    }
                },
                None => {
                    std::thread::sleep(Duration::from_millis(200));
                    pipeline.camera_lost(now_ms())
                }
            };
            buf.fill(0); // do not keep the last frame around longer than needed

            let seat = last_seat.map_or("-".into(), |d| format!("{d:.2}"));
            if last_state != Some(assessment.state)
                || (!assessment.owner_visible && last_seat_log.elapsed() >= Duration::from_secs(1))
            {
                log.log(&format!(
                    "state {:?} body={} owner={} faces={last_faces} seat_change={seat} seat_x={} stood={} seg={} person={}",
                    assessment.state,
                    assessment.body_present,
                    assessment.owner_visible,
                    pipeline.seat_x.map_or("-".into(), |x| format!("{x:.2}")),
                    pipeline.stood_up,
                    pipeline
                        .human_frac
                        .map_or("-".into(), |f| format!("{f:.3}")),
                    pipeline.person_hits.as_ref().map_or("-".into(), |h| {
                        if h.is_empty() {
                            return "0.00".into();
                        }
                        h.iter()
                            .map(|p| {
                                let b = p.bbox;
                                format!(
                                    "{:.2}@{:.2},{:.2},{:.2},{:.2}",
                                    p.score, b[0], b[1], b[2], b[3]
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                ));
                last_state = Some(assessment.state);
                last_seat_log = Instant::now();
            }
            // A lock command not followed by a session lock (skipped by the agent
            // because of active input) is retried while the condition persists.
            if lock_sent_ms.is_some_and(|s| now_ms().saturating_sub(s) >= LOCK_RETRY_MS) {
                lock_sent_ms = None;
                pipeline.monitor.unlatch();
            }
            if let Some(reason) = assessment.lock {
                let tag = serde_json::to_string(&reason).unwrap_or_default();
                // Lock-storm guard: repeated locks shortly after each unlock mean
                // detection is misfiring; suspend enforcement so the owner is
                // never trapped in a lock loop.
                let t = now_ms();
                if enforce && quick_relocks >= STORM_COUNT && suspended_until.is_none_or(|s| t >= s)
                {
                    suspended_until = Some(t + STORM_SUSPEND_MS);
                    log.log("WARN lock storm detected: enforcement suspended for 1 hour; check calibration with `woc-admin diagnose`");
                }
                let suspended = suspended_until.is_some_and(|s| t < s);
                if enforce && !suspended {
                    let n = clients
                        .as_ref()
                        .map(|c| {
                            broadcast(c, &format!("lock {}", tag.trim_matches('"')), monitored)
                        })
                        .unwrap_or(0);
                    log.log(&format!("LOCK reason={tag} agents={n} seat_change={seat}"));
                    // If no session lock follows (agent skipped it: someone is
                    // actively using the PC, e.g. remote control), retry later.
                    lock_sent_ms = Some(t);
                    if n == 0 {
                        log.log("WARN no session agent connected; cannot lock");
                    }
                } else {
                    log.log(&format!(
                        "WOULD-LOCK ({}) reason={tag}",
                        if suspended { "suspended" } else { "diagnostic" }
                    ));
                }
            }
        }
        log.log("stopped");
        Ok(())
    }
}
