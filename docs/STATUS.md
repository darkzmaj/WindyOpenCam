# Status and development tracker

Last updated: 2026-12-09. Version 0.1.0-alpha.1 (early alpha).

## Unreleased (2026-12-09): chair rule

- The owner stays in the camera's view when standing beside the desk, so
  "no person in view" never fired. Now: lock when the owner leaves the chair.
- Standing up: the last face before it vanished left through the top of the
  picture (or rose well above the learned seated height) without growing, and
  then no face for about 3 s. Leaning in (face grows) and bending or looking
  down (face drops) do not count.
- Otherwise: no human at the chair for about 3 s, where "at the chair" means
  PP-HumanSeg covers at least 15% of a strip around the learned chair position,
  or a strong person box (score 0.5 or more) spans it.
- Unit tests use person boxes and face positions recorded on the owner's PC.
  **Not yet confirmed live** with the installed service.

## Unreleased (2026-12-08): person detection

- The released 0.1.0-alpha.1 build was unreliable on the owner's PC. Its
  face-derived image-change signal read the same with the head turned or bent
  over as after leaving, so it either did not lock or locked while the owner
  was seated.
- Replaced by a person detector (NanoDet-Plus) on frames without a face. Lock
  needs about 3 s with no face and no person on any frame.
- Live test (75 s, console mode, no locking): person detected on every logged
  second the seated owner showed no face, including bending and head turns.
  **Not yet tested:** the walk-away lock with the installed service, and
  long-term CPU use.
- Offline checks on two test photos (`detects_people_in_photo`): the best
  person score stayed 0.63-0.77 with the image darkened to 50%, 25% and 12%
  brightness (scaled pixels only, no real sensor noise), and 0.40-0.76 with
  only part of the person in frame (top of the head, or shoulders only).
  The lock threshold is 0.2.
- Cost: about 32 ms per frame without a face, so up to about half of one CPU
  core at 15 fps while no face is visible. The service idles (0% CPU, about
  2 MB private memory) while the session is locked.
- `leave_only_person_signal_contract` pins the exact signals the pipeline
  sends: repeated person sightings and detector failures never lock, and
  3 s with nobody does.

## 0.1.0-alpha.1 at a glance

- Shipped configuration: the one-screen app, leave-only locking, any face
  counts as presence, seat region derived from the face, no calibration,
  enrollment or 2FA. See ARCHITECTURE "Simple mode".
- Tested on hardware: one PC (Windows 11 Pro 26300) with a Logitech BRIO.
  Leave-only locking with a *calibrated* seat region was confirmed by the
  owner. The face-derived seat region the app now uses is installed and
  reports `Present` and `seat_change=0.00` while seated, but the
  walk-away / look-away test has **not** been repeated with it yet.
- Installed size about 125 MB: four exes of 15-20 MB each and about 49 MB of
  models. The hand and recognition models (~44 MB) are unused in simple mode.
  Service working set about 81 MB. CPU in this mode has not been re-measured.
- Not done: code signing, MSI installer, testing on other cameras or PCs,
  long-running stability measurements, trimming unused models and code.

The sections below are the historical record from earlier development (the
old XWF-1080P camera and the full TOTP/enrollment design).

## Hardware and environment (measured)

| Item | Value |
|---|---|
| OS | Windows 11 Pro, build 26300 |
| Camera | XWF-1080P, `USB\VID_1BCF&PID_2281&MI_00`, Microsoft `usbvideo.inf` 10.0.26100.9974 (generic UVC), no IR/depth, no USB serial |
| Camera formats | NV12/MJPG 30 fps at 424x240 … 1920x1080; YUY2 640x480@30, 1080p@5 |
| Capture achieved | 640x480 negotiated, ~15–16.6 fps in a dim scene (auto-exposure likely throttling) |
| Toolchain | Rust 1.98.0 MSVC |
| TPM / Secure Boot | Not checked (needs elevation); not used by the design |

## Measured performance (real camera, release build)

Service in `--console` diagnostic mode, 640x480 capture, 5 fps analysis, 30 s sample, no face in view, not calibrated or enrolled:

| Metric | Result | Target |
|---|---|---|
| CPU (total, 28 logical CPUs) | 0.20 % (5.7 % of one core) | < 1 % |
| Working set avg / peak | 78 MB / 82 MB | < 100 MB |
| Private bytes | 45 MB | — |
| Network | none (no network code) | 0 |

Inference micro-benchmarks (synthetic frame, release, noisy because other builds ran in parallel, so treat as upper bounds):
YuNet 320x240: 10.3 ms mean / 14.8 ms p95; YuNet 640x480: 58.8 / 98.0 ms; SFace embed: 55.9 / 71.6 ms.
Embeddings are rate-limited to one round per 500 ms and only for frontal faces.

