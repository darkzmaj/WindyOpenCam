# Threat model

Status: initial model, v0.1. Re-review after any architectural change.

## What WindyOpenCam is and is not

- It is an **auto-lock** layer on top of native Windows sign-in. It makes an
  unattended unlocked session less likely.
- It is **not** an authentication factor and never unlocks Windows. An RGB
  webcam without IR/depth cannot provide presentation-attack resistance
  comparable to Windows Hello Face; see
  [feasibility/windows-authentication.md](feasibility/windows-authentication.md).
- Optional post-unlock face verification (off by default) is **policy**, not
  authentication: a photo of the owner can satisfy it.

## Simple mode (0.1.0-alpha.1)

The shipped app runs in leave-only mode (see ARCHITECTURE). What that changes:

- **It does not recognise anyone.** Any face counts as "someone is there", so
  another person sitting at your unlocked PC keeps it unlocked. Protection
  against that is Windows Hello / PIN when the PC *is* locked, plus the user's
  own habit of locking. This is a deliberate trade for zero false locks.
- **No 2FA on settings.** Changing settings needs administrator rights (UAC),
  nothing more. An administrator could always stop the service anyway.
- **No biometric data is stored.** No face templates are created in this mode.
  Frames stay in memory only.
- **Defeating it is easy for someone at the keyboard** (stand in view, cover
  the camera while still seated, kill the per-user agent). It protects
  against walking away and forgetting to lock, not against a determined
  local user.
- Delayed or missed locks are possible on setups unlike the tested one
  (moving backgrounds, pets, dark rooms). See README "Known limitations".

## Assets

1. The unlocked interactive session (primary).
2. Owner face embeddings (biometric-derived data).
3. TOTP secret and recovery codes (admin second factor).
4. Integrity of the configuration (mode, thresholds, startup apps).
5. Exclusive use of the camera (privacy).
6. Availability of the user's own access (no permanent lockout).

## Trust boundaries

| Principal | Trusted? | Notes |
|---|---|---|
| Kernel, SYSTEM, Administrators | **Trusted** | Can stop the service, rewrite files, change device ACLs, read DPAPI machine blobs. Out of scope by design. |
| Service (`LocalService` + service SID) | Trusted | Least-privilege account; no admin rights; cannot lock a session itself. |
| Interactive user (non-admin) | Partially | Owns the agent process; can kill it (see R3). Cannot write config/secrets. |
| Other local users / malware without admin | Untrusted | Must not read secrets, change config, impersonate the service, or use the camera (after lockdown). |
| Network | N/A | No listeners, no outbound traffic. |

## Threats and mitigations

