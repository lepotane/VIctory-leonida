<#
.SYNOPSIS
    Opt-in NVIDIA path: DLSS Super Resolution, Streamline, DLSS Frame Generation
    and AMD FSR 3. Everything here is OFF unless you ask for it; without the
    switches this is exactly the stock play-rtx-1080p.ps1 path.

    Never downloads anything: put NVIDIA's Streamline/DLSS files in
    nvidia-sdk\Streamline\bin\x64 (Get-NVIDIA-DLSS.cmd in the repo root) and,
    for FSR 3, AMD's FidelityFX DLLs in amd-sdk\FidelityFX\bin (Get-AMD-FSR.cmd).
    Missing files are reported and the game runs without DLSS / frame gen.

.EXAMPLE
    .\scripts\windows\play-nv.ps1 -GameExe 'D:\Games\MyDump\game_scarlett_master.exe'
    .\scripts\windows\play-nv.ps1 -GameExe ... -Dlss quality -FrameGen 2
    .\scripts\windows\play-nv.ps1 -GameExe ... -Dlss balanced -FrameGenReady -FgType fsr
#>
param(
    [string]$GameExe = '',
    [string]$VictoryExe = '',
    # Opt-in: 'off' leaves the title's own upscaling untouched.
    [ValidateSet('off', 'dlaa', 'quality', 'balanced', 'performance')][string]$Dlss = 'off',
    # 0 = no frame generation at all. 2 = 2x (the RTX 4060 Ti maximum).
    [ValidateSet(0, 2, 3, 4, 5, 6)][int]$FrameGen = 0,
    # With -FrameGen 0: make frame generation ready (VICTORY_FRAMEGEN_X=0) and
    # let the F1 menu switch it on; no generated frames are shown yet.
    [switch]$FrameGenReady,
    [ValidateSet('auto', 'dlss', 'fsr')][string]$FgType = 'auto',
    # DLSS jitter multipliers (docs/dlss.md). The default flips x: a non-zero
    # safe pattern; '[-0,-0]' in a dispatch log means a soft, crawling picture.
    [string]$Jitter = '-1,1',
    [string]$DisplayMode = '2560x1440',
    [switch]$SeriesS,
    [hashtable]$ExtraEnv = @{},
    [switch]$Wait,
    [switch]$VerboseLog
)

$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)

if ([string]::IsNullOrWhiteSpace($GameExe)) {
    if (-not [string]::IsNullOrWhiteSpace($env:VICTORY_GAME_EXE)) {
        $GameExe = $env:VICTORY_GAME_EXE
    } elseif (-not [string]::IsNullOrWhiteSpace($env:VICTORY_GAME_DIR)) {
        $GameExe = Join-Path $env:VICTORY_GAME_DIR 'game_scarlett_master.exe'
    } else {
        throw "Pass -GameExe '<path>\game_scarlett_master.exe' or set `$env:VICTORY_GAME_DIR."
    }
}
if (-not (Test-Path $GameExe)) { throw "Game executable not found: $GameExe" }

if ([string]::IsNullOrWhiteSpace($VictoryExe)) {
    $VictoryExe = Join-Path $repoRoot 'target\release\victory.exe'
}
if (-not (Test-Path $VictoryExe)) {
    throw "Release binary not found at $VictoryExe. Build first: cargo build --release --locked -p victory"
}

# Keep the two SDK folder overrides, then clear the rest for a deterministic start.
$streamlineOverride = $env:VICTORY_STREAMLINE_DIR
$fidelityOverride = $env:VICTORY_FIDELITYFX_DIR
Get-ChildItem Env: | Where-Object { $_.Name -like 'VICTORY_*' } | ForEach-Object { Remove-Item "Env:$($_.Name)" }

$envs = [ordered]@{
    VICTORY_CACHE_DIR            = (Join-Path $env:LOCALAPPDATA 'VIctory\cache-pareto')
    VICTORY_DISPLAY_MODE         = $DisplayMode
    VICTORY_LOG                  = $(if ($VerboseLog) { 'info' } else { 'warn' })
    VICTORY_TEXTURE_NO_WAIT      = '0'
    VICTORY_TEXTURE_KEEP         = '1'
    VICTORY_TEXTURE_ROOM_PERCENT = '95'
    VICTORY_THIN                 = '1'
    VICTORY_CARD_STEPS           = '2'
    VICTORY_PIPELINE_BOOK        = '1'
}

