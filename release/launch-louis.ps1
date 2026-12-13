[CmdletBinding()]
param(
    [string]$GameDir,
    [string]$ConfigPath,
    [switch]$ConfigureOnly,
    [switch]$BenchmarkFrames,
    [switch]$Diagnostics,
    [switch]$ExperimentalXeSS,
    [switch]$Check
)
$ErrorActionPreference = 'Stop'
$bin = $PSScriptRoot
$root = Split-Path -Parent $bin
$configGame = Join-Path $root 'game-dir.txt'

if (!$GameDir -and (Test-Path -LiteralPath $configGame -PathType Leaf)) {
    $GameDir = (Get-Content -LiteralPath $configGame -TotalCount 1).Trim()
}
if (!$GameDir -and !$Check) { $GameDir = Read-Host 'Folder containing game_scarlett_master.exe' }
if (!$GameDir) { throw 'Use -GameDir or set the path in game-dir.txt.' }
$gameFolder = Get-Item -LiteralPath $GameDir.Trim('"')
$title = Join-Path $gameFolder.FullName 'game_scarlett_master.exe'
if (!$gameFolder.PSIsContainer -or !(Test-Path -LiteralPath $title -PathType Leaf)) {
    throw "Game executable missing: $title"
}
if (!$Check -and ($ConfigureOnly -or !(Test-Path -LiteralPath $configGame -PathType Leaf))) {
    Set-Content -LiteralPath $configGame -Value $gameFolder.FullName -Encoding UTF8
}
if ($ConfigureOnly) { exit 0 }
if ($ExperimentalXeSS -and !$Check) {
    Write-Warning 'AMD 3x changes XeSS in memory. Use only with separate permission from Intel. See README.md.'
    if ((Read-Host 'Authorized for this experiment? Type YES to continue') -cne 'YES') { exit 0 }
}

