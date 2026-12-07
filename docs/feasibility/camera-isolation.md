# Feasibility: making the webcam usable only by the WindyOpenCam service

Status: research only, December 2026. Target: Windows 11 Pro build 26300.

Device (read on this machine, without elevation):

| Property | Value |
|---|---|
| Instance ID | `USB\VID_1BCF&PID_2281&MI_00\9&14110D22&0&0000` |
| Class | `Camera` `{CA3E7AB9-B4C3-4AE6-8251-579EF933890F}` |
| Driver | `usbvideo.inf` (inbox UVC) |
| `DEVPKEY_Device_SecuritySDS` | empty (no device-level descriptor) |
| `DEVPKEY_Device_Characteristics` | empty |
| `UpperFilters` | none |
| `EnableDshowRedirection` (Device Parameters) | absent, so DirectShow uses `ksproxy.ax` directly |

Goal: only `NT SERVICE\WindyOpenCam` (service SID
`S-1-5-80-3614318874-3647115991-2304895071-364160382-4221396566`, from `sc showsid`),
running as `NT AUTHORITY\LocalService`, can open the camera.

## Verdict

**Recommended mechanism:** set a **device-instance security descriptor** (and the
`FILE_DEVICE_SECURE_OPEN` characteristic) on the camera devnode with
`SetupDiSetDeviceRegistryPropertyW(SPDRP_SECURITY_SDS / SPDRP_CHARACTERISTICS)`, then
restart the device. The DACL grants `GENERIC_ALL` to SYSTEM and the WindyOpenCam service SID
only. It must **not** grant `LocalService` (S-1-5-19) or `NT SERVICE\FrameServer`.

**Required capture path:** the service must capture with **DirectShow through
`ksproxy.ax`, in-process**, or with raw Kernel Streaming IOCTLs. Both open the KS filter
directly with the service's own token. Media Foundation capture goes through Windows Camera
Frame Server. Frame Server runs as LocalService under its own service SID, so the lockdown
denies it, and MF capture fails for everyone, WindyOpenCam included.

The result is an inbox, driver-free mechanism that is reversible and needs no signing. It
denies every non-admin user-session app. It does **not** stop administrators or SYSTEM.

## Background findings

### Device object security descriptors

- PnP applies a device-instance security descriptor to **every device object in the
  stack**. If none is set, it applies the setup-class descriptor. If neither exists, it
  leaves the drivers' defaults.
  - https://learn.microsoft.com/en-us/windows-hardware/drivers/kernel/controlling-device-access
- Admin user-mode code can set it after installation with `SPDRP_SECURITY_SDS` (an SDDL
  string) or `SPDRP_SECURITY`, together with `SPDRP_CHARACTERISTICS`, `SPDRP_DEVTYPE` and
  `SPDRP_EXCLUSIVE`. The modern equivalent is `DEVPKEY_Device_SecuritySDS`.
  - https://learn.microsoft.com/en-us/windows-hardware/drivers/kernel/setting-device-object-registry-properties-after-installation
  - https://learn.microsoft.com/en-us/windows/win32/api/setupapi/nf-setupapi-setupdisetdeviceregistrypropertya
- It can also be set at install time with INF `AddReg` (`HKR,,Security,,"D:P(...)"`) in
  `DDInstall.HW`, or for a whole class in `ClassInstall32`. Not applicable here: shipping an
  INF for this device would replace the inbox `usbvideo.inf` binding and needs a signed
  catalog.
  - https://learn.microsoft.com/en-us/windows-hardware/drivers/install/creating-secure-device-installations
- The class-level equivalent is `DEVPKEY_DeviceClass_SecuritySDS` / `SPCRP_SECURITY_SDS`. It
  covers **every** camera on the machine.
  - https://learn.microsoft.com/en-us/windows-hardware/drivers/install/devpkey-deviceclass-securitysds

### Does the DACL cover the KS device interface?

- Applications open a camera through its device interface symbolic link, which ends in a
  reference string (for example `...{e5323777-...}\global`). That path resolves to
  `\Device\<PDO-or-FDO name>\GLOBAL`, which is an open **inside the device namespace**.
- Microsoft: unless `FILE_DEVICE_SECURE_OPEN` is set, namespace opens are "left entirely up
  to the driver". The device object ACL is not checked. With the flag set, the device
  descriptor applies to all namespace opens. The flag can be set in the registry
  (`SPDRP_CHARACTERISTICS`) and is checked at the top of the stack.
  - https://learn.microsoft.com/en-us/windows-hardware/drivers/kernel/controlling-device-namespace-access
