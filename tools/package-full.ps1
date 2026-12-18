# Builds a FULL package of KittyGasm-More Orgasmic on its own: one zip with the launcher, the engine, the
# runtime files and the replacement shaders listed in shaders\shipped-replacements.txt (only those), with
# no earlier release needed.
#
#   powershell -ExecutionPolicy Bypass -File tools\package-full.ps1 -Version v0.0.1 `
#       -Plumbing <an installed copy> -LauncherExe <published CnfLauncher.exe> [-Commit <short sha>] [-Out <folder>]
#
# Where each part comes from:
#   - Plumbing: a folder holding an installed copy. Taken from it: configure.cmd, series-x.cmd, series-s.cmd,
#     bindings.ini, controls.example.ini, README.txt, LICENSE, bin\configure.ps1, options.ps1, libraries.ps1,
#     the runtime DLLs, bin\D3D12 and bin\fsr. Nothing else of it (no saves, caches, logs, settings or backups).
#   - The repository: tools\release\START-HERE.txt, tools\release\launch.ps1, the options.ini template (no
#     game folder), shaders\shipped-replacements.txt.
#   - LarpExe (default target\release\larp.exe): build it with tools\build-release.ps1 first.
#   - ShaderDir (default target\shader-replace): the shipped shaders, each with its heap-2097152 twin.
#
# The script stops if the user's profile folder, user name or this repository's folder is in any file it packs.
param(
    [Parameter(Mandatory)] [string]$Version,
    [Parameter(Mandatory)] [string]$Plumbing,
    [Parameter(Mandatory)] [string]$LauncherExe,
    [string]$LarpExe,
    [string]$ShaderDir,
    [string]$Commit = 'unknown',
    [string]$Out
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $LarpExe) { $LarpExe = Join-Path $repo 'target\release\larp.exe' }
if (-not $ShaderDir) { $ShaderDir = Join-Path $repo 'target\shader-replace' }
if (-not $Out) { $Out = Join-Path $repo 'target\package' }
foreach ($p in $Plumbing, $LauncherExe, $LarpExe, $ShaderDir) { if (-not (Test-Path -LiteralPath $p)) { throw "not found: $p" } }
if ($Version -notmatch '^v\d+\.\d+\.\d+$') { throw "-Version must look like v0.0.1" }

$name = 'KittyGasm-More-Orgasmic'
$stage = Join-Path $Out "stage\$name"
if (Test-Path -LiteralPath (Join-Path $Out 'stage')) { Remove-Item -LiteralPath (Join-Path $Out 'stage') -Recurse -Force }
New-Item -ItemType Directory -Force (Join-Path $stage 'bin') | Out-Null

function Copy-Needed($from, $to) {
    if (-not (Test-Path -LiteralPath $from)) { throw "the plumbing has no $from" }
    $dir = Split-Path -Parent $to
    if ($dir) { New-Item -ItemType Directory -Force $dir | Out-Null }
    Copy-Item -LiteralPath $from -Destination $to -Recurse
}

foreach ($f in 'configure.cmd', 'series-x.cmd', 'series-s.cmd', 'bindings.ini', 'controls.example.ini', 'README.txt', 'LICENSE') {
    Copy-Needed (Join-Path $Plumbing $f) (Join-Path $stage $f)
}
foreach ($f in 'configure.ps1', 'options.ps1', 'libraries.ps1', 'msvcp140.dll', 'SDL3.dll', 'vcruntime140.dll', 'vcruntime140_1.dll') {
    Copy-Needed (Join-Path $Plumbing "bin\$f") (Join-Path $stage "bin\$f")
}
foreach ($d in 'D3D12', 'fsr') { Copy-Needed (Join-Path $Plumbing "bin\$d") (Join-Path $stage "bin\$d") }

Copy-Item -LiteralPath $LauncherExe -Destination (Join-Path $stage 'CnfLauncher.exe')
Copy-Item -LiteralPath $LarpExe -Destination (Join-Path $stage 'bin\larp.exe')
Copy-Item -LiteralPath (Join-Path $repo 'tools\release\launch.ps1') -Destination (Join-Path $stage 'bin\launch.ps1')

