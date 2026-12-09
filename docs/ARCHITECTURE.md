# Architecture

WindyOpenCam is an offline presence monitor. It **locks** Windows when you turn
fully around, leave, are replaced by someone else, or the camera disappears.
It does **not unlock** Windows; native Windows sign-in (PIN, password, Windows
Hello) stays the only way in. Why: [feasibility/windows-authentication.md](feasibility/windows-authentication.md).

## Simple mode (0.1.0-alpha.1, the shipped configuration)

The app (`woc-gui.exe`, Start Menu "WindyOpenCam", elevated) writes exactly
this configuration: `mode = enforce` (or `diagnostic` when auto-lock is off),
`presence.leave_only = true`, `presence.no_face_ms = <delay>`, and
`post_unlock`/`authorization` off. No TOTP, enrollment or calibration is used.
The config is still MAC-signed with a key in the DPAPI-protected service
secrets, which the app creates on first save.

Lock decision in this mode (`Presence::step`, leave-only branch):

- Any detected face, recognised or not, at any angle, means "someone is there".
- Chair rule. The chair position (`seat_x`) and the seated face height are
  learned from the face while you sit (smoothed, no setup step).
- If the face was last seen leaving upwards (touching the top edge after
  rising, or at least 0.2 above the seated position, at about the same size),
  you stood up: nobody at the chair, even if your body is still in view.
- Otherwise, on frames without a face, someone is at the chair if
  PP-HumanSeg (`woc-vision::segment`) marks at least 15% of the strip
  `seat_x +- 0.15` as human, or a NanoDet person box with score >= 0.5 spans
  `seat_x`. Before the chair is learned, any person with score >= 0.2 counts.
- Lock (`Reason::Absent`) only when nobody has been at the chair on any frame
  for `no_face_ms`. A single frame with a face or someone at the chair
  restarts the timer. The pipeline reports this to the presence monitor as
  `seat_change` 1.0 (nobody) or 0.0 (someone). If no detector ran, it never
  locks.
- Every other lock reason (rear-facing, intruder, uncertainty, unverified
  unlock) is suppressed.
- After a session unlock, nothing locks until a face has been seen
  (`remote_hold`), so remote unlocks with an empty desk stay unlocked.
- A watchdog exits the service (code 3) if the main loop stalls for 15 s
  (Media Foundation reads can hang). SCM failure actions restart it.

Why the chair rule: on the owner's PC the camera still sees the owner
standing beside the desk, as strongly as when seated (person score about 0.7,
and segmentation marked 25-50% of the frame as human). "Nobody in view" never
happened, so nothing locked. Why a person detector: the earlier image-change signal on a face-derived
region read 0.45-0.65 while the owner sat with the head turned or bent over,
overlapping the 0.6-0.7 seen after leaving, which caused both missed locks and
false locks. In a 75 s live test the person detector saw the seated owner on
every logged second without a face (scores 0.2-0.76). An empty room produced
occasional scores up to 0.24, which only delay a lock. The detector runs only
on frames without a face (about 32 ms per frame on the test PC). The rest of
this document describes the full design, most of which is switched off in
simple mode.

## Components

| Binary | Runs as | Responsibility |
|---|---|---|
| `woc-service.exe` | Windows service, `NT AUTHORITY\LocalService` + service SID `NT SERVICE\WindyOpenCam` (SidType unrestricted) | Camera capture, inference, presence state machine, session lock/unlock tracking (`SERVICE_CONTROL_SESSIONCHANGE`), lock decisions, named-pipe server |
| `woc-agent.exe` | Interactive user, started at logon (HKLM Run) | Connects to the pipe, **verifies the pipe object is owned by the service SID**, calls `LockWorkStation` on command, launches configured startup apps with the user's own token (owner account only) |
| `woc-admin.exe` | Elevated administrator + TOTP | TOTP enrollment, face enrollment, calibration, diagnostics, config edits, camera lockdown apply/rollback |

Libraries:

| Crate | Content | OS-specific |
|---|---|---|
| `woc-core` | Presence state machine, config schema + validation + MAC, TOTP, recovery codes, calibration math, launch planner, secret containers | No |
| `woc-vision` | Pure-Rust ONNX inference (tract): YuNet face detection, SFace embeddings, landmark pose, block grid, skin ratio | No |
| `woc-win` | Media Foundation capture, DPAPI, file ACLs/SDDL, named pipes with server verification, session lock, process spawning | Windows |

No database, no network code, no web runtime.

## Data flow