- **Set both the descriptor and `FILE_DEVICE_SECURE_OPEN` (0x00000100).** Unverified:
  whether `ks.sys` / `usbvideo.sys` already set the flag or perform their own check. Either
  way, setting it explicitly is the documented way to make the ACL apply.

### Windows Camera Frame Server

- `FrameServer` runs as svchost `-k Camera` under `NT AUTHORITY\LocalService` (verified with
  `sc qc FrameServer`; its service SID is
  `S-1-5-80-3915894004-2104103821-3047269622-1811662266-774708259`). Its components run in
  Session 0.
  - https://learn.microsoft.com/en-us/windows-hardware/drivers/stream/frame-server-custom-media-source
- Frame Server "virtualizes a camera device" so that multiple clients can share it. MF and
  WinRT `MediaCapture` clients go through it. DirectShow goes through it only when the device
  opts into the **DShow Bridge** (`EnableDshowRedirection` bit 0x1, which loads
  `mfksproxy.dll`). Otherwise DirectShow loads `ksproxy.ax` and opens the KS filter directly
  in the calling process.
  - https://learn.microsoft.com/en-us/windows-hardware/drivers/stream/dshow-bridge-implementation-guidance-for-usb-video-class-devices
  - https://learn.microsoft.com/en-us/windows/win32/directshow/how-hardware-devices-participate-in-the-filter-graph
- Consequence: Frame Server opens the device **on behalf of all clients**. Granting the DACL
  to Frame Server (or to LocalService, which includes it) would give every user app the
  camera again. Isolation is only possible if Frame Server is **denied**.
- `HKLM\SOFTWARE\Microsoft\Windows Media Foundation\Platform\EnableFrameServerMode=0`
  appears only in Microsoft Q&A answers, is undocumented, and applies to the whole machine.
  **Do not use it.**

### Camera privacy settings: not an isolation mechanism

- Settings → Privacy & security → Camera. "Let desktop apps access your camera" is a single
  switch for **all** desktop apps, with no per-app control, and Microsoft describes it as
  "limited control" over apps that use "supported methods".
  - https://support.microsoft.com/en-us/windows/privacy/manage-app-permissions-for-a-camera-in-windows
- The `ConsentStore\webcam` values (HKLM and per-user) and the Policy CSP / Group Policy
  `LetAppsAccessCamera` govern packaged (Store) apps. The desktop toggle is enforced in the
  MF / Frame Server layer. Unverified whether it affects direct `ksproxy` / KS opens at all.
  - https://learn.microsoft.com/en-us/windows/client-management/mdm/policy-csp-privacy#letappsaccesscamera
- Any administrator, and often the user, can change these toggles. They are UX consent, not
  a security boundary. The Camera/AllowCamera policy disables the camera for everyone,
  WindyOpenCam included.

### Other options considered

| Option | Verdict |
|---|---|
| `SPDRP_EXCLUSIVE` (exclusive open) | Rejected. First come, first served: any app wins whenever the service restarts. It may also break `ksproxy`, which opens the filter and then its pins. |
| Upper filter driver (KMDF) that checks the caller's token in `EvtDeviceFileCreate` | Works, but needs a kernel driver: an EV certificate plus Partner Center **attestation signing** (loads on Windows 10/11 client with Secure Boot), **HVCI-compatible** code when Memory Integrity is on, and WHQL to ship through Windows Update. It gives nothing over an inbox DACL and adds kernel attack surface. Not recommended. https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-attestation and https://learn.microsoft.com/en-us/windows-hardware/drivers/install/kernel-mode-code-signing-policy--windows-vista-and-later- |
| Swap `usbvideo` for WinUSB and implement UVC in user mode (libusb/libuvc) | The strongest isolation, because the device stops being a camera to Windows. But it needs a signed INF catalog: self-signing would mean adding a certificate to the trust store, which weakens it. It also means reimplementing UVC and losing inbox driver fixes. Rejected for now. |
| Class-level `Security` on the Camera class | Valid as an opt-in "lock all cameras" mode. It also covers re-enumerated or new instances. |

## Recommended design

### Prerequisites (installer, elevated, one time)

