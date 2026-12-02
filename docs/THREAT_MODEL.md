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
- **R5** RGB-only liveness is not achievable to a level comparable to IR/depth;
  no anti-spoofing claims are made.
