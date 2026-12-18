# Builds a KittyGasm-More Orgasmic release folder: the update zip, the FULL zip, larp.exe, CnfLauncher.exe and
# SHA256SUMS.txt, the same way every time.
#
#   powershell -ExecutionPolicy Bypass -File tools\package-release.ps1 -Version 1.0.8 `
#       -BaseFull  <previous KittyGasm-More-Orgasmic-vX.Y.Z-FULL.zip> `
#       -LauncherExe <published single-file CnfLauncher.exe> `
#       -Out <empty folder for the release files>
#
# Where each part comes from:
#   - BaseFull (the previous release's FULL zip): the package's plumbing, which this repository does not
#     hold: configure.cmd, series-x/-s.cmd, bin\configure.ps1, options.ps1, libraries.ps1, launch.ps1,
#     the runtime and D3D12 DLLs, bindings.ini, README.txt, the blank options.ini, START-HERE.txt,
#     LICENSE. (Not the replacement shaders: the repository decides those, see shaders\shipped-replacements.txt.)
#   - tools\release\START-HERE.txt, if there: replaces the previous package's START-HERE.txt.
#   - tools\release\launch.ps1, if there: replaces the previous package's bin\launch.ps1.
#   - LarpExe (default target\release\larp.exe): build it with tools\build-release.ps1 first.
#   - shaders\shipped-replacements.txt: the replacement shaders to ship (one program per line).
#   - ShaderDir (default target\shader-replace): the compiled shaders from that same build. Each shipped
#     replacement is taken from here, with its heap-2097152 twin. On AMD, larp.exe only uses the
#     2,097,152-view heap when EVERY replacement has its twin (descriptor/host.rs); one missing twin
#     drops it to the 1,000,000-view heap, so a missing twin stops this script.
#   - LauncherExe: the published launcher (dotnet publish -c Release -r win-x64 --self-contained
#     -p:PublishSingleFile=true -p:IncludeNativeLibrariesForSelfExtract=true).
#
# A shader the build makes that the previous release did not ship is NOT added (it would change what the
# game runs); it is listed so it can be tested and added on purpose with -AddShaders <hash>.<stage>.
#
# Release binaries must not carry personal paths: the script stops if the user's profile folder, user
# name or this repository's folder is in any file it packs.
param(
    [Parameter(Mandatory)] [string]$Version,
    [Parameter(Mandatory)] [string]$BaseFull,
    [Parameter(Mandatory)] [string]$LauncherExe,
    [Parameter(Mandatory)] [string]$Out,
    [string]$LarpExe,
    [string]$ShaderDir,
    [string]$ExtractorExe,
    [string]$Commit,
    [string[]]$AddShaders = @()
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $LarpExe) { $LarpExe = Join-Path $repo 'target\release\larp.exe' }
if (-not $ShaderDir) { $ShaderDir = Join-Path $repo 'target\shader-replace' }
if (-not $Commit) { $Commit = (git -C $repo rev-parse --short HEAD).Trim() }
if ($Version -notmatch '^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$') { throw "Version is like 1.0.8 or 2.1.0-beta.1, not $Version" }
foreach ($p in $BaseFull, $LauncherExe, $LarpExe, $ShaderDir) { if (-not (Test-Path -LiteralPath $p)) { throw "not found: $p" } }
if ((Test-Path -LiteralPath $Out) -and (Get-ChildItem -LiteralPath $Out -Force | Select-Object -First 1)) { throw "$Out is not empty" }
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$tag = "v$Version"
$now = [DateTimeOffset]::Now

# --- 1. Read the previous FULL package (everything sits under CNF-Larp/) --------------------------------
$base = [IO.Compression.ZipFile]::OpenRead((Resolve-Path $BaseFull).Path)
$plumbing = [ordered]@{}   # relative path ('/' separated, under CNF-Larp/) -> bytes
$dirs = @()
foreach ($e in $base.Entries) {
    if (-not $e.FullName.StartsWith('CNF-Larp/')) { throw "$BaseFull is not a FULL package (entry $($e.FullName))" }
    $rel = $e.FullName.Substring('CNF-Larp/'.Length)
    if ($rel -eq '') { continue }
    if ($rel.EndsWith('/')) { $dirs += $rel; continue }
    $ms = New-Object IO.MemoryStream; $s = $e.Open(); $s.CopyTo($ms); $s.Close()
    $plumbing[$rel] = $ms.ToArray()
}
$base.Dispose()

