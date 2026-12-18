# Builds the release bin\larp.exe without any build-machine paths inside it.
#
# A plain `cargo build --release` bakes the absolute source paths of every crate into the binary
# (panic messages and debug info), e.g. C:\Users\<name>\.cargo\registry\src\... - which publishes
# the Windows user name of whoever built it. This script maps those prefixes to neutral names with
# rustc's --remap-path-prefix, builds, and then refuses the result if a personal path is still in it.
#
#   powershell -ExecutionPolicy Bypass -File tools\build-release.ps1
#
# The flags go through CARGO_ENCODED_RUSTFLAGS (0x1F-separated), so folders with spaces work.
# Changing the flags rebuilds everything once.
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }

$flags = @(
    "-Ctarget-cpu=x86-64-v3"
    "--remap-path-prefix=$(Join-Path $cargoHome 'registry\src')=crates"
    "--remap-path-prefix=$(Join-Path $cargoHome 'git\checkouts')=git"
    "--remap-path-prefix=$repo=larp"
)
Remove-Item env:RUSTFLAGS -ErrorAction SilentlyContinue
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1F

Push-Location $repo
try {
    cargo build --release -p larp
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
} finally {
    Pop-Location
}

$exe = Join-Path $repo 'target\release\larp.exe'
$bytes = [IO.File]::ReadAllBytes($exe)
$text = [Text.Encoding]::ASCII.GetString($bytes) + [Text.Encoding]::Unicode.GetString($bytes)
$leaks = @($env:USERPROFILE, $cargoHome, $repo, "\Users\$env:USERNAME\") |
    Where-Object { $_ -and $text.IndexOf($_, [StringComparison]::OrdinalIgnoreCase) -ge 0 }
if ($leaks) { throw "larp.exe still contains: $($leaks -join ', ')" }

$hash = (Get-FileHash $exe -Algorithm SHA256).Hash.ToLower()
Write-Host "OK: $exe has no build-machine paths. SHA-256 $hash"
