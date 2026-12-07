# SPDX-License-Identifier: GPL-3.0-only
# Copyright (C) 2026 WindyOpenCam contributors
#
# Copies the last lines of the WindyOpenCam logs to the Desktop for a bug
# report. The logs contain timestamps, states and numbers only (no images).
# Run elevated (the log folder is admin-only):
#   powershell -ExecutionPolicy Bypass -File scripts\collect-logs.ps1 [-Lines 2000]

[CmdletBinding()]
param([int]$Lines = 2000)

$ErrorActionPreference = "Stop"
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw "Run this script elevated." }

$logs = Join-Path $env:ProgramData "WindyOpenCam\logs"
if (-not (Test-Path $logs)) { throw "No logs found at $logs" }
$out = Join-Path ([Environment]::GetFolderPath("Desktop")) ("WindyOpenCam-logs-" + (Get-Date -Format "yyyyMMdd-HHmmss") + ".txt")
$header = @(
    "WindyOpenCam log excerpt, $(Get-Date -Format s)",
    "Windows: $([Environment]::OSVersion.VersionString)",
    "Cameras: " + ((Get-PnpDevice -Class Camera, Image -PresentOnly -ErrorAction SilentlyContinue | ForEach-Object FriendlyName) -join ", "),
    ""
)
$body = foreach ($f in Get-ChildItem $logs -Filter *.log | Sort-Object Name) {
    "===== $($f.Name) ====="
    Get-Content $f.FullName -Tail $Lines
}
Set-Content -Path $out -Value ($header + $body) -Encoding UTF8
Write-Host "Saved: $out"
Write-Host "Review it before sharing; paste the lines around the time of the problem into your issue."
