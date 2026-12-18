# CNF-KittyGasm debug launcher: runs the game the way bin\launch.ps1 does (the launcher's settings,
# options.ini, the game folder), with crash capture on, a log of its own under logs\debug\, and after
# the game exits a short summary of what stopped the GPU, if anything did.
# Started by debug-launch.cmd beside CnfLauncher.exe. docs\debugging-gpu-hangs.md says when to use
# which mode and how to read what it writes. Windows PowerShell 5.1.
#
#   debug-launch.cmd                      a menu
#   debug-launch.cmd -Mode cold           one mode, no menu (warm, cold, warm-diag, cold-diag, fence-off)
#   debug-launch.cmd -Mode cold -Workers max -AllCores
#   debug-launch.cmd -Mode warm -Set LARP_SHADER_REPLACE=0,LARP_HEAT_HAZE=1
param(
    [ValidateSet('warm', 'cold', 'warm-diag', 'cold-diag', 'fence-off')]
    [string]$Mode,
    # Shader compile workers: a number, or max (every logical processor). Default: larp's own choice.
    [string]$Workers,
    # Compile workers on every core for the whole preparation (LARP_WORKER_PLACEMENT=off).
    [switch]$AllCores,
    # More switches, NAME=value, comma-separated.
    [string[]]$Set = @(),
    # No device-removed data (LARP_D3D12_DRED): to time a run the way players have it.
    [switch]$NoDred,
    # The AMD driver's pipeline cache files for bin\larp.exe are %LOCALAPPDATA%\AMD\DxcCache\<key>.*;
    # the key follows the exe's name (66eda424 for larp.exe on 2026-12-09). The docs say how to find it.
    [string]$AmdCacheKey = '66eda424',
    # Say what would happen; start nothing, move nothing.
    [switch]$DryRun
)
$ErrorActionPreference = 'Stop'
$bin = $PSScriptRoot
$here = Split-Path -Parent $bin
$launch = Join-Path $bin 'launch.ps1'
$exe = Join-Path $bin 'larp.exe'
$diagExe = Join-Path $bin 'larp-diag.exe'
$debugLogs = Join-Path (Join-Path $here 'logs') 'debug'
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'

if (-not $Mode) {
    Write-Host ''
    Write-Host 'CNF-KittyGasm debug launcher (docs\debugging-gpu-hangs.md)'
    Write-Host ''
    Write-Host '  1  warm       the installed larp.exe, crash capture on'
    Write-Host '  2  cold       as 1, after moving the AMD driver cache aside (a first launch after a driver update)'
    Write-Host '  3  warm-diag  bin\larp-diag.exe in larp.exe''s place: the crash report names every command'
    Write-Host '  4  cold-diag  as 3, after moving the AMD driver cache aside'
    Write-Host '  5  fence-off  as 1, with the title fence wait off (LARP_OPT_FENCE_WAIT=0), for an A/B'
    Write-Host ''
    $Mode = @{ '1' = 'warm'; '2' = 'cold'; '3' = 'warm-diag'; '4' = 'cold-diag'; '5' = 'fence-off' }[(Read-Host 'Choose 1-5')]
    if (-not $Mode) { throw 'choose a number from 1 to 5' }
    if (-not $Workers) {
        $w = Read-Host 'Shader compile workers (Enter: larp''s choice; a number; max)'
        if ($w) { $Workers = $w }
    }
    if (-not $AllCores -and (Read-Host 'Compile workers on every core for the whole preparation? (y/N)') -match '^[yY]') {
        $AllCores = $true
    }
}

$cold = $Mode -like 'cold*'
$diag = $Mode -like '*-diag'

if (-not (Test-Path -LiteralPath $launch)) { throw "no bin\launch.ps1 beside this script" }
if (-not (Test-Path -LiteralPath $exe)) { throw "no bin\larp.exe" }
if ($diag -and -not (Test-Path -LiteralPath $diagExe)) {
    throw "no bin\larp-diag.exe: build the diagnostics build first (docs\debugging-gpu-hangs.md, 'The diagnostic build')"
}
if (-not $DryRun -and (Get-Process -Name larp -ErrorAction SilentlyContinue)) { throw 'the game is running: close it first' }

