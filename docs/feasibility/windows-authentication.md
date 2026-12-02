# Feasibility: unlocking Windows from RGB face verification

Status: research only, December 2026. Target: Windows 11 Pro build 26300, generic UVC webcam
XWF-1080P (`USB\VID_1BCF&PID_2281&MI_00`, inbox `usbvideo.inf`, RGB only, no IR, no depth).

## Question

Is there a legitimate, supported way to unlock Windows from WindyOpenCam's face check
**without** any of these: storing a recoverable password, simulating input, autologon,
tampering with LSASS, or weakening authentication?

## Verdict

**No.** No supported Windows mechanism turns a third-party RGB face match into a Windows
logon or unlock without one of the things that are ruled out. Each path either needs a
secret it can hand to LSA (a password, a smart card, or a key behind a Windows-owned
gesture) or needs Microsoft-signed components that are not available for RGB face.

**Recommended design (the strongest supported option):**

1. Keep native Windows unlock: PIN, password, or Windows Hello (fingerprint or a future IR
   camera). WindyOpenCam never takes part in authentication.
2. WindyOpenCam adds **auto-lock**. When no face, or the wrong face, is seen for N seconds,
   it locks the workstation.
3. It adds **post-unlock verification**. Right after an unlock (`WTS_SESSION_UNLOCK`), it
   checks that the enrolled face is present and locks again on a mismatch or no face. This
   is a deterrent and presence policy, not authentication: an RGB camera without liveness
   detection can be fooled with a photo, so it must never be the only gate.
