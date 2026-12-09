# SPDX-License-Identifier: GPL-3.0-only
# Copyright (C) 2026 WindyOpenCam contributors
#
# Installs WindyOpenCam. Run from an elevated PowerShell:
#   powershell -ExecutionPolicy Bypass -File scripts\install.ps1 [-Source <dir>]
# <dir> must contain woc-service.exe, woc-agent.exe, woc-admin.exe, woc-gui.exe and models\*.onnx
# (default: the folder above this script if it holds the exes, as in the
# release zip; otherwise target\release in a source checkout).
#
# What it changes (all reversible with scripts\uninstall.ps1):
#   - copies binaries to %ProgramFiles%\WindyOpenCam
#   - creates the WindyOpenCam service (LocalService, service SID unrestricted,
#     minimal privileges, delayed auto start, restart on failure)
#   - adds an all-users Start Menu shortcut "WindyOpenCam" for woc-gui.exe
#   - adds the agent to HKLM\...\Run (starts in each user's session at logon)
# It does NOT touch Windows sign-in, credential providers, camera ACLs or
# security policy. The service starts in DIAGNOSTIC mode (never locks).

[CmdletBinding()]
param([string]$Source = "")
if (-not $Source) {
    $Source = Join-Path $PSScriptRoot ".."
    if (-not (Test-Path (Join-Path $Source "woc-service.exe"))) { $Source = Join-Path $PSScriptRoot "..\target\release" }
}

$ErrorActionPreference = "Stop"
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw "Run this script elevated." }

$Name = "WindyOpenCam"
$Dest = Join-Path $env:ProgramFiles $Name
$Models = @{
    "face_detection_yunet_2023mar.onnx"   = "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4"
    "face_recognition_sface_2021dec.onnx" = "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79"
    "palm_detection_mediapipe_2023feb.onnx" = "78ff51c38496b7fc8b8ebdb6cc8c1abb02fa6c38427c6848254cdaba57fcce7c"
    "handpose_estimation_mediapipe_2023feb.onnx" = "db0898ae717b76b075d9bf563af315b29562e11f8df5027a1ef07b02bef6d81c"
    "object_detection_nanodet_2022nov.onnx" = "4b82da9944b88577175ee23a459dce2e26e6e4be573def65b1055dc2d9720186"
    "human_segmentation_pphumanseg_2023mar.onnx" = "552d8a984054e59b5d773d24b9b12022b22046ceb2bbc4c9aaeaceb36a9ddf24"
}

foreach ($f in "woc-service.exe", "woc-agent.exe", "woc-admin.exe", "woc-gui.exe") {
    if (-not (Test-Path (Join-Path $Source $f))) { throw "missing $f in $Source (build with: cargo build --release)" }
}
$modelSrc = if (Test-Path (Join-Path $Source "models")) { Join-Path $Source "models" } else { Join-Path $PSScriptRoot "..\models" }
foreach ($m in $Models.Keys) {
    $p = Join-Path $modelSrc $m
    if (-not (Test-Path $p)) { throw "missing model $p (run scripts\fetch-models.ps1)" }
    $h = (Get-FileHash -Algorithm SHA256 $p).Hash.ToLower()
    if ($h -ne $Models[$m]) { throw "model hash mismatch for $m" }
}

if (Get-Service $Name -ErrorAction SilentlyContinue) { Stop-Service $Name -Force -ErrorAction SilentlyContinue }
# Running binaries are locked by Windows; stop them so they can be replaced.
Get-Process woc-agent, woc-gui, woc-admin -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 500
New-Item -ItemType Directory -Force (Join-Path $Dest "models") | Out-Null
Copy-Item (Join-Path $Source "woc-service.exe"), (Join-Path $Source "woc-agent.exe"), (Join-Path $Source "woc-admin.exe"), (Join-Path $Source "woc-gui.exe") $Dest -Force
foreach ($m in $Models.Keys) { Copy-Item (Join-Path $modelSrc $m) (Join-Path $Dest "models") -Force }
Copy-Item (Join-Path $PSScriptRoot "..\assets\icon.ico") $Dest -Force
New-Item -ItemType Directory -Force (Join-Path $Dest "scripts") | Out-Null
foreach ($f in "uninstall.ps1", "pause.ps1", "collect-logs.ps1") { Copy-Item (Join-Path $PSScriptRoot $f) (Join-Path $Dest "scripts") -Force }
foreach ($f in "LICENSE", "THIRD_PARTY_NOTICES.md") {
    $p = Join-Path $PSScriptRoot "..\$f"; if (Test-Path $p) { Copy-Item $p $Dest -Force }
}
# Install dir: SYSTEM/Administrators full, everyone else read+execute (no user-writable binaries).
icacls $Dest /inheritance:r /grant:r "*S-1-5-18:(OI)(CI)F" "*S-1-5-32-544:(OI)(CI)F" "*S-1-5-32-545:(OI)(CI)RX" | Out-Null

$bin = '"' + (Join-Path $Dest "woc-service.exe") + '"'
if (-not (Get-Service $Name -ErrorAction SilentlyContinue)) {
    sc.exe create $Name binPath= $bin obj= "NT AUTHORITY\LocalService" start= auto DisplayName= "WindyOpenCam Presence Service" | Out-Null
}
sc.exe config $Name binPath= $bin obj= "NT AUTHORITY\LocalService" start= auto | Out-Null
sc.exe description $Name "Offline webcam presence monitor; locks the session when you leave or turn around. Never unlocks Windows." | Out-Null
sc.exe sidtype $Name unrestricted | Out-Null
sc.exe privs $Name SeChangeNotifyPrivilege | Out-Null
sc.exe failure $Name reset= 86400 actions= restart/5000/restart/10000/restart/60000 | Out-Null

New-ItemProperty -Path "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Run" -Name "WindyOpenCamAgent" `
    -Value ('"' + (Join-Path $Dest "woc-agent.exe") + '"') -PropertyType String -Force | Out-Null

# All-users Start Menu shortcut for the GUI (it elevates itself via UAC).
$lnk = Join-Path $env:ProgramData "Microsoft\Windows\Start Menu\Programs\WindyOpenCam.lnk"
$sc = (New-Object -ComObject WScript.Shell).CreateShortcut($lnk)
$sc.TargetPath = Join-Path $Dest "woc-gui.exe"
$sc.WorkingDirectory = $Dest
$sc.Description = "WindyOpenCam: auto-lock when nobody is at the PC"
$sc.IconLocation = (Join-Path $Dest "icon.ico") + ",0"
$sc.Save()

Start-Service $Name
Write-Host "Installed. Open 'WindyOpenCam' from the Start Menu to turn auto-lock on and set the delay."
Write-Host "Start the agent now or sign out/in:  Start-Process '$Dest\woc-agent.exe'"