1. The service runs as `NT AUTHORITY\LocalService`.
2. Put the service SID in the token: `sc.exe sidtype WindyOpenCam unrestricted` (or
   `ChangeServiceConfig2W(SERVICE_CONFIG_SERVICE_SID_INFO, SERVICE_SID_TYPE_UNRESTRICTED)`).
   Without it, `NT SERVICE\WindyOpenCam` is not in the token and the DACL denies the service
   too.
3. Capture backend: DirectShow with `ksproxy`, or raw KS. **Not** Media Foundation, WinRT
   `MediaCapture`, or MF-based Rust crates such as nokhwa's MSMF backend.

### Apply

All steps run from an elevated setup tool written in Rust against SetupAPI. There is no
inbox PowerShell cmdlet that *sets* this property.

1. Find the devnode: `SetupDiGetClassDevsW(&GUID_DEVCLASS_CAMERA, ...)`, then match
   hardware ID `USB\VID_1BCF&PID_2281&MI_00`. Lock **only** instances that match the
   configured VID/PID.
2. Save the originals to `%ProgramData%\WindyOpenCam\rollback.json` (ACL: SYSTEM +
   Administrators). Record `SPDRP_SECURITY_SDS` (it may be missing, so record
   `"absent"`), `SPDRP_CHARACTERISTICS` (it may be missing), the instance ID, and a
   timestamp. Refuse to apply if a rollback file already exists for that instance, so a
   second apply cannot overwrite the true originals.
3. Write the descriptor with `SetupDiSetDeviceRegistryPropertyW(SPDRP_SECURITY_SDS)`:
   ```
   D:P(A;;GA;;;SY)(A;;GA;;;S-1-5-80-3614318874-3647115991-2304895071-364160382-4221396566)
   ```
   - `P` (protected) blocks inheritance. Do not add `BA`, so elevated admin apps are denied
     too (admins can still roll back). Add `(A;;GA;;;BA)` only if a "maintenance" mode is
     wanted.
   - Compute the SID on the target machine with `sc showsid WindyOpenCam` /
     `LookupAccountNameW`. It is deterministic (SHA-1 of the uppercase service name), but
     look it up anyway rather than hard-coding it.
4. Write `SPDRP_CHARACTERISTICS` = original | `FILE_DEVICE_SECURE_OPEN` (0x100).
5. Restart the device so the stack is rebuilt with the new descriptor: run
   `SetupDiCallClassInstaller(DIF_PROPERTYCHANGE)` with `DICS_PROPCHANGE`, or
   `pnputil /restart-device "<instance id>"`.
6. Verify:
   - In the user session, opening the KS interface with `CreateFileW` returns
     `ERROR_ACCESS_DENIED`.
   - The Windows Camera app fails to start the camera.
   - The service gets frames.
   - Read the descriptor back and compare it with what was written.

### Rollback

1. Load `rollback.json` and match the instance ID.
2. Restore the security descriptor. If it was absent, delete the property: call
   `SetupDiSetDeviceRegistryPropertyW` with a `NULL` buffer and size 0 (unverified on this
   build). Otherwise write the saved SDDL back.
3. Restore `SPDRP_CHARACTERISTICS` the same way.
4. Restart the device (as in Apply step 5), confirm that the Windows Camera app works, then
   delete `rollback.json`.
5. The uninstaller must always run rollback **before** it removes the service. Otherwise the
   camera is left accessible only to a SID that no longer exists, and only SYSTEM and admins
   can fix it.

### Expected effect on other software

| Client | Path | After lockdown |
|---|---|---|
| Windows Camera app, Teams (new), WinRT apps | MF / `MediaCapture` → Frame Server | Fails (Frame Server denied); camera error such as 0xA00F4xxx (exact code unverified) |
| Chrome, Edge, Firefox (WebRTC) | Chromium uses MF by default with DirectShow fallback; Firefox uses its own WebRTC capture (DirectShow-based, unverified) | Fails on both paths |
| Discord desktop (Chromium/WebRTC) | As above | Fails |
| OBS "Video Capture Device" | DirectShow `ksproxy`, in the user's process | Fails (`ACCESS_DENIED` on filter open) |
| Elevated (admin) apps | Admin token, but BA is not in the DACL | Fails, unless BA is added |
| WindyOpenCam service | DirectShow `ksproxy` in the service process, service SID | Works |

### Residual risks