# Shipped replacement shaders: the repository's list (shaders\shipped-replacements.txt), plus any added on purpose.
# The previous release's set does not decide: a retired replacement stays out.
$shippedList = Join-Path $repo 'shaders\shipped-replacements.txt'
if (-not (Test-Path -LiteralPath $shippedList)) { throw "not found: $shippedList" }
$shipped = @()
foreach ($line in (Get-Content -LiteralPath $shippedList)) {
    $a = $line.Trim()
    if ($a -eq '' -or $a.StartsWith('#')) { continue }
    if (-not (Test-Path -LiteralPath (Join-Path $ShaderDir "$a.dxil"))) { throw "the build has no $a.dxil (listed in shaders\shipped-replacements.txt)" }
    foreach ($ext in '.dxil', '.interface', '.views') { if (Test-Path -LiteralPath (Join-Path $ShaderDir "$a$ext")) { $shipped += "$a$ext" } }
}
foreach ($a in $AddShaders) {
    foreach ($ext in '.dxil', '.interface', '.views') { if (Test-Path -LiteralPath (Join-Path $ShaderDir "$a$ext")) { $shipped += "$a$ext" } }
}
$shipped = @($shipped | Sort-Object -Unique)

# --- 2. Assemble the release tree in memory ---------------------------------------------------------------
$files = [ordered]@{}
foreach ($k in $plumbing.Keys) {
    if ($k -like 'bin/shader-replace/*') { continue }                 # shaders come from the build below
    $files[$k] = $plumbing[$k]
}
$files['bin/larp.exe'] = [IO.File]::ReadAllBytes((Resolve-Path $LarpExe).Path)
$files['CnfLauncher.exe'] = [IO.File]::ReadAllBytes((Resolve-Path $LauncherExe).Path)
$files['BUILD.txt'] = [Text.Encoding]::ASCII.GetBytes("KittyGasm-More Orgasmic $tag ($Commit) - bin\larp.exe")
# START-HERE.txt: tools\release\START-HERE.txt when the repository has it (the text players read first),
# else the previous package's; either way its version numbers become this release's.
$startHere = Join-Path $repo 'tools\release\START-HERE.txt'
if (Test-Path -LiteralPath $startHere) { $files['START-HERE.txt'] = [IO.File]::ReadAllBytes($startHere) }
# bin\launch.ps1: tools\release\launch.ps1 when the repository has it (its settings, such as the drawn
# pipelines kept resident), else the previous package's.
$launchPs1 = Join-Path $repo 'tools\release\launch.ps1'
if (Test-Path -LiteralPath $launchPs1) { $files['bin/launch.ps1'] = [IO.File]::ReadAllBytes($launchPs1) }
if ($files.Contains('START-HERE.txt')) {
    $text = [Text.Encoding]::ASCII.GetString($files['START-HERE.txt']) -replace 'v\d+\.\d+\.\d+', $tag
    $files['START-HERE.txt'] = [Text.Encoding]::ASCII.GetBytes($text)
}
if ($ExtractorExe) {
    if (-not (Test-Path -LiteralPath $ExtractorExe)) { throw "not found: $ExtractorExe" }
    $files['bin/dlssnr/model-tools/dlssnr_extract_model.exe'] = [IO.File]::ReadAllBytes((Resolve-Path $ExtractorExe).Path)
}
$missingTwin = @()
foreach ($name in $shipped) {
    $src = Join-Path $ShaderDir $name
    if (-not (Test-Path -LiteralPath $src)) { throw "the build has no $name" }
    $files["bin/shader-replace/$name"] = [IO.File]::ReadAllBytes($src)
    if ($name.EndsWith('.dxil')) {
        $twin = Join-Path $ShaderDir "heap-2097152\$name"
        if (Test-Path -LiteralPath $twin) { $files["bin/shader-replace/heap-2097152/$name"] = [IO.File]::ReadAllBytes($twin) }
        else { $missingTwin += $name }
    }
}
if ($missingTwin) { throw "no heap-2097152 twin for: $($missingTwin -join ', ') (AMD would fall back to the 1,000,000-view heap)" }
# Also pack variant subdirectories (nvidia-od/ for NVIDIA OD).
foreach ($variant in 'nvidia-od') {
    $vDir = Join-Path $ShaderDir $variant
    if (-not (Test-Path -LiteralPath $vDir)) { continue }
    foreach ($f in (Get-ChildItem -LiteralPath $vDir -Recurse -File | Where-Object { $_.Name -in $shipped })) {
        $rel = $f.FullName.Substring($ShaderDir.Length).TrimStart('\', '/') -replace '\\', '/'
        $files["bin/shader-replace/$rel"] = [IO.File]::ReadAllBytes($f.FullName)
    }
}
$unshipped = @(Get-ChildItem -LiteralPath $ShaderDir -File | Where-Object { $_.Name -notin $shipped } | ForEach-Object { $_.Name })
if ($unshipped) { Write-Warning "built but not shipped (add with -AddShaders after testing): $($unshipped -join ', ')" }

# --- 3. Personal-path check on everything that will be published -----------------------------------------
$needles = @($env:USERPROFILE, $repo, "\Users\$env:USERNAME\") | Where-Object { $_ }
foreach ($k in $files.Keys) {
    $b = $files[$k]
    $text = [Text.Encoding]::ASCII.GetString($b) + [Text.Encoding]::Unicode.GetString($b)
    foreach ($n in $needles) {
        if ($text.IndexOf($n, [StringComparison]::OrdinalIgnoreCase) -ge 0) { throw "$k contains '$n': rebuild it (tools\build-release.ps1 / Release launcher)" }
    }
}

# --- 4. Write the zips --------------------------------------------------------------------------------------
function Write-Zip([string]$path, [string]$prefix, [scriptblock]$include, [string]$sep, [string[]]$emptyDirs) {
    $zip = [IO.Compression.ZipFile]::Open($path, 'Create')
    try {
        foreach ($k in $files.Keys) {
            if (-not (& $include $k)) { continue }
            $entry = $zip.CreateEntry($prefix + ($k -replace '/', $sep), [IO.Compression.CompressionLevel]::Optimal)
            $entry.LastWriteTime = $now
            $s = $entry.Open(); $b = $files[$k]; $s.Write($b, 0, $b.Length); $s.Close()
        }
        foreach ($d in $emptyDirs) { $entry = $zip.CreateEntry($prefix + $d); $entry.LastWriteTime = $now }
    } finally { $zip.Dispose() }
}
# The update zip keeps the layout every earlier update zip had ('\' names, no top folder) and only what an
# update replaces: the launcher applies it over an existing install (Updater.cs).
$updateSet = { param($k) $k -in 'BUILD.txt', 'CnfLauncher.exe', 'LICENSE', 'bin/larp.exe', 'bin/launch.ps1' -or $k -like 'bin/shader-replace/*' }
$updateZip = Join-Path $Out "KittyGasm-More-Orgasmic-$tag-update.zip"
$fullZip = Join-Path $Out "KittyGasm-More-Orgasmic-$tag-FULL.zip"
Write-Zip $updateZip '' $updateSet '\' @()
Write-Zip $fullZip 'CNF-Larp/' { param($k) $true } '/' $dirs
[IO.File]::WriteAllBytes((Join-Path $Out 'larp.exe'), $files['bin/larp.exe'])
[IO.File]::WriteAllBytes((Join-Path $Out 'CnfLauncher.exe'), $files['CnfLauncher.exe'])

$sums = foreach ($n in (Split-Path $updateZip -Leaf), (Split-Path $fullZip -Leaf), 'larp.exe', 'CnfLauncher.exe') {
    "$((Get-FileHash (Join-Path $Out $n) -Algorithm SHA256).Hash.ToLower())  $n"
}
[IO.File]::WriteAllText((Join-Path $Out 'SHA256SUMS.txt'), ($sums -join "`n") + "`n", (New-Object Text.UTF8Encoding $false))

$twins = @($files.Keys | Where-Object { $_ -like 'bin/shader-replace/heap-2097152/*' }).Count
Write-Host "OK: $tag ($Commit) in $Out"
Write-Host "  replacement shaders: $(@($shipped | Where-Object { $_.EndsWith('.dxil') }).Count), each with its heap-2097152 twin ($twins)"
Write-Host "  update zip: $(@($files.Keys | Where-Object { & $updateSet $_ }).Count) files;  FULL zip: $($files.Count) files"
Get-Content (Join-Path $Out 'SHA256SUMS.txt') | ForEach-Object { Write-Host "  $_" }