$exe = Join-Path $bin 'larp-louis.exe'
$shaderDir = Join-Path $bin 'shader-replace'
$fsrDir = Join-Path $bin 'fsr'
$xessDir = Join-Path $bin 'xess'
if (!$Check) { & (Join-Path $bin 'prepare-runtime.ps1') }
foreach ($file in $exe, (Join-Path $bin 'D3D12/D3D12Core.dll'), (Join-Path $bin 'SDL3.dll'),
    (Join-Path $fsrDir 'amd_fidelityfx_loader_dx12.dll'), (Join-Path $fsrDir 'amd_fidelityfx_upscaler_dx12.dll'),
    (Join-Path $xessDir 'libxess_fg.dll'), (Join-Path $xessDir 'libxell.dll')) {
    if (!(Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing runtime file $file" }
}
if (!(Test-Path -LiteralPath $shaderDir -PathType Container)) { throw "Missing shader replacements: $shaderDir" }

$vars = [ordered]@{
    LARP_CACHE_DIR = Join-Path $root 'cache'
    LARP_DATA_DIR = Join-Path $root 'data'
    LARP_FSR_PATH = $fsrDir
    LARP_XESS_PATH = $xessDir
    LARP_SHADER_REPLACE = $shaderDir
    LARP_FSR_FG_PROXY = '0'
    LARP_XESS_FG = '2'
    LARP_XESS_3X = $(if ($ExperimentalXeSS) { '1' } else { '0' })
    LARP_ADAPT_TEXTURE_RADIUS = '1'
    LARP_KEPT_MIPS_MB = '512'
    LARP_FED_MAPPED = '1'
    LARP_NO_TEARING = '1'
    LARP_D3D12_BACKGROUND = '0'
    LARP_PRELOAD_THREADS = '4'
    LARP_PIPELINE_HOLD = 'all'
    LARP_PIPELINE_BACKGROUND_THREADS = '1'
    LARP_PIPELINE_SPREAD = '1'
    LARP_PIPELINE_WAIT_MS = '6'
    LARP_CITY_PIPELINES = '1'
    LARP_DSTORAGE_ORDER = 'oldest'
    LARP_GPU_DETILE = '1'
    LARP_MIP_AHEAD = '1'
    LARP_UPLOAD_ARENA_SHARED = '1'
    LARP_CARD_TIMES = '0'
    LARP_LOG = 'info'
}
$computeDir = Join-Path $bin 'rdna2-compute-r16'
if (Test-Path -LiteralPath $computeDir -PathType Container) { $vars['LARP_RDNA2_COMPUTE_PATH'] = $computeDir }
if ($Diagnostics) {
    $vars['LARP_CARD_TIMES'] = 'queues'
    $vars['LARP_LOG'] = 'info,larp_gpu::hostmem=debug,larp_gpu::cardmem=debug'
}

# Picture options belong to the game's settings file and the F10 menu.
# Keep reading older JSON files while dropping their picture overrides.
$legacyPictureKeys = @(
    'LARP_FRAME_RATE','LARP_PRESENT_SIZE','LARP_RESOLUTION','LARP_UPSCALER','LARP_UPSCALER_SCALE',
    'LARP_SHARPENING','LARP_TEXTURE_DETAIL','LARP_KEEP_GAME_TAA','LARP_LOD_SCALE','LARP_MOTION_BLUR',
    'LARP_FRAME_GENERATION'
)
$allowed = @{
    LARP_PROMPTS = '^(auto|xbox|playstation|keys)$'
    LARP_GPU_DETILE = '^[01]$'
    LARP_MIP_AHEAD = '^[01]$'
    LARP_UPLOAD_ARENA_SHARED = '^[01]$'
    LARP_PIPELINE_HOLD = '^(all|drawn)$'; LARP_PIPELINE_SPREAD = '^[01]$'
    LARP_PIPELINE_WAIT_MS = '^(0|[1-9]\d{0,2})$'
    LARP_CITY_PIPELINES = '^[01]$'; LARP_ADAPT_TEXTURE_RADIUS = '^[01]$'
    LARP_KEPT_MIPS_MB = '^\d{1,5}$'; LARP_FED_MAPPED = '^[01]$'
    LARP_DSTORAGE_WORKERS = '^([1-9]|[1-5]\d|6[0-4])$'
    LARP_DSTORAGE_FILE_READS = '^([1-9]|[1-5]\d|6[0-4])$'
    LARP_DSTORAGE_STAGING_MB = '^[1-9]\d{0,3}$'; LARP_DSTORAGE_ORDER = '^(oldest|newest)$'
    LARP_OWNERLESS_VIEWS = '^[1-9]\d{0,7}$'; LARP_MEMORY_ORPHANS = '^[01]$'
    LARP_KEEP_DRAWN = '^[01]$'; LARP_D3D12_BACKGROUND = '^[01]$'
    LARP_PRELOAD_THREADS = '^([1-9]|[12]\d|3[0-2])$'
}
if (!$ConfigPath) { $ConfigPath = Join-Path $root 'louis-v2.json' }
if (Test-Path -LiteralPath $ConfigPath -PathType Leaf) {
    $config = Get-Content -Raw -LiteralPath $ConfigPath | ConvertFrom-Json
    foreach ($property in $config.PSObject.Properties) {
        $key = $property.Name.ToUpperInvariant()
        if ($key -in $legacyPictureKeys) {
            Write-Verbose "Picture option $key is now controlled by the F10 menu."
            continue
        }
        $value = [string]$property.Value
        if ($key -eq 'LARP_DSTORAGE_SEED_CACHE') {
            if ($value -and (Test-Path -LiteralPath $value -PathType Container)) {
                $vars[$key] = (Get-Item -LiteralPath $value).FullName
            }
            continue
        }
        if (!$allowed.ContainsKey($key) -or $value -notmatch $allowed[$key]) { throw "Invalid tuning override: $key" }
        $vars[$key] = $value.ToLowerInvariant()
    }
} elseif ($PSBoundParameters.ContainsKey('ConfigPath')) {
    throw "Configuration file missing: $ConfigPath"
}

$manifest = [ordered]@{
    console = 'series-s'
    frameGeneration = 'XeSS 2x'
    gpu = @(Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | Select-Object Name, DriverVersion)
    executable = $exe
    environment = $vars
}
if ($Check) {
    $manifest | ConvertTo-Json -Depth 5
    exit 0
}

$logs = Join-Path $root 'logs'
New-Item -ItemType Directory -Path $logs -Force | Out-Null
$session = (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
$log = Join-Path $logs "louis-$session.log"
if ($BenchmarkFrames) { $vars['LARP_XESS_BASE_CSV'] = Join-Path $logs "base-$session.csv" }
$hints = @{}
$recent = Get-ChildItem -LiteralPath $logs -File -Filter 'louis-*.log.err' |
    Sort-Object LastWriteTime -Descending | Select-Object -First 12
foreach ($file in $recent) {
    foreach ($entry in (Select-String -LiteralPath $file.FullName -SimpleMatch 'waited for its pipeline in play')) {
        $line = $entry.Line -replace '\x1b\[[0-9;]*m', ''
        $wait = [regex]::Match($line, 'ms=(\d+).*lasting=false.*shaders=\[([^\]]+)\]')
        $key = [regex]::Match($line, 'pipeline="?([a-f0-9]{32})')
        if (!$wait.Success -or !$key.Success) { continue }
        $geometry = [regex]::Match($wait.Groups[2].Value, '(mesh|vertex) ([a-f0-9]{16})')
        if (!$geometry.Success) { continue }
        $pixel = [regex]::Match($wait.Groups[2].Value, 'pixel ([a-f0-9]{16})')
        $pixelHash = if ($pixel.Success) { $pixel.Groups[1].Value } else { '-' }
        $signature = @($geometry.Groups[1].Value, $geometry.Groups[2].Value, $pixelHash, $key.Groups[1].Value) -join '|'
        $ms = [int]$wait.Groups[1].Value
        if (!$hints.ContainsKey($signature) -or $ms -gt $hints[$signature]) { $hints[$signature] = $ms }
    }
}
$hintRows = $hints.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 32 |
    ForEach-Object { '{0}|{1}' -f $_.Value, $_.Key }
if ($hintRows) { $vars['LARP_CITY_HOT_PIPELINES'] = $hintRows -join ',' }
$manifest | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath "$log.json" -Encoding UTF8

$previous = @(Get-ChildItem Env:LARP_*)
try {
    foreach ($entry in $previous) { [Environment]::SetEnvironmentVariable($entry.Name, $null, 'Process') }
    foreach ($key in $vars.Keys) { [Environment]::SetEnvironmentVariable($key, $vars[$key], 'Process') }
    Write-Host "Session log: $log"
    $arguments = @('run', ('"{0}"' -f $title), '--execute', '--console', 'series-s', '--', '-skipToIIS')
    $process = Start-Process -FilePath $exe -ArgumentList $arguments -WorkingDirectory $root -NoNewWindow -PassThru -Wait -RedirectStandardOutput $log -RedirectStandardError "$log.err"
} finally {
    foreach ($key in $vars.Keys) { [Environment]::SetEnvironmentVariable($key, $null, 'Process') }
    foreach ($entry in $previous) { [Environment]::SetEnvironmentVariable($entry.Name, $entry.Value, 'Process') }
}
if ($process.ExitCode -ne 0) { Write-Warning "LARP exited with code $($process.ExitCode). See $log.err" }
exit $process.ExitCode