| # | Threat | Mitigation | Residual |
|---|---|---|---|
| T1 | Someone uses the unattended unlocked PC | Rear-facing/absence/intruder locks with short confirmation; camera-loss fail-safe lock | Detection is heuristic; see R1, R2 |
| T2 | Pipe squatting so the agent never receives locks | Service starts at boot (auto start); agent accepts only a pipe **owned** by the service SID; server never releases its last instance; creation retried and logged | A non-admin process that grabs the name before the service creates it (e.g. during a service restart) denies locking until it exits. Same class as R3 (local DoS of locking), not an authentication bypass |
| T3 | Spoofed client influences decisions | One-way protocol; session state from SCM, not clients | — |
| T4 | Non-admin edits or pre-plants config | DACL (admin-only write); setup forces Administrators ownership of the data dir, refuses junctions, deletes untrusted files and always writes fresh defaults; service verifies HMAC (`config.mac`); agent (no MAC key) only uses a config whose file and directory are owned by SYSTEM/Administrators | — |
| T5 | Startup apps as privilege escalation | Apps launch only for the configured owner account, with that user's own token; absolute local `.exe` only, no shell, no UNC; list is admin-only | An exe in a folder the owner can write can be replaced by the owner (same privilege). Keep apps in admin-protected locations so other users cannot replace them. Arguments are readable by all local users |
| T6 | Biometric template theft | DPAPI machine scope + DACL (SYSTEM, Admins, service SID); embeddings only, no images; never logged | Admin/SYSTEM can read |
| T7 | Template substitution (enroll attacker's face) | Only the elevated, TOTP-gated admin tool writes the store | Admins trusted |
| T8 | TOTP brute force / replay | 6-digit code + elevated admin token required; ±1 step; replay prevention via persisted last step; persistent exponential rate limit shared with recovery codes; constant-time compare | Administrators can delete or roll back `admin.bin`: TOTP is friction against admins, not a boundary |
| T9 | Recovery code guessing | 80-bit single-use codes, SHA-256 digests only, same rate limiting path | — |
| T10 | Other apps use the camera (privacy) | Device security descriptor granting SYSTEM + service SID only (planned) | **Not yet applied/validated**; port change creates a new unprotected device instance (no USB serial) |
| T11 | Virtual camera / feed injection | Calibration pins the camera's symbolic link; the service opens only that device | A physical attacker can swap in a USB device presenting the same identity (this camera has no serial number) |
| T12 | Photo/video of the owner held in the seat region keeps the PC unlocked (suppresses all lock conditions) and passes post-unlock verification | Faces outside the seat region are ignored; post-unlock verification off by default and documented as non-authentication | **Accepted**: no effective RGB-only liveness |
| T13 | Permanent lockout | Never replaces or disables Windows sign-in; post-unlock re-lock suspended after N attempts; lock-storm guard (3 delivered locks each within 15 s of an unlock suspends enforcement for 1 h); only the owner session is monitored; Diagnostic mode default; enforce requires calibration; Safe Mode/uninstall documented | — |
| T14 | Sensitive data in logs/crash dumps | Logs carry states/reasons/scores only; secret types redact `Debug`; `panic = "abort"`; no frame dumps | A full memory dump by an admin can contain the current frame |
| T15 | DoS: camera blocked/covered | Camera-loss policy `lock` (fail closed); covering the lens reads as absence → lock | Can annoy the owner; adjustable |
| T16 | Supply chain | Lockfile, pinned model SHA-256, license audit, `cargo audit` in release checklist | — |

## Thumbs-up authorization (custom RGB backend)

Status: decision logic implemented and unit-tested (`woc-core/src/auth.rs`);
runs in **diagnostic mode only**. An authorization is logged, never used to
unlock: Windows provides no supported way for a third-party face/gesture
decision to unlock a session without a stored credential.

An authorization needs, in one session that starts at a Windows lock:
exactly one face, a fresh owner match (a real embedding match during the
gesture confirmation), a landmark-jitter liveness heuristic, a thumbs-up that
follows an observed no-thumbs-up baseline and is confirmed over several
frames, the hand geometrically associated with that face, no other thumbs-up
in view, the pinned camera, and no frozen-feed fingerprint. Results are
single-use and discarded on any lock/unlock.

| # | Scenario | Handling | Test |
|---|---|---|---|
| A1 | Owner face, no gesture | Never authorizes | `face_without_gesture_never_authorizes` |
| A2 | Thumbs-up, no face | Never authorizes | `gesture_without_face_never_authorizes` |
| A3 | Wrong or ambiguous identity + gesture | Any below-threshold similarity resets the session | `wrong_identity_with_gesture_never_authorizes` |
| A4 | Owner face + another person's hand | Wrist must be within 1.3 face widths and below the eyes, at a plausible size; ANY hand not attached to the face blocks progress; a second face even at a weak detector score blocks | `owner_face_with_another_persons_hand_never_authorizes`, `accomplice_hand_beside_owner_is_rejected`, `partly_visible_second_person_blocks` |
| A5 | Static photo (face + thumbs-up) | The baseline needs the owner's hand VISIBLY not in a thumbs-up for several frames (a covered thumb or missing hand does not count); the thumbs-up must come from the same tracked hand (no jumps); liveness is measured only on gesture frames; frozen feeds fail integrity. Liveness itself is a weak heuristic (landmark jitter), not reliable against a moving photo | `static_gesture_already_present_must_be_released_first`, `static_photo_is_rejected`, `covered_thumb_or_missing_hand_is_not_a_baseline`, `frozen_face_during_gesture_fails_liveness`, `hand_appearing_from_nowhere_is_not_a_transition` |
| A6 | Prerecorded video of owner doing the gesture | **Not reliably detectable** with RGB: a replay that shows a natural transition can pass | residual R12 |
| A7 | Replayed result / session replay | Results are single-use and discarded on every lock/unlock; a session is not started if the OS random generator fails. The session nonce is a label for logs/backends, not a cryptographic binding | `results_do_not_survive_a_new_lock_or_unlock` |
| A8 | Virtual camera / feed injection | Weak: `device_ok` only means a camera is pinned by its Media Foundation link (an administrator could re-pin a virtual camera); the frame fingerprint only catches bit-identical frames, not an injected still with noise | `untrusted_camera_is_rejected` (logic only) |
| A9 | Gesture false positives (flicker) | Multi-frame confirmation; one-frame flickers never accumulate | `brief_gesture_glitch_is_not_enough` |
| A10 | Lock/unlock oscillation | Authorization never unlocks; lock-storm guard for locking | T13 |

Native Windows Hello backend: Windows authenticates and unlocks by itself.
Supported mechanisms give no way to add a mandatory third-party gesture gate to
Hello, so with that backend the thumbs-up is not enforced for unlock.

## Residual risks (accepted, documented)

- **R1** Rear-facing detection is a skin-ratio heuristic on the last head box.
  Bald heads, hats, hoods, skin-coloured backgrounds, or poor light can confuse it.
  Calibration measures separability and warns; the bounded uncertainty timeout
  is the fallback.
- **R2** Background-difference body presence can be confused by large lighting
  changes or by objects left on the chair.
- **R3** The agent runs as the user and can be killed by the user, which
  disables locking for that session. A LocalService service cannot lock a
  session on its own. Running the service as LocalSystem would allow
  `WTSDisconnectSession`, but we rejected that to keep the camera and inference
  code out of SYSTEM.
- **R4** Before camera lockdown is applied, any process can open the camera.
- **R6** An attacker who keeps their face turned away (never frontal) while
  seamlessly taking over the owner's tracked position counts as the owner for
  up to `track_max_unverified_ms` (default 10 min) plus the uncertainty
  timeout (default 2 min).
- **R7** A process in the owner's session can pre-create the agent's
  single-instance mutex or kill the agent (R3 class).
- **R8** `every_unlock` startup apps launch on every native unlock, not only
  after face verification.
- **R10** Setup re-secures a pre-existing data directory by path; a user who
  pre-created it could race a junction swap during setup (run `install.ps1`,
  which creates the directory, before any untrusted user logs on).
- **R11** Moving the camera to another USB port makes the pinned device
  disappear: camera-loss locks until `woc-admin repin-camera`; the lock-storm
  guard limits the loop.
- **R9** A camera driver that stalls without returning an error blocks the
  capture loop (no camera-loss lock until it errors).
- **R12** A video replay (screen or injected feed through a device that passes
  the pinned-device check) showing the owner turning to the camera and making
  a thumbs-up can satisfy the authorization pipeline. The landmark-jitter
  liveness and transition requirement stop photos and frozen feeds, not video.
- **R13** Hand-to-face association is geometric: a second person standing
  directly behind/beside the owner with their hand in the owner's plausible
  hand region could be attributed to the owner (a second visible face blocks
  this; a hidden face does not).
- **R14** Authorization runs only while the owner's session is on the console;
  the camera stays on while locked only when authorization is enabled.
- **R5** RGB-only liveness is not achievable to a level comparable to IR/depth;
  no anti-spoofing claims are made.