**Not yet measured:** CPU with a face in view and enrolled (embedding load), long-running stability, behaviour during gaming load.

## Test inventory

| Kind | Count | Status |
|---|---|---|
| Unit tests: woc-core (state machine, TOTP RFC 6238 vectors, replay, rate limit, recovery codes, config validation/MAC, calibration math, launch planner) | 40 | pass |
| Unit tests: woc-win (argv quoting via CommandLineToArgvW, service SID derivation, DPAPI, ACL/owner, atomic write, pipe roundtrip + owner verification + anti-squat, session queries, camera enumeration) | 15 | pass |
| Unit/integration: woc-vision (alignment math, NMS, pose, features, model loading + embedding norm) | 8 | pass |
| woc-admin (config key editing) | 1 | pass |
| Hardware: camera probe (enumerate, open, 60 frames) | 1 | pass |
| Hardware: service console run, CPU/memory | 1 | pass |
| Hardware: live face detection | 1 | **inconclusive**: no face detected in 10 s; unknown whether anyone was in view |
| Physical tests (head turns, leaving, occlusion, multiple people, lighting, lock/unlock, sleep/resume, reboot, unauthorized camera access) | — | **not performed**: needs you |
| Installation / service under SCM / agent / pipe as LocalService | — | **not performed**: needs approval (system change) |

## Acceptance criteria

| Criterion | State |
|---|---|
| Head-orientation logic (no lock on looking around; lock on rear-facing/absence) | Implemented + unit-tested; **not validated physically** |
| Local face recognition | Implemented (YuNet + SFace, pure Rust); **not validated on a real face** |
| Anti-spoofing | **Not achievable** on RGB-only hardware; documented (THREAT_MODEL T12, R5) |
| Windows unlock by face | **Blocked by platform**: no supported secure mechanism (feasibility report). Native unlock retained |
| Webcam isolation | Designed (device DACL + DirectShow/KS capture); **not implemented** (needs DirectShow capture path + hardware validation + your approval) |
| Protected settings with TOTP | Implemented (CLI). Native GUI **not implemented** |
| Auto start at boot | Install script (service auto start + HKLM Run agent); **not executed** |
| Startup app manager | Implemented (owner-only, ordering, delays, args, minimized, duplicate prevention, once per logon / every unlock); app discovery UI **not implemented** |
| Resource use | Measured within targets (idle scene) |
| Offline, no recordings | By construction (no network code, no frame writes) |
| Safe recovery/uninstall | Scripts + RECOVERY.md; lock-storm guard; **not executed** |
| Independent security review | 2 rounds; 6 high findings fixed or mitigated; round-2 fixes not yet re-reviewed |

## Decisions

| Decision | Rationale |
|---|---|
| No face unlock; lock-only + native unlock | Credential providers need a credential; Hello Face needs IR; WBF needs Microsoft signing. See feasibility/windows-authentication.md |
| Service as LocalService + service SID, agent in user session locks | Least privilege; LocalService cannot lock a session itself (accepted R3) |
| One-way pipe, owner-SID verification | Normal users cannot open a service's token; pipe owner cannot be forged by non-admins |
| tract (pure Rust) instead of onnxruntime | No native runtime to ship; measured cost acceptable |
| Skin-ratio + empty-seat model for rear/absence | Works with one RGB camera and no extra models; calibrated per setup; limits in R1/R2 |
| Diagnostic mode default; enforce requires calibration | Never lock before behaviour is validated on your setup |
| CLI admin instead of GUI (for now) | Security-critical paths first; GUI is remaining work |

## Security findings (review round 1)

| # | Severity | Finding | State |
|---|---|---|---|
| 1 | High | Intruder could inherit owner track indefinitely | Fixed (continuous track only, unknown kills track, intruder not cleared by unembedded frames) + tests |
| 2 | High | Non-admin could pre-create/own data dir; agent trusted unsigned config | Fixed (owner forced to BA, junction refusal, untrusted files removed, agent requires admin-owned config) |
| 3 | High | Pipe squatting disables locking | Mitigated (auto start, last instance never released, retries, owner check); residual T2 |
| 4 | High | Machine-wide startup apps → cross-user code execution | Fixed (owner_sid; apps only for owner) |
| 5 | Medium | Owner photo anywhere suppresses locks | Partially (seat ROI filter); residual T12 |
| 6 | Medium | Unverified face never times out | Fixed when enrolled |
| 7 | Medium | Stalled pipe client hangs service | Fixed (per-client queues/threads, cap 16) |
| 8 | Medium | Other users monitored; storm guard abusable | Fixed (owner session only; delivered locks only) |
| 9 | Medium | Camera not pinned | Fixed (calibrate pins device) |
| 10 | Medium | Agent mutex squat | Accepted (R7) |
| 11–15 | Low | Session id, camera stall, rear-off sentinel, tamper fallback, args readable | 11, 13, 14 fixed; 12 → R9; 15 documented |

