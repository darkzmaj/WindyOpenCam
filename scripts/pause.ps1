# SPDX-License-Identifier: GPL-3.0-only
# Fully pauses WindyOpenCam (no camera use, no locking, nothing at logon) without
# uninstalling it: enrollment, calibration and config stay in %ProgramData%.
# Run elevated:  scripts\pause.ps1          (pause)
#                scripts\pause.ps1 -Resume  (undo)
param([switch]$Resume)
$ErrorActionPreference = "Stop"
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw "Run this script elevated." }

$Name = "WindyOpenCam"
$RunKey = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Run"
$Agent = '"' + (Join-Path (Join-Path $env:ProgramFiles $Name) "woc-agent.exe") + '"'

if ($Resume) {
    Set-Service $Name -StartupType Automatic
    Start-Service $Name
    New-ItemProperty -Path $RunKey -Name "WindyOpenCamAgent" -Value $Agent -PropertyType String -Force | Out-Null
    # The agent must run as the signed-in user, not elevated: it starts at next logon.
    Write-Host "WindyOpenCam resumed. Start the agent unelevated (or sign out/in): $Agent"
} else {
    Get-Process woc-agent, woc-gui, woc-admin -ErrorAction SilentlyContinue | Stop-Process -Force
    Set-Service $Name -StartupType Disabled
    Stop-Service $Name -Force -ErrorAction SilentlyContinue
    Remove-ItemProperty -Path $RunKey -Name "WindyOpenCamAgent" -ErrorAction SilentlyContinue
    Write-Host "WindyOpenCam paused (service disabled, agent removed from logon)."
}
Get-Service $Name | Format-Table Name, Status, StartType -AutoSize