- **Admins and SYSTEM:** an admin can rewrite the descriptor, take ownership, or run code as
  SYSTEM. This is not a defence against the machine's administrators, by design.
- **Frame Server breakage:** Frame Server will log open failures. The FrameServerMonitor
  service may restart it. The Windows 11 "Allow multiple apps to use the camera" setting
  will not help. Unverified whether repeated failures cause any system-wide camera UI
  breakage for **other** cameras (should be none).
- **Re-enumeration:** this device has no USB serial number (instance ID
  `9&14110D22&0&0000` is derived from the port). Plugging it into another port, or a USB hub
  change, creates a **new devnode with no descriptor, so it is unlocked**. Mitigations:
  - The service watches for arrivals (`CM_Register_Notification` on
    `KSCATEGORY_VIDEO_CAMERA`). Reading `DEVPKEY_Device_SecuritySDS` works without
    elevation (verified). On an unlocked match, the service raises an alert and asks the user
    to re-run the elevated lock step.
  - Or use the opt-in class-level descriptor, which covers new instances.
- **Driver reinstall:** a device uninstall (Device Manager "Uninstall device"), a
  `pnputil /remove-device`, or a driver update that recreates the devnode can drop the
  instance property. Unverified whether a plain `usbvideo.inf` reinstall on the same devnode
  keeps it. The service should check on every start and alert.
- **DShow Bridge opt-in:** if a firmware or driver update sets `EnableDshowRedirection`,
  DirectShow in the service would go through Frame Server and fail. The service should check
  for this and report it clearly.
- **DirectShow is legacy.** Microsoft describes the old pipeline as being in maintenance
  mode, though it is still supported. The fallback is raw KS (`KsCreatePin` and IOCTLs),
  which has the same token semantics.
- **Camera indicator:** the LED is driven by the hardware or driver and still lights. The
  Windows privacy indicator / "in use" tracking may not show a direct KS client
  (unverified).

## Must be validated on hardware (in order)

1. With the descriptor and `FILE_DEVICE_SECURE_OPEN` applied, a normal user's
   `CreateFileW` on the KS interface path returns `ACCESS_DENIED`. Also try **without**
   `FILE_DEVICE_SECURE_OPEN` to learn whether KS enforces the check itself.
2. Windows Camera, Chrome, Discord and OBS all fail to open the camera.
3. A LocalService service with an unrestricted service SID captures frames through
   DirectShow/`ksproxy` (MJPEG and YUY2), before logon and after logon.
4. MF in the service fails as predicted (confirms the Frame Server path).
5. Camera privacy toggles off: does the service still capture? (Expected yes on the direct
   KS path.)
6. Rollback restores normal behaviour, including the "absent" property-delete case.
7. Unplug and replug into the same port and a different port: confirm which case keeps the
   lock.
8. Sleep/resume and selective-suspend cycles keep the lock and the service's capture alive.

## Verified vs unverified

**Verified:**
- Device facts in the table at the top (no descriptor, `usbvideo.inf`, `Camera` class, no
  `EnableDshowRedirection`), read on this machine without elevation.
- `FrameServer` runs as `NT AUTHORITY\LocalService` (`sc qc`). Service SIDs come from
  `sc showsid`.
- PnP applies the device or class descriptor to the whole stack. Namespace opens need
  `FILE_DEVICE_SECURE_OPEN` for the ACL to apply. Both properties can be set with SetupAPI
  by an admin (Learn).
- DirectShow uses `ksproxy.ax` unless the device opts into the DShow Bridge
  (`mfksproxy.dll` → Frame Server) (Learn and Microsoft Q&A).
- The desktop-app camera privacy toggle is all-or-nothing (Microsoft Support).

**Unverified:**
- Whether `ks.sys`/`usbvideo.sys` enforce the device ACL on `\GLOBAL` opens without the
  explicit flag.
- That MF capture inside a service always goes through Frame Server, with no documented
  per-process bypass (strongly indicated, not documented as an absolute rule).
- How camera privacy consent applies to direct KS opens from Session 0.
- Whether the instance descriptor survives a driver reinstall or update on the same devnode.
- That a `NULL`-buffer `SetupDiSetDeviceRegistryPropertyW` deletes the property.
- The exact error codes shown by the client apps.

Research note: the Perplexity MCP returned 401 (invalid API key), so this research used
WebSearch/WebFetch against Microsoft Learn.
