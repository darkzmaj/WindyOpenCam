# SPDX-License-Identifier: GPL-3.0-only
# Copyright (C) 2026 WindyOpenCam contributors
#
# Builds the release zip and SHA256SUMS.txt into dist\. Run from a normal
# (non-elevated) PowerShell after `cargo build --release` and fetch-models:
#   powershell -ExecutionPolicy Bypass -File scripts\package.ps1 [-Version 0.1.0-alpha.1]

[CmdletBinding()]
param([string]$Version = "0.1.0-alpha.1")

$ErrorActionPreference = "Stop"
$Root = Resolve-Path (Join-Path $PSScriptRoot "..")
$Name = "WindyOpenCam-$Version"
$Dist = Join-Path $Root "dist"
$Stage = Join-Path $Dist $Name

if (Test-Path $Stage) { Remove-Item $Stage -Recurse -Force }
New-Item -ItemType Directory -Force $Stage, (Join-Path $Stage "models"), (Join-Path $Stage "scripts"), (Join-Path $Stage "assets"), (Join-Path $Stage "docs") | Out-Null

foreach ($f in "woc-service.exe", "woc-agent.exe", "woc-admin.exe", "woc-gui.exe") {
    $p = Join-Path $Root "target\release\$f"
    if (-not (Test-Path $p)) { throw "missing $p (run: cargo build --release)" }
    Copy-Item $p $Stage
}
Copy-Item (Join-Path $Root "models\*.onnx") (Join-Path $Stage "models")
foreach ($f in "install.ps1", "uninstall.ps1", "pause.ps1", "collect-logs.ps1") { Copy-Item (Join-Path $Root "scripts\$f") (Join-Path $Stage "scripts") }
Copy-Item (Join-Path $Root "assets\icon.ico") (Join-Path $Stage "assets")
foreach ($f in "README.md", "CHANGELOG.md", "LICENSE", "THIRD_PARTY_NOTICES.md", "SECURITY.md") { Copy-Item (Join-Path $Root $f) $Stage }
foreach ($f in "TESTING.md", "RECOVERY.md") { Copy-Item (Join-Path $Root "docs\$f") (Join-Path $Stage "docs") }

$zip = Join-Path $Dist "$Name.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path $Stage -DestinationPath $zip
$hash = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
Set-Content -Path (Join-Path $Dist "SHA256SUMS.txt") -Value "$hash  $Name.zip" -Encoding ascii
Write-Host "Built $zip ($([math]::Round((Get-Item $zip).Length / 1MB, 1)) MB)"
Write-Host "SHA256 $hash"
