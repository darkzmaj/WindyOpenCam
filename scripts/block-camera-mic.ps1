# SPDX-License-Identifier: GPL-3.0-only
# Copyright (C) 2026 WindyOpenCam contributors
#
# Disables the webcam's built-in USB audio function (its microphone) so it
# does not exist for Windows or any application. The video function is left
# untouched. Run elevated:
#   powershell -ExecutionPolicy Bypass -File scripts\block-camera-mic.ps1          # block
#   powershell -ExecutionPolicy Bypass -File scripts\block-camera-mic.ps1 -Undo    # restore
#
# Matches every present audio interface of the camera (VID/PID, class MEDIA), so
# re-run it after plugging the camera into a different USB port: this camera
# has no serial number, and a new port creates a new (enabled) device entry.

[CmdletBinding()]
param(
    [switch]$Undo,
    [string]$VidPid = "VID_046D&PID_085E"  # Logitech BRIO (old camera: VID_1BCF&PID_2281)
)

$ErrorActionPreference = "Stop"
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw "Run this script elevated." }

# Audio function of the composite camera (class MEDIA). Never the camera (MI_00).
$audio = Get-PnpDevice -PresentOnly | Where-Object {
    $_.InstanceId -like "USB\$VidPid&MI_*" -and $_.Class -eq "MEDIA"
}
if (-not $audio) { throw "No audio interface found for $VidPid (camera unplugged?)" }

foreach ($d in $audio) {
    if ($Undo) {
        Enable-PnpDevice -InstanceId $d.InstanceId -Confirm:$false
        Write-Host "enabled  $($d.FriendlyName)  $($d.InstanceId)"
    } else {
        Disable-PnpDevice -InstanceId $d.InstanceId -Confirm:$false
        Write-Host "disabled $($d.FriendlyName)  $($d.InstanceId)"
    }
}