# The switches, in the order launch.ps1 will set them (after its own, so these win).
$switches = [ordered]@{}
if (-not $NoDred) { $switches['LARP_D3D12_DRED'] = '1' }
if ($Mode -eq 'fence-off') { $switches['LARP_OPT_FENCE_WAIT'] = '0' }
if ($Workers) {
    if ($Workers -eq 'max') { $Workers = [string][Environment]::ProcessorCount }
    if ($Workers -notmatch '^\d+$') { throw "-Workers takes a number or max, not '$Workers'" }
    $switches['LARP_PRELOAD_THREADS'] = $Workers
}
if ($AllCores) { $switches['LARP_WORKER_PLACEMENT'] = 'off' }
foreach ($kv in @($Set | ForEach-Object { $_ -split ',' } | Where-Object { $_ })) {
    $name, $value = $kv -split '=', 2
    if (-not $name -or $null -eq $value) { throw "-Set takes NAME=value, not '$kv'" }
    $switches[$name.Trim()] = $value
}

New-Item -ItemType Directory -Force $debugLogs | Out-Null
$log = Join-Path $debugLogs "play-$Mode-$stamp.log"
$summaryPath = Join-Path $debugLogs "summary-$Mode-$stamp.txt"

# A copy of launch.ps1 with the switches and the log path put in. Set-Item, not "$env:X = ...":
# the launcher rewrites every "$env:LARP_WORKER_PLACEMENT = ..." line it finds when it saves.
$src = Get-Content -LiteralPath $launch -Raw
$startAt = [regex]::Match($src, '(?m)^\$p = Start-Process')
$logAt = [regex]::Match($src, '(?m)^\$log = Join-Path \$logs .*$')
if (-not $startAt.Success -or -not $logAt.Success) {
    throw 'bin\launch.ps1 has changed shape (no "$log = Join-Path $logs" or "$p = Start-Process" line): update this script'
}
$block = "# debug-launch.ps1 ($Mode)`r`n"
foreach ($name in $switches.Keys) {
    $block += "Set-Item -Path Env:$name -Value '$($switches[$name] -replace "'", "''")'`r`n"
}
$src = $src.Insert($startAt.Index, $block)
$src = [regex]::Replace($src, '(?m)^\$log = Join-Path \$logs .*$', "`$log = '$($log -replace "'", "''")'")
$generated = Join-Path $bin 'launch-debug.generated.ps1'

Write-Host ''
Write-Host "mode:     $Mode"
Write-Host "switches: $(if ($switches.Count) { ($switches.Keys | ForEach-Object { "$_=$($switches[$_])" }) -join ' ' } else { 'none' })"
Write-Host "exe:      $(if ($diag) { 'bin\larp-diag.exe, in bin\larp.exe''s place for this run' } else { 'bin\larp.exe' })"
Write-Host "log:      $log"

# The AMD driver's pipeline cache for larp.exe, moved aside for a cold run (kept, not deleted).
$cacheDir = Join-Path $env:LOCALAPPDATA 'AMD\DxcCache'
$aside = $null
if ($cold) {
    $files = @(Get-ChildItem -LiteralPath $cacheDir -Filter "$AmdCacheKey.*" -File -ErrorAction SilentlyContinue)
    $mb = [math]::Round((($files | Measure-Object Length -Sum).Sum) / 1MB)
    Write-Host "cold:     $($files.Count) AMD cache files ($mb MB) $cacheDir\$AmdCacheKey.* move to logs\debug\amd-cache-aside-$stamp\"
    if (-not $files.Count) { Write-Host '          (none there: the cache is cold already, or -AmdCacheKey is wrong; see the docs)' }
}
if ($DryRun) {
    Set-Content -LiteralPath $generated -Value $src -Encoding UTF8
    Write-Host "dry run: wrote $generated, started nothing"
    exit 0
}
if ($cold -and $files.Count) {
    Write-Host ''
    Write-Host 'A cold run makes the driver compile every pipeline again (minutes of shader preparation).'
    Write-Host "The files are kept in logs\debug\amd-cache-aside-$stamp\; moving them back makes the cache warm again."
    if ((Read-Host 'Move them aside now? Type yes') -notmatch '^\s*yes\s*$') { throw 'not moved; nothing started' }
    $aside = Join-Path $debugLogs "amd-cache-aside-$stamp"
    New-Item -ItemType Directory -Force $aside | Out-Null
    $files | Move-Item -Destination $aside
    Write-Host "moved to $aside"
}

Set-Content -LiteralPath $generated -Value $src -Encoding UTF8
$swapped = $null
$code = $null
try {
    if ($diag) {
        # Same file name, so the AMD driver cache (keyed by the exe's name) is the same one.
        $swapped = Join-Path $bin "larp.exe.debug-swap-$stamp"
        Move-Item -LiteralPath $exe -Destination $swapped
        Copy-Item -LiteralPath $diagExe -Destination $exe
    }
    $started = Get-Date
    & powershell -NoProfile -ExecutionPolicy Bypass -File $generated
    $code = $LASTEXITCODE
} finally {
    if ($swapped) {
        Remove-Item -LiteralPath $exe -Force -ErrorAction SilentlyContinue
        Move-Item -LiteralPath $swapped -Destination $exe
        Write-Host 'bin\larp.exe put back'
    }
    Remove-Item -LiteralPath $generated -Force -ErrorAction SilentlyContinue
}

# What the run left: the exit code, and from the log what stopped the GPU, if anything did.
$hex = if ($null -ne $code) { '0x{0:X8}' -f [BitConverter]::ToUInt32([BitConverter]::GetBytes([int]$code), 0) } else { '?' }
$out = New-Object System.Collections.Generic.List[string]
$out.Add("CNF-KittyGasm debug run, $Mode, started $($started.ToString('yyyy-MM-dd HH:mm:ss')), ended $((Get-Date).ToString('HH:mm:ss'))")
$out.Add("switches: $(if ($switches.Count) { ($switches.Keys | ForEach-Object { "$_=$($switches[$_])" }) -join ' ' } else { 'none' })")
$out.Add("exit code: $code ($hex)$(if ($hex -in '0x887A0005', '0x887A0006') { ' = the GPU device was removed (a hang or a fault)' })")
$out.Add("log: $log")
if ($aside) { $out.Add("AMD cache moved aside: $aside (move its files back into $cacheDir to make it warm again)") }
if (Test-Path -LiteralPath $log) {
    $text = Get-Content -LiteralPath $log -Raw
    $plain = $text -replace "\x1b\[[0-9;]*m", ''
    $prep = [regex]::Match($plain, '(?m)^(\S+)Z\s+INFO .*pipelines: every queued one is made')
    if ($prep.Success) { $out.Add("shader preparation done at $($prep.Groups[1].Value) UTC") }
    $removed = [regex]::Match($plain, '(?m)^(\S+)Z\s+ERROR .*(0x887A000[56]).*$')
    if ($removed.Success) { $out.Add("device removed at $($removed.Groups[1].Value) UTC") }
    $stop = [regex]::Match($plain, 'command (\d+) \(op (\d+) (\w+), the first not finished\): ([^|]{0,160})')
    if ($stop.Success) {
        $out.Add("first command not finished: #$($stop.Groups[1].Value) $($stop.Groups[3].Value): $($stop.Groups[4].Value.Trim())")
    } elseif ($removed.Success) {
        $out.Add('first command not finished: not named (without -NoDred, run a -diag mode to have every command named)')
    }
    $crumbs = [regex]::Match($plain, 'a list stopped at command (\d+) of (\d+)')
    if ($crumbs.Success) { $out.Add("the list stopped at command $($crumbs.Groups[1].Value) of $($crumbs.Groups[2].Value)") }
    $dropped = ([regex]::Matches($plain, 'traces a top level the title has not built yet')).Count
    if ($dropped) { $out.Add('the cold-cache safeguard (rt.rs) dropped dispatches at least once (a top level not built yet)') }
    $waits = ([regex]::Matches($plain, 'waited for its pipeline in play')).Count
    if ($waits) { $out.Add("draws that waited for a pipeline in play: $waits (a young driver cache)") }
    $warns = @([regex]::Matches($plain, '(?m)^\S+\s+WARN\s+\S+ (.{0,140})') | ForEach-Object { $_.Groups[1].Value } | Select-Object -Unique -First 12)
    if ($warns.Count) {
        $out.Add('warnings (first of each, at most 12):')
        foreach ($w in $warns) { $out.Add("  $w") }
    }
} else {
    $out.Add('no log was written')
}
$crashes = Join-Path $here 'data\7952987A\crashes.log'
if ((Test-Path -LiteralPath $crashes) -and (Get-Item -LiteralPath $crashes).LastWriteTime -ge $started) {
    $out.Add("crash report written this run: $crashes")
}
$out | Set-Content -LiteralPath $summaryPath -Encoding UTF8
Write-Host ''
$out | ForEach-Object { Write-Host $_ }
Write-Host ''
Write-Host "summary: $summaryPath"
exit $code
