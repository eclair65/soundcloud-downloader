# Build SoundCloud Downloader (Rust + Tauri v2).
#
# Run:  powershell -ExecutionPolicy Bypass -File rust\build.ps1
#       powershell -ExecutionPolicy Bypass -File rust\build.ps1 -Release
#
# One-time requirements:
#   - rustup toolchain x86_64-pc-windows-gnu (C:\scd-tc\rustup-home)
#   - MinGW-w64 (winlibs) in a path WITHOUT spaces (C:\scd-tc\mingw64)
#   - project sources available through C:\scd junction (created automatically)
#
# GNU ld and windres break when the path contains spaces, so the build goes
# through the C:\scd junction.

param(
    [switch]$Release
)

$ErrorActionPreference = 'Stop'

$toolchain = 'C:\scd-tc'
$junction = 'C:\scd'
$project = Split-Path -Parent $PSScriptRoot

if (-not (Test-Path $toolchain)) { throw "Toolchain not found: $toolchain" }
if (-not (Test-Path $junction)) {
    Write-Host "Creating junction $junction -> $project"
    cmd /c mklink /J "$junction" "$project" | Out-Null
}

$env:RUSTUP_HOME = "$toolchain\rustup-home"
$env:CARGO_HOME = "$toolchain\rustup-home"
# gcc can only create temporary files inside the project drive.
$env:TMP = "$junction\.toolchain\build-tmp"
$env:TEMP = $env:TMP
New-Item -ItemType Directory -Force -Path $env:TMP | Out-Null
$env:PATH = "$toolchain\mingw64\bin;$toolchain\rustup-home\toolchains\stable-x86_64-pc-windows-gnu\bin;$env:PATH"
$env:CARGO_TERM_COLOR = 'never'

$cargo = "$toolchain\rustup-home\toolchains\stable-x86_64-pc-windows-gnu\bin\cargo.exe"
if (-not (Test-Path $cargo)) { throw "cargo not found: $cargo" }
$arguments = @('build', '--manifest-path', "$junction\rust\Cargo.toml")
if ($Release) { $arguments += '--release' }

Write-Host "cargo $($arguments -join ' ')"
& $cargo @arguments
if ($LASTEXITCODE -ne 0) { throw "Build failed (exit code $LASTEXITCODE)" }

$profile = if ($Release) { 'release' } else { 'debug' }
$exe = "$junction\rust\target\$profile\soundcloud-downloader.exe"
if (-not (Test-Path $exe)) { throw "Built exe not found: $exe" }

$dest = Join-Path $project 'SoundCloud Downloader.exe'
Copy-Item $exe $dest -Force
Write-Host "Done: $dest"
