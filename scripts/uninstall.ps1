# SPDX-License-Identifier: GPL-3.0-only
# Copyright (C) 2026 WindyOpenCam contributors
#
# Removes WindyOpenCam. Run elevated:
#   powershell -ExecutionPolicy Bypass -File scripts\uninstall.ps1 [-RemoveData]
# -RemoveData also deletes %ProgramData%\WindyOpenCam (config, encrypted face
# templates, TOTP secret, logs). Without it, data is kept for reinstall.
# Windows sign-in was never modified, so nothing there needs restoring.

[CmdletBinding()]
param([switch]$RemoveData)

$ErrorActionPreference = "Stop"
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw "Run this script elevated." }

$Name = "WindyOpenCam"
$Dest = Join-Path $env:ProgramFiles $Name

if (Get-Service $Name -ErrorAction SilentlyContinue) {
    Stop-Service $Name -Force -ErrorAction SilentlyContinue
    sc.exe delete $Name | Out-Null
}
Remove-ItemProperty -Path "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Run" -Name "WindyOpenCamAgent" -ErrorAction SilentlyContinue
Get-Process woc-agent, woc-gui -ErrorAction SilentlyContinue | Stop-Process -Force
Remove-Item (Join-Path $env:ProgramData "Microsoft\Windows\Start Menu\Programs\WindyOpenCam.lnk") -Force -ErrorAction SilentlyContinue
if (Test-Path $Dest) { Remove-Item $Dest -Recurse -Force }
if ($RemoveData) {
    $data = Join-Path $env:ProgramData $Name
    if (Test-Path $data) { Remove-Item $data -Recurse -Force }
    Write-Host "Data removed."
}
Write-Host "WindyOpenCam removed."
