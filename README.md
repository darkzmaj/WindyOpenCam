# WindyOpenCam

Offline, open-source (GPL-3.0-only) webcam presence monitor for Windows 11.
It **locks** your PC when you turn fully around, leave your desk, are replaced
by someone else, or the camera disappears. Looking at other monitors, your
keyboard or your phone does **not** lock.

> **It never unlocks Windows.** Unlocking stays with native Windows sign-in
> (PIN, password, Windows Hello). With an ordinary RGB webcam there is no
> supported, secure way to unlock Windows from a face match without storing
> your password; see [docs/feasibility/windows-authentication.md](docs/feasibility/windows-authentication.md).

## Status

Pre-release (0.1). Implemented and unit-tested; **not yet validated end to end
on hardware**. See [docs/STATUS.md](docs/STATUS.md) for exactly what was tested,
measured and what remains.

## How it works

- `woc-service` (Windows service, LocalService + its own service SID) reads the
  camera, runs face detection (YuNet) and recognition (SFace) locally with a
  pure-Rust ONNX engine, and decides whether to lock.
- `woc-agent` (per user, at logon) locks the workstation when the verified
  service tells it to, and launches your configured startup apps as you.
- `woc-admin` (elevated + TOTP) is the protected control surface: setup,
  calibration, face enrollment, diagnostics, settings, startup apps.

Details: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) · [docs/THREAT_MODEL.md](docs/THREAT_MODEL.md)

Privacy: no network code, no telemetry, no recordings. Frames live only in
memory for the time it takes to analyse them. Only face embeddings and coarse
calibration values are stored, encrypted with DPAPI and protected by ACLs.

## Build

Requirements: Windows 10/11 x64, Rust 1.80+ (MSVC toolchain).

```powershell
powershell -ExecutionPolicy Bypass -File scripts\fetch-models.ps1
cargo build --release
cargo test --workspace
```

## Install

Elevated PowerShell, from the repository root:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\install.ps1
& "$env:ProgramFiles\WindyOpenCam\woc-admin.exe" setup
& "$env:ProgramFiles\WindyOpenCam\woc-admin.exe" calibrate
& "$env:ProgramFiles\WindyOpenCam\woc-admin.exe" enroll
& "$env:ProgramFiles\WindyOpenCam\woc-admin.exe" diagnose 120
```

The service starts in **diagnostic mode**: it logs `WOULD-LOCK` lines to
`%ProgramData%\WindyOpenCam\logs\service.log` but never locks. Only after the
diagnostics look right for your setup:

```powershell
& "$env:ProgramFiles\WindyOpenCam\woc-admin.exe" mode enforce
```

Uninstall: `scripts\uninstall.ps1` (add `-RemoveData` to delete data).
Emergency recovery: [docs/RECOVERY.md](docs/RECOVERY.md).

## License

GPL-3.0-only, see [LICENSE](LICENSE). Third-party components and model
licenses: [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). Security reports:
[SECURITY.md](SECURITY.md). The software comes with NO WARRANTY. "WindyOpenCam"
branding is not licensed under the GPL.
