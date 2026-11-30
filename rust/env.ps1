$ErrorActionPreference = 'Stop'
# Prepares the Rust build environment for this machine.
# The MinGW toolchain must live in a path WITHOUT spaces: GNU ld breaks on spaces.
$tc = 'C:\scd-tc'
if (-not (Test-Path $tc)) { throw "toolchain not found at $tc (see rust/README-BUILD.md)" }

$env:RUSTUP_HOME = "$tc\rustup-home"
$env:CARGO_HOME = "$tc\rustup-home"
$env:TMP = "$tc\tmp"
$env:TEMP = "$tc\tmp"
$env:PATH = "$tc\mingw64\bin;$tc\rustup-home\toolchains\stable-x86_64-pc-windows-gnu\bin;$env:PATH"
$env:CARGO_TERM_COLOR = 'never'
$env:PYTHONUTF8 = '1'

Write-Host "RUSTUP_HOME=$env:RUSTUP_HOME"
Write-Host "CARGO_HOME=$env:CARGO_HOME"
