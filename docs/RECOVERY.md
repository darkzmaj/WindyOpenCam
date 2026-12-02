# Emergency recovery

WindyOpenCam never modifies Windows sign-in. Whatever it does, your normal
PIN/password/Windows Hello unlock keeps working.

## The PC keeps locking right after I unlock

1. The service has a lock-storm guard: after 3 locks each within 15 s of an
   unlock it suspends enforcement for one hour (logged as `lock storm detected`).
2. Unlock, open an elevated terminal and switch to report-only mode:
   ```powershell
   & "$env:ProgramFiles\WindyOpenCam\woc-admin.exe" mode diagnostic
   ```
3. If you cannot enter a TOTP code, stop the service instead (needs only admin):
   ```powershell
   Stop-Service WindyOpenCam; Set-Service WindyOpenCam -StartupType Disabled
   ```
4. Last resort: boot into Safe Mode (the service is not registered for Safe
   Mode) and run `scripts\uninstall.ps1`, or `sc.exe delete WindyOpenCam`.

## Lost the authenticator (TOTP)

Use one of your recovery codes at the TOTP prompt, then run
`woc-admin recovery-codes` and re-run setup if needed. If all codes are lost,
an administrator can delete `%ProgramData%\WindyOpenCam\admin.bin` and run
`woc-admin setup` again (administrators are trusted by design).

## Camera stopped working for other apps

Camera lockdown is not applied by the current release. If a future lockdown
was applied, `woc-admin` rollback restores the saved original device security
descriptor (see docs/feasibility/camera-isolation.md).

## Remove everything

```powershell
powershell -ExecutionPolicy Bypass -File scripts\uninstall.ps1 -RemoveData
```