```
camera ──MF/DirectShow──▶ woc-service
   frame (RGB, in memory, reused buffer)
     ├─ YuNet detect (every analysed frame, 320x240 input)
     ├─ SFace embed (only frontal faces, rate-limited)  ─▶ cosine vs owner templates
     ├─ block grid ─▶ body presence vs empty-seat model
     └─ skin ratio in last head box
   Observation ─▶ PresenceMonitor (woc-core) ─▶ Assessment{state, lock?}
                                                   │ Enforce mode only
                                                   ▼
                              \\.\pipe\WindyOpenCam  "lock <reason>"
                                                   ▼
                                     woc-agent ─▶ LockWorkStation()
```

Frames are never written to disk. The frame buffer is overwritten every frame.

## Lock decision model

Implemented in [`woc-core/src/presence.rs`](../crates/woc-core/src/presence.rs).
Losing the face never locks by itself. Any detected face (any angle, partial,
unverified) counts as presence. Lock conditions need confirmed evidence:

| Condition | Evidence | Default confirm |
|---|---|---|
| Rear-facing | no face, body present, head-region skin ≤ calibrated threshold | 750 ms |
| Absent | body-presence below hysteresis band (enter 0.08 / exit 0.15) | 1000 ms |
| Intruder | confidently unknown **frontal** face, owner not visible | 1500 ms |
| Camera unavailable | no frames (policy `lock` by default) | 5 s |
| Prolonged uncertainty | body present, no face, not rear-facing | 120 s |
| Unverified unlock (opt-in) | native unlock, owner not recognised in window; suspended after N re-locks to prevent lockout loops | 10 s |

Owner track continuity: once recognised frontally, a non-frontal face
overlapping the owner box (IoU ≥ 0.3) remains the owner **only while it is
seen continuously** (gap ≤ 5 s) and for at most 10 minutes after the last
real identity match, so profile views and looking at side monitors are fine.
After a longer gap, or 10 minutes without a frontal re-match, the face must be
re-verified. A
confidently unknown frontal face in the owner box ends the track, an empty
seat ends it, and an intruder decision needs at least two confident
non-matches. Faces outside the calibrated seat region count as presence but
can never be the owner. When a face
is enrolled, a face that never verifies is subject to the 120 s uncertainty
timeout.

Only the configured owner account (`owner_sid`, recorded at setup) is
monitored; other users' console sessions are not.

Decisions are edge-triggered (one per episode). **Default mode is
`diagnostic`**: decisions are logged, never acted on, until you switch to
`enforce` through `woc-admin`.

## Storage (`%ProgramData%\WindyOpenCam`)

| File | Content | Protection |
|---|---|---|
| `config.toml` | Thresholds, mode, startup apps | DACL: SYSTEM/Admins full, service + Users read; HMAC-SHA256 in `config.mac` |
| `service.bin` | Owner face embeddings (128-d, no images), derived calibration, config MAC key | DPAPI (machine) + DACL: SYSTEM/Admins full, service SID read |
| `admin.bin` | TOTP secret, TOTP replay/rate-limit state, recovery code digests | DPAPI (machine) + DACL: SYSTEM/Admins only |
| `rollback.json` | Original camera device security descriptor | DACL: SYSTEM/Admins |

DPAPI machine scope binds blobs to this machine. The real access boundary is
the DACL; see the threat model for why administrators remain trusted.

## IPC

Named pipe `\\.\pipe\WindyOpenCam`, created by the service with
`FILE_FLAG_FIRST_PIPE_INSTANCE` and `PIPE_REJECT_REMOTE_CLIENTS`. SDDL
`O:<service SID>D:P(A;;GA;;;SY)(A;;GA;;;<service SID>)(A;;FR;;;IU)`: Interactive
Users get read only (no `FILE_CREATE_PIPE_INSTANCE`). Traffic is **one-way**
(service → agent): the service learns lock/unlock from SCM session
notifications, never from a client. The agent opens read-only and accepts the
pipe only if its **owner** is the `NT SERVICE\WindyOpenCam` SID, which a
non-admin cannot assign. Each client has its own bounded queue and writer
thread (a stalled client cannot block decisions); one client per session
(the newest replaces the older), at most 16. A lock counts as delivered only
if a client in the monitored session received it. Pause/resume follows only
the monitored console session's events. The
server never releases its last pipe instance. If the name is squatted, the
service logs it and keeps retrying; locking is unavailable until then (threat
model T2).

## Camera isolation

See [feasibility/camera-isolation.md](feasibility/camera-isolation.md). Plan: a
device security descriptor granting only SYSTEM and the service SID, plus
`FILE_DEVICE_SECURE_OPEN`, applied/rolled back by `woc-admin` with the original
descriptor saved. Media Foundation capture goes through the Frame Server, which
that descriptor blocks, so the locked-down mode needs a DirectShow/KS capture
path in the service. **Status: not yet applied or validated on hardware.**
