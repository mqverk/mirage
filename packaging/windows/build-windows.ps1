# Mirage — Windows build script
#
# Mirage is a pure-Rust browser built on Servo 0.9. There is no prebuilt
# Windows binary in this release because Servo's SpiderMonkey dependency
# (mozjs_sys) cannot be cross-compiled from Linux — it must be built on
# Windows itself. This script does that build and then wraps the result in
# the NSIS installer.
#
# Requirements (install once):
#   - Rust 1.95 or newer          https://rustup.rs
#   - Visual Studio 2022 Build Tools with "Desktop development with C++"
#   - Python 3.11+                (mozjs_sys build system)
#   - NSIS 3.x                    https://nsis.sourceforge.io
#   - Git
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File build-windows.ps1
#
# Output:
#   target\release\mirage.exe
#   packaging\windows\Mirage-Setup-x64.exe

$ErrorActionPreference = "Stop"

function Require($name, $probe) {
    if (-not (Get-Command $probe -ErrorAction SilentlyContinue)) {
        throw "$name not found on PATH. See the header of this script for install instructions."
    }
}

Require "cargo"  "cargo"
Require "python" "python"
Require "makensis" "makensis"

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
Write-Host "Mirage source root: $root"

Push-Location $root
try {
    Write-Host "==> cargo build --release -p mirage"
    cargo build --release -p mirage
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }

    $exe = Join-Path $root "target\release\mirage.exe"
    if (-not (Test-Path $exe)) { throw "expected $exe to exist after a successful build" }
    $size = (Get-Item $exe).Length
    Write-Host "==> built $exe ($([math]::Round($size / 1MB, 1)) MB)"

    Write-Host "==> staging installer payload"
    $stage = Join-Path $root "packaging\windows\stage"
    New-Item -ItemType Directory -Force -Path $stage | Out-Null
    Copy-Item $exe (Join-Path $stage "mirage.exe") -Force

    Write-Host "==> makensis"
    Push-Location (Join-Path $root "packaging\windows")
    try {
        makensis mirage.nsi
        if ($LASTEXITCODE -ne 0) { throw "makensis failed with exit code $LASTEXITCODE" }
    } finally {
        Pop-Location
    }

    $setup = Join-Path $root "packaging\windows\Mirage-Setup-x64.exe"
    if (-not (Test-Path $setup)) { throw "makensis reported success but $setup is missing" }
    Write-Host "==> installer ready: $setup ($([math]::Round((Get-Item $setup).Length / 1MB, 1)) MB)"
} finally {
    Pop-Location
}