## Security findings (re-review of fixes, round 2)

| # | Severity | Finding | State |
|---|---|---|---|
| N1 | High | 16 pipe slots exhaustible; agent refused | Fixed: one client per session (GetNamedPipeClientSessionId), newest replaces; delivery counted for the monitored session only |
| N2 | High | Another session's logoff paused monitoring | Fixed: pause only on events of the monitored/console session |
| N3 | Medium | Leaning out of seat region read as no face → rear lock | Fixed: out-of-region faces are presence, never owner |
| N4 | Medium | USB port change → camera-loss lock loop | Mitigated: log hint + `woc-admin repin-camera`; storm guard; R11 |
| N5 / #1 | Medium | Short track gap locked owner reading side monitor; track renewal unbounded | Fixed: gap 5 s, tracking bounded to 10 min after last real match (`track_max_unverified_ms`), then uncertainty timeout |
| N6 | Low | Owner lookup failure silently stopped monitoring | Fixed: lookup error → monitor |
| #2 residual | Low | Junction race during setup on pre-created dir | Documented R10 |
| #3 residual | Medium | Live squatter blocks locking | Documented T2 (local DoS of locking) |

A third review round has not been run on the round-2 fixes.

## Thumbs-up authorization and visual app (2026-12-02)

| Item | State |
|---|---|
| `woc-core::auth` state machine (face + liveness + fresh, tracked thumbs-up, association, integrity, single-use) | Implemented; 17 scenario tests incl. review regressions |
| Hand landmarks (MediaPipe palm + hand via tract) | Implemented; ~22 ms palm / ~36 ms palm+landmarks per 640x480 frame (synthetic); **not yet validated on a real hand** |
| Service: authorization while locked (owner session only, diagnostic backend) | Implemented; off by default (`[authorization] enabled`) |
| Windows unlock from authorization | **Blocked by platform** (no supported mechanism without a stored credential); backend interface ready for Windows Hello |
| Visual app `woc-gui` (setup/TOTP, live trackers, calibration/enrollment wizards, settings, authorization test) | Implemented; 18 tests; **not yet used against the real camera** |
| Security review round 3 (auth + app) | 3 high (photo, accomplice hand, frozen face), 3 medium, 5 low: all high/medium fixed; low: L3 classifier, L5 zeroize fixed; L1/L2 documented |
| Camera microphone | Disabled at the device level (`scripts/block-camera-mic.ps1`, `-Undo` restores) |

## Supported configuration (2026-12-07)

This is the only configuration tested on real hardware. Everything else in the
codebase is present but **not validated**; do not rely on it.

- Camera: Logitech BRIO (`USB\VID_046D&PID_085E`), IR sensor used by Windows Hello.
- **Unlock: Windows Hello Face only** (native Windows). WindyOpenCam never unlocks.
- **Lock: `presence.leave_only = true`** — lock only when nobody is in view:
  no face visible and the seat region differs from the last owner-visible frame
  by at least `gone_change` (0.70) continuously for `no_face_ms` (3 s), or the
  calibrated empty-seat model says empty. Measured seat change: 0.05–0.46 while
  seated with the head turned/low/high, 0.86–0.91 after leaving.
- Not locking for: head turned/low/high, unmatched faces, other people in view,
  turning around, camera loss, missing thumbs-up (all ignored in leave-only mode).
- Remote unlock (TeamViewer etc.) with nobody in front of the camera: no
  absence lock until a face is seen at the desk again.
- Agent never skips `unverified_unlock`/`intruder` locks for active input
  (not reached in leave-only mode).
- Service watchdog: a stalled camera read for 15 s exits the service so the
  service manager restarts it.
- Camera microphone disabled (`scripts/block-camera-mic.ps1`, BRIO default);
  only the user's chosen microphones remain enabled.

Not validated on hardware: thumbs-up authorization and the post-unlock
thumbs-up gate, rear-facing lock, intruder lock, uncertainty lock, camera-loss
lock. They are off in the supported configuration.

## Blockers / needs you

1. **Physical validation**: sit at the PC for `woc-admin calibrate`, `enroll`, `diagnose`.
2. **Approval to install** (service + HKLM Run), then validation that LocalService can capture the camera, resolve the session user and create the pipe with `O:<service SID>`.
3. **Camera lockdown**: needs a DirectShow/KS capture path (not built) and approval to change the device security descriptor.
4. **GitHub push**: local commits only until you approve pushing.

## Remaining work

Native settings GUI with diagnostic preview; DirectShow capture + camera lockdown apply/rollback; Windows app discovery for the launcher; camera-stall watchdog; FAR/FRR measurement with real enrollment; long-run soak and gaming-load measurements; signed release artifacts.
