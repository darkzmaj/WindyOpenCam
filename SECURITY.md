# Security Policy

## Reporting a vulnerability

Please report suspected security vulnerabilities privately, through GitHub Security Advisories:

1. Open the repository at https://github.com/darkzmaj/WindyOpenCam.
2. Go to the **Security** tab.
3. Click **Report a vulnerability** and fill in the advisory form.

Do not open a public issue, pull request, or discussion for a suspected vulnerability. Public disclosure before a fix is available puts other users at risk.

Include, where you can:

- the affected version or commit,
- the platform and Windows version,
- a description of the issue and its impact,
- steps to reproduce, or a proof of concept.

## Response process

- **Acknowledgement:** within 7 days of your report.
- **Fix or mitigation:** target within 90 days of the report. Complex issues may take longer; we will tell you if the timeline changes.
- **Coordinated disclosure:** we will agree a disclosure date with you and publish a GitHub Security Advisory when a fix or mitigation is released. We ask that you keep the details private until then.
- **Credit:** we will credit you in the advisory and release notes if you want credit. Tell us how you would like to be named, or whether you prefer to remain anonymous.

## Supported versions

This project is pre-1.0. Only the **latest release** receives security fixes. Older releases are not supported; please update before reporting.

## Scope

### In scope

Examples of issues we want to hear about:

- **Camera access bypass:** the camera being used without the presence policy or the user's configured authorization.
- **IPC impersonation:** a local process connecting to or spoofing the service pipe as a trusted client.
- **Admin or TOTP bypass:** circumventing the administrator or time-based one-time password check.
- **Configuration or biometric template tampering:** modifying config or stored templates by a process that should not have write access, or bypassing their integrity protections.
- **Privilege escalation via startup applications:** a non-privileged user gaining elevated rights through the startup or autostart mechanism.
- **Lockout scenarios:** a flaw that locks a user out of their PC without the documented recovery path, or that prevents the recovery path from working.

### Out of scope

- Attackers who already hold administrator, SYSTEM, or kernel privileges. Such an attacker can already defeat any software running on the machine.
- Physical attacks on hardware, including tampering with the camera, the PC, or its storage.
- Presentation attacks against an RGB webcam (for example, a photo or video shown to the camera). This is a documented limitation; see `docs/THREAT_MODEL.md`.
- Issues in third-party software, operating system components, or hardware drivers that are not caused by this project.

## Important limitations

- The software is provided **without warranty**, as set out in sections 15 and 16 of the GNU General Public License v3.0 under which it is released.
- WindyOpenCam is a presence-based lock convenience. It is **not** a replacement for Windows authentication, and it does not provide the security guarantees of Windows Hello or a password.
- WindyOpenCam **never unlocks Windows**. It can only lock the workstation. Signing in always requires your normal Windows credentials.
- Presence detection with an ordinary RGB webcam can be fooled. Do not rely on it to protect sensitive data or systems against a determined attacker.
