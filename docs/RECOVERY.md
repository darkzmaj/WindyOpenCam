# Emergency recovery

WindyOpenCam never modifies Windows sign-in. Whatever it does, your normal
PIN/password/Windows Hello unlock keeps working.

## The PC keeps locking right after I unlock

1. The service has a lock-storm guard: after 3 locks each within 15 s of an
   unlock it suspends enforcement for one hour (logged as `lock storm detected`).
2. Unlock, open **WindyOpenCam** from the Start Menu, untick auto-lock and
   press Save. Or pause it completely (elevated, from the install folder):
   ```powershell
   powershell -ExecutionPolicy Bypass -File "$env:ProgramFiles\WindyOpenCam\scripts\pause.ps1"
   ```
3. Or stop the service directly (needs only admin):
   ```powershell
   Stop-Service WindyOpenCam; Set-Service WindyOpenCam -StartupType Disabled
   ```
4. Last resort: boot into Safe Mode (the service is not registered for Safe
   Mode) and run `scripts\uninstall.ps1`, or `sc.exe delete WindyOpenCam`.

## Lost the authenticator (TOTP)

Only relevant to the advanced `woc-admin` setup; the app doesn't use TOTP.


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