# START-HERE.txt with this version; BUILD.txt, the line the launcher shows under its title.
$start = [IO.File]::ReadAllText((Join-Path $repo 'tools\release\START-HERE.txt')) -replace 'v\d+\.\d+\.\d+', $Version
[IO.File]::WriteAllText((Join-Path $stage 'START-HERE.txt'), $start, (New-Object Text.UTF8Encoding($false)))
[IO.File]::WriteAllText((Join-Path $stage 'BUILD.txt'), "KittyGasm-More Orgasmic $Version ($Commit) - bin\larp.exe", (New-Object Text.UTF8Encoding($false)))

# options.ini: the plumbing's, with no game folder (the launcher's Game Setup window asks).
$options = [IO.File]::ReadAllText((Join-Path $Plumbing 'options.ini'))
$options = [regex]::Replace($options, '(?m)^game_dir\s*=.*$', 'game_dir = ')
[IO.File]::WriteAllText((Join-Path $stage 'options.ini'), $options, (New-Object Text.UTF8Encoding($false)))

# The replacement shaders: the repository's list, nothing else, each with its heap-2097152 twin.
$list = Join-Path $repo 'shaders\shipped-replacements.txt'
$shipped = 0
foreach ($line in (Get-Content -LiteralPath $list)) {
    $a = $line.Trim()
    if ($a -eq '' -or $a.StartsWith('#')) { continue }
    $dxil = Join-Path $ShaderDir "$a.dxil"
    $twin = Join-Path $ShaderDir "heap-2097152\$a.dxil"
    if (-not (Test-Path -LiteralPath $dxil)) { throw "the build has no $a.dxil" }
    if (-not (Test-Path -LiteralPath $twin)) { throw "no heap-2097152 twin for $a (AMD would fall back to the 1,000,000-view heap)" }
    $to = Join-Path $stage 'bin\shader-replace'
    New-Item -ItemType Directory -Force (Join-Path $to 'heap-2097152') | Out-Null
    Copy-Item -LiteralPath $dxil -Destination $to
    Copy-Item -LiteralPath $twin -Destination (Join-Path $to 'heap-2097152')
    foreach ($ext in '.interface', '.views') {
        $side = Join-Path $ShaderDir "$a$ext"
        if (Test-Path -LiteralPath $side) { Copy-Item -LiteralPath $side -Destination $to }
    }
    $shipped++
}
if ($shipped -eq 0) { throw "nothing is listed in $list" }

# No personal paths in anything that is packed.
$user = $env:USERNAME
$needles = @($env:USERPROFILE, $repo, "\Users\$user\") | Where-Object { $_ }
$leaks = @()
foreach ($f in (Get-ChildItem -LiteralPath $stage -Recurse -File)) {
    $bytes = [IO.File]::ReadAllBytes($f.FullName)
    $text = [Text.Encoding]::ASCII.GetString($bytes) + [Text.Encoding]::Unicode.GetString($bytes)
    foreach ($n in $needles) { if ($text.IndexOf($n, [StringComparison]::OrdinalIgnoreCase) -ge 0) { $leaks += "$($f.Name): $n" } }
}
if ($leaks) { throw "personal paths in the package: $($leaks -join '; ')" }

New-Item -ItemType Directory -Force $Out | Out-Null
$zip = Join-Path $Out "$name-$Version-FULL.zip"
if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip }
[IO.Compression.ZipFile]::CreateFromDirectory((Join-Path $Out 'stage'), $zip, [IO.Compression.CompressionLevel]::Optimal, $false)
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
# The checksum file that goes beside the zip on the release page.
$sums = Join-Path $Out "$name-$Version-SHA256SUMS.txt"
[IO.File]::WriteAllText($sums, "$hash  $(Split-Path -Leaf $zip)`n", (New-Object Text.UTF8Encoding($false)))
Write-Host "OK: $zip ($([math]::Round((Get-Item $zip).Length / 1MB, 1)) MB), $shipped replacement shader(s). SHA-256 $hash"
Write-Host "    $sums"
