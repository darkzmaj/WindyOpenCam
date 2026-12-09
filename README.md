<p align="center"><img src="assets/icon.png" width="128" alt="WindyOpenCam icon: a camera with a padlock"></p>

# WindyOpenCam

Locks your Windows PC when nobody is in front of it. You walk away, and the PC
locks a few seconds later. When you come back, Windows Hello Face signs you in
as usual.

Free and open source (GPL-3.0-only). Runs entirely on your PC.

> **Early alpha.** It has been tested on one PC with one camera. It may lock at
> the wrong moment or fail to lock. Don't rely on it as your only protection.
> No promises on features or timelines. See [Known limitations](#known-limitations)
> and please [send feedback](docs/TESTING.md).

## What it does

- **Locks when you leave.** You choose the delay in the app (default 3 s,
  range 2 s to 10 min).
- **Doesn't lock while you're there.** Looking away, down at your phone or up
  at another monitor doesn't count as leaving. It only locks when nobody is in
  view *and* the area where you sit has clearly changed.
- **Any person counts as "someone there".** It doesn't try to recognise you.
  Unlocking is done by Windows Hello, which does recognise you.
- **Never unlocks anything.** No password storage, no fake key presses, no
  changes to Windows sign-in.
- **Remote unlock friendly.** After a remote unlock (TeamViewer, RDP and
  similar) with nobody at the desk, it waits until someone is back before it
  can lock again.
- **Private.** No network code, no telemetry, no recordings, no saved images.
  Frames stay in memory just long enough to be analysed.

## Requirements

- Windows 11 x64 (Windows 10 may work but hasn't been tested).
- A webcam. A **Windows Hello Face (IR) camera** is strongly recommended so
  that unlocking is hands-free. Without one, it still locks and you unlock with
  your PIN or password.
- Administrator rights to install (it runs a small background service).

## Install

1. Download `WindyOpenCam-<version>.zip` from Releases and check it against
   `SHA256SUMS.txt`.
2. Unzip it, open PowerShell **as administrator** in that folder and run:
   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts\install.ps1
   ```
3. Open **WindyOpenCam** from the Start Menu, tick
   *Lock this PC when nobody is in front of it*, pick the delay and press
   **Save**.

The app has a single screen. It shows whether the camera, Windows Hello Face
and the background service are OK.

**Uninstall** (elevated): `powershell -ExecutionPolicy Bypass -File scripts\uninstall.ps1`.
Add `-RemoveData` to also delete settings and logs. **Pause** it without
uninstalling: `scripts\pause.ps1` (and `scripts\pause.ps1 -Resume`).

If it ever locks you out repeatedly, see [docs/RECOVERY.md](docs/RECOVERY.md).
Windows sign-in always keeps working, so you can always unlock.

## Known limitations

- Tested on **one** setup only: Logitech BRIO on Windows 11 Pro, one person at
  one desk, indoor lighting.
- Lock detection uses simple image-change measurements tuned on that setup.
  Other cameras, angles, lighting, a moving background (a TV, people walking
  behind you) or a pet on the chair may cause late locks or none.
- Very dark rooms: the colour camera may not see you, which can delay the lock.
- After a reconnect the camera can briefly be busy (Windows Hello uses it while
  you sign in). The service restarts itself if the camera stalls.
- No installer (.msi) yet, and the exes are **not code-signed**, so Windows
  SmartScreen may warn you.
- About 125 MB installed: four exes of 15-20 MB each plus about 49 MB of
  models. Some of the models are unused in this simple mode; this will shrink later.
- Locks when you leave your chair, even if the camera still sees you beside the
  desk: either your face leaves through the top of the picture (you stood up),
  or nothing human is at your chair for about 3 s. The chair position is learned
  from your face while you sit; there is no setup.
- While no face is visible, the person and body-outline detectors run on every
  frame (about 32 ms each on the test PC, so up to about one CPU core at 15 fps).
- English only.

## For developers

```powershell
powershell -ExecutionPolicy Bypass -File scripts\fetch-models.ps1
cargo build --release
cargo test --workspace
powershell -ExecutionPolicy Bypass -File scripts\package.ps1   # release zip + SHA256SUMS
```

Rust 1.80+ (MSVC). Components: `woc-service` (camera and detection, Windows
service), `woc-agent` (per-user, does the actual lock), `woc-gui` (the app).
`woc-admin` is an advanced command-line tool kept from earlier versions. Details:
[ARCHITECTURE](docs/ARCHITECTURE.md) · [THREAT_MODEL](docs/THREAT_MODEL.md) ·
[STATUS](docs/STATUS.md) · [CHANGELOG](CHANGELOG.md).

## License

GPL-3.0-only, see [LICENSE](LICENSE). Third-party components and model
licenses: [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). Security reports:
[SECURITY.md](SECURITY.md). Provided as is, with NO WARRANTY. The
"WindyOpenCam" name and icon are not licensed under the GPL.