4. It adds **app launching** after a native logon (and optionally each unlock; not gated on face verification) (in the user's session, under the
   user's token).

## Mechanism-by-mechanism analysis

### 1. Credential Providers (ICredentialProvider)

- A credential provider is a COM DLL loaded by LogonUI. It collects input and **serializes a
  credential** (`ICredentialProviderCredential::GetSerialization`). LogonUI passes that
  credential to LSA, which calls the authentication package (Kerberos, MSV1_0, Negotiate).
  The provider itself never decides that a user is authenticated.
  - https://learn.microsoft.com/en-us/windows/win32/secauthn/credential-providers-in-windows
  - https://learn.microsoft.com/en-us/windows/win32/api/credentialprovider/nf-credentialprovider-icredentialprovidercredential-getserialization
- Standard serializations such as `KERB_INTERACTIVE_UNLOCK_LOGON` carry a username and
  **password**. Certificate logon needs a smart card or a virtual smart card, plus the PIN
  for it.
- A "face → unlock" provider would therefore have to store the password (DPAPI or LSA
  secret), and anything that can release it automatically can be made to release it.
  **Ruled out by the requirements.**
- A filter provider can only hide or wrap other providers. It cannot add authentication
  strength.
- **Blocker:** a provider is a front end that needs a secret. There is no "trust my face
  match" serialization.

### 2. Windows Hello Face

- Microsoft documents Windows Hello face as using "a camera specially configured for near
  infrared (IR) imaging", with a near IR sensor required. The inbox face engine and sensor
  adapters (`HelloFace.inf`, `FaceRecognitionEngineAdapter.dll`) are Microsoft components
  that only take IR-capable cameras.
  - https://learn.microsoft.com/en-us/windows-hardware/design/device-experiences/windows-hello-face-authentication
- Enhanced Sign-in Security (ESS) goes further. It needs ESS-capable camera firmware, the
  inbox UVC driver, an SDEV ACPI table and VBS isolation. When ESS is on, sensors that can't
  do ESS are not enumerated at all. External cameras are not ESS-capable.
  - https://learn.microsoft.com/en-us/windows-hardware/design/device-experiences/windows-hello-enhanced-sign-in-security
- **Blocker:** the XWF-1080P has no IR, so Hello Face is not possible on this hardware.
  Buying a Hello-certified IR webcam is the supported way to get face unlock, and it needs
  none of WindyOpenCam.

### 3. Windows Biometric Framework (WBF) third-party adapters

- WBF has sensor, engine and storage adapters. Third-party biometric service providers are
  **not supported**.
  - https://learn.microsoft.com/en-us/windows/win32/secbiomet/biometric-framework-terminology
- Sign-in with a third-party biometric unit (the `SystemSensor` configuration) requires
  adapters with the **Windows Hello signature**. That signature comes from a manual
  Microsoft review through Partner Center, and the OS enforces it: adapters without it don't
  load for Hello. The public process only covers **fingerprint** (FAR/FRR and presentation
  attack testing).
  - https://learn.microsoft.com/en-us/windows-hardware/drivers/biometric/windows-hello-driver-signing
  - https://learn.microsoft.com/en-us/windows-hardware/drivers/biometric/installing-a-biometric-driver
- No public Microsoft guidance exists for a third-party **face** engine adapter. An RGB-only,
  open-source (GPL) engine is not realistically going to get through a presentation attack
  review.
- **Blocker:** not available to an independent GPL project. Unverified: whether Microsoft
  would ever sign a third-party face engine. No public evidence that it does.

### 4. Custom LSA authentication package or SSP

- An authentication package is a DLL loaded into LSASS that implements `LsaApLogonUser*`.
  - https://learn.microsoft.com/en-us/windows/win32/secauthn/authentication-packages
- With LSA protection (RunAsPPL), LSASS only loads plug-ins signed by Microsoft (LSA plug-in
  signing through the Partner Center / WHQL path). Windows 11 22H2 and later turn LSA
  protection on by default for many new installs, and it is a core security baseline.
  - https://learn.microsoft.com/en-us/windows-server/security/credentials-protection-and-management/configuring-additional-lsa-protection
- Turning RunAsPPL off to load an unsigned package **weakens authentication** for the whole
  machine (credential theft gets easier). **Ruled out.**
- Even with signing, a package has to issue a logon session for a user based on a face
  match, which in effect creates a new, weak credential type. That is weakening
  authentication by design.
- **Blocker.**

### 5. TPM-backed key approaches

- Windows Hello (the NGC key container) keeps a per-user key in the TPM. Windows releases it
  only after a gesture verified by Windows: the PIN, or a Hello biometric from a signed WBF
  unit. No public API lets a third-party service supply that gesture.
  - https://learn.microsoft.com/en-us/windows/security/identity-protection/hello-for-business/how-it-works
- The only historical third-party unlock path was the **Windows Hello Companion Device
  Framework**: a UWP app plus an external device holding an HMAC key, with the secret sealed
  by the TPM. Microsoft has deprecated it, and it was designed for external companion
  devices (bands, phones), not host-camera biometrics. Unverified whether it still works on
  build 26300. Do not build on it.
  - https://learn.microsoft.com/en-us/windows/uwp/security/companion-device-unlock
- A self-made "TPM key unlocked by my service" still ends up handing a **password or
  certificate** to a credential provider (see 1). The TPM only protects the stored secret
  while it rests; the service can still release it on its own, so it is still a
  recoverable password in practice.
- **Blocker:** no supported path.

### 6. Secure Desktop and Session 0

- A WindyOpenCam service runs in Session 0, which is isolated: it has no access to the
  user's desktop or the Winlogon desktop and cannot interact with LogonUI.
  - https://learn.microsoft.com/en-us/windows/win32/services/interactive-services
- Feeding input into the secure desktop (simulated keystrokes, a UIAccess hack) would be
  input simulation. **Ruled out**, and it is blocked by design anyway.
- Locking from a service: `LockWorkStation` only works from a process on the interactive
  desktop, so a small per-user agent should call it. As a supported fallback, the service
  can call `WTSDisconnectSession` on the console session, which returns the console to the
  logon screen.
  - https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-lockworkstation
  - https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsdisconnectsession
- Session events (`WTS_SESSION_LOCK` / `WTS_SESSION_UNLOCK`) reach a service through
  `SERVICE_CONTROL_SESSIONCHANGE`. That is the trigger for post-unlock verification.
  - https://learn.microsoft.com/en-us/windows/win32/api/winsvc/nc-winsvc-lphandler_function_ex

### 7. Camera before logon for a LocalService service

- A UVC device is enumerated and started at boot whether or not anyone is logged on. A
  service running as `NT AUTHORITY\LocalService` starts before logon and can open the device
  if its token passes the device DACL. See `camera-isolation.md`.
- Windows Camera Frame Server (`FrameServer`, svchost `-k Camera`) runs as LocalService in
  Session 0, so it also works before logon (verified on this machine with `sc qc
  FrameServer`).
- Camera privacy consent (CapabilityAccessManager) is per user. Unverified how it applies to
  a Session 0 service before logon. Validate on hardware.
- **Achievable.** Seeing a face on the lock screen is possible, but it is only useful for
  telemetry or lock policy, because it cannot unlock anything (see 1 to 5).

### 8. Related inbox features worth reusing

- **Dynamic Lock** (locks when a paired Bluetooth phone goes out of range) only locks; it
  never unlocks. It is a good complement.
- **Presence sensing** (lock on leave, wake on approach) needs a HID presence sensor, not an
  RGB webcam. WindyOpenCam fills that role in software.
  - https://learn.microsoft.com/en-us/windows-hardware/design/device-experiences/sensors-presence-sensing

## Achievable vs blocker summary

| Capability | Status |
|---|---|
| Unlock Windows from RGB face, no stored secret | **Blocker** (all paths) |
| Unlock using a stored password + credential provider | Possible, but **ruled out** (recoverable secret) |
| Hello Face on XWF-1080P | **Blocker** (no IR, not ESS-capable) |
| Third-party WBF face engine | **Blocker** (needs Microsoft Hello signature, fingerprint-only process) |
| Custom LSA AP | **Blocker** (Microsoft signing + RunAsPPL; would weaken auth) |
| Auto-lock on absence or wrong face | **Achievable** (user agent `LockWorkStation`, or service `WTSDisconnectSession`) |
| Post-unlock re-verification and re-lock | **Achievable** (`SERVICE_CONTROL_SESSIONCHANGE`) |
| Launch apps after logon/unlock (not face-gated) | **Achievable** (per-user agent in the user session) |
| Camera usable by a service before logon | **Achievable** (validate privacy/consent behaviour) |

## Security notes for the recommended design

- Post-unlock verification can only make the machine *more* locked, never less. On any
  failure (camera missing, model error, timeout), the safe default is **do nothing**. Do not
  lock in a loop that locks the owner out, so add a back-off and a user-visible disable
  switch.
- Never present face presence as authentication in the UI. An RGB camera has no liveness
  detection, so a photo or video defeats it.
- The per-user agent must not hold elevated rights. It talks to the service over a named
  pipe whose DACL allows only the interactive user and the service SID.

## Verified vs unverified

**Verified (Microsoft Learn or this machine):**
- Hello Face requires a near IR camera; ESS requires ESS-capable built-in sensors and
  ignores the rest (Learn pages above).
- Third-party WBF BSPs are not supported; Hello-capable third-party adapters need a
  Microsoft Hello signature from a manual review that is documented for fingerprint only.
- Credential providers hand serialized credentials to LSA and do not authenticate on their
  own.
- LSA protection restricts LSASS plug-ins to Microsoft-signed code.
- `FrameServer` runs as `NT AUTHORITY\LocalService` in Session 0 (`sc qc FrameServer` on
  this machine; Learn "Frame Server Custom Media Source").
- The camera is a `Camera` class device on `usbvideo.inf` with no device-level security
  descriptor set (`Get-PnpDeviceProperty` on this machine).

**Unverified (must not be relied on without testing):**
- Whether the Companion Device Framework still works on build 26300 (deprecated; do not use).
- Whether Microsoft would sign a third-party face engine (no public evidence).
- How per-user camera privacy consent applies to a Session 0 service before logon.
- `WTSDisconnectSession` as a lock substitute on this build (documented; behaviour with Fast
  User Switching and Hello not tested).

Research note: the Perplexity MCP returned 401 (invalid API key), so this research used
WebSearch/WebFetch against Microsoft Learn.