# --- DLSS Super Resolution -------------------------------------------------
if ($Dlss -ne 'off') {
    $streamline = if (-not [string]::IsNullOrWhiteSpace($streamlineOverride)) {
        $streamlineOverride
    } else {
        Join-Path $repoRoot 'nvidia-sdk\Streamline\bin\x64'
    }
    if (Test-Path (Join-Path $streamline 'sl.interposer.dll')) {
        $envs.VICTORY_DLSS = '1'
        $envs.VICTORY_DLSS_MODE = $Dlss
        $envs.VICTORY_STREAMLINE_DIR = $streamline
        $envs.VICTORY_DLSS_JITTER = $Jitter
        # The heat-haze pass gives wrong motion vectors in character
        # silhouettes; keep it out while DLSS is on.
        $envs.VICTORY_LEAVE_OUT = '02384a60fda6f2d0,731a39171b568298'
        Write-Host "DLSS        : ON ($Dlss), jitter=$Jitter, folder=$streamline" -ForegroundColor Green
        Write-Host "Motion      : heat-haze pass 731a39171b568298 left out (VICTORY_LEAVE_OUT)"
    } else {
        Write-Host "DLSS        : asked ($Dlss) but no Streamline files in $streamline; running WITHOUT DLSS and frame generation." -ForegroundColor Yellow
        Write-Host "              Run Get-NVIDIA-DLSS.cmd in the repository folder once (about 70 MB, from NVIDIA's GitHub)."
    }
} else {
    Write-Host "DLSS        : OFF (the title's own upscaling; nothing patched)" -ForegroundColor Green
}

# --- Frame generation ------------------------------------------------------
$fgOn = $FrameGen -ge 2
if ($fgOn -or $FrameGenReady) {
    if ($fgOn) {
        $envs.VICTORY_FRAMEGEN = '1'
        $envs.VICTORY_FRAMEGEN_X = [string]$FrameGen
        if ($FrameGen -gt 2) {
            Write-Host "Frame gen   : ${FrameGen}x requested. RTX 4060 Ti supports 2x at most; use 2 unless you have an RTX 50." -ForegroundColor Yellow
        }
        # Generated frames need their own VRAM; leave room for them.
        $envs.VICTORY_TEXTURE_ROOM_PERCENT = '80'
        Write-Host "Frame gen   : ON (${FrameGen}x), texture VRAM room reduced to 80%"
    } else {
        # 'ready but off': Streamline/FSR is loaded, the F1 menu turns it on.
        $envs.VICTORY_FRAMEGEN = '1'
        $envs.VICTORY_FRAMEGEN_X = '0'
        Write-Host "Frame gen   : READY BUT OFF (VICTORY_FRAMEGEN_X=0); F1 > FRAME GENERATION turns it on"
    }

    if ($FgType -ne 'dlss') {
        $fidelityfx = if (-not [string]::IsNullOrWhiteSpace($fidelityOverride)) {
            $fidelityOverride
        } else {
            Join-Path $repoRoot 'amd-sdk\FidelityFX\bin'
        }
        if (Test-Path (Join-Path $fidelityfx 'amd_fidelityfx_framegeneration_dx12.dll')) {
            $envs.VICTORY_FSR_FRAMEGEN = '1'
            $envs.VICTORY_FIDELITYFX_DIR = $fidelityfx
            Write-Host "FSR 3       : ready in $fidelityfx (used where DLSS frame generation does not run; 2x only)"
        } else {
            Write-Host "FSR 3       : AMD DLLs not found in $fidelityfx. Get-AMD-FSR.cmd fetches them (about 30 MB)." -ForegroundColor Yellow
        }
    }

    # Smooth Motion also generates frames. With DLSS/FSR frame generation it
    # must be disabled in the driver or you get double interpolation.
    Write-Host "SmoothMotion: MUST BE OFF while frame generation runs (NVIDIA Control Panel > Smooth Motion)." -ForegroundColor Yellow
    Write-Host "              This script never changes the driver setting. Check it yourself; F3 shows both FPS rates."
}

foreach ($name in $envs.Keys) { Set-Item -Path "Env:$name" -Value ([string]$envs[$name]) }
foreach ($name in $ExtraEnv.Keys) { Set-Item -Path "Env:$name" -Value ([string]$ExtraEnv[$name]) }
$env:RUST_LOG = $envs.VICTORY_LOG

$runsDir = Join-Path $env:LOCALAPPDATA 'VIctory\runs'
New-Item -ItemType Directory -Force -Path $runsDir | Out-Null
$outLog = Join-Path $runsDir 'play-nv-latest.out.log'
$errLog = Join-Path $runsDir 'play-nv-latest.err.log'

$console = $(if ($SeriesS) { 'series-s' } else { 'series-x' })
$proc = Start-Process -FilePath $VictoryExe `
    -ArgumentList @('run', $GameExe, '--execute', '--console', $console) `
    -RedirectStandardOutput $outLog `
    -RedirectStandardError $errLog `
    -PassThru

Write-Host "=== VIctory started (NVIDIA opt-in path) ===" -ForegroundColor Green
Write-Host ("PID {0} | console {1} | DLSS {2} | frame gen {3}" -f $proc.Id, $console, $Dlss, $(
    if ($fgOn) { "${FrameGen}x" } elseif ($FrameGenReady) { 'ready' } else { 'off' }))
Write-Host "Logs        : $outLog"
Write-Host "              $errLog"

if ($Wait) {
    $proc.WaitForExit()
    exit $proc.ExitCode
}
exit 0
