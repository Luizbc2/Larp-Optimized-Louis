param([string]$GameDir, [switch]$Check, [switch]$ConfigureOnly)
$ErrorActionPreference = 'Stop'
$bin = $PSScriptRoot
$root = Split-Path -Parent $bin
$gamePathFile = Join-Path $root 'game-dir.txt'

if (!$GameDir -and (Test-Path -LiteralPath $gamePathFile -PathType Leaf)) {
    $GameDir = (Get-Content -LiteralPath $gamePathFile -TotalCount 1).Trim()
}
if (!$GameDir -and !$Check) {
    $GameDir = Read-Host 'Folder containing game_scarlett_master.exe'
}
if (!$GameDir) { throw 'Use -GameDir or set the path in game-dir.txt.' }
$gameFolder = Get-Item -LiteralPath $GameDir.Trim('"')
$title = Join-Path $gameFolder.FullName 'game_scarlett_master.exe'
if (!$gameFolder.PSIsContainer -or !(Test-Path -LiteralPath $title -PathType Leaf)) {
    throw "Game executable missing: $title"
}
if ($ConfigureOnly) {
    Set-Content -LiteralPath $gamePathFile -Value $gameFolder.FullName -Encoding UTF8
    exit 0
}

$exe = Join-Path $bin 'larp-louis.exe'
$shaderDir = Join-Path $bin 'shader-replace'
$fsrDir = Join-Path $bin 'fsr'
$xessDir = Join-Path $bin 'xess'
foreach ($file in $exe, (Join-Path $bin 'D3D12/D3D12Core.dll'), (Join-Path $bin 'SDL3.dll'),
    (Join-Path $fsrDir 'amd_fidelityfx_loader_dx12.dll'), (Join-Path $fsrDir 'amd_fidelityfx_upscaler_dx12.dll')) {
    if (!(Test-Path -LiteralPath $file -PathType Leaf)) {
        throw "Missing runtime file $file. Extract the overlay into a LARP AMD 4.6 runtime."
    }
}
if (!(Test-Path -LiteralPath $shaderDir -PathType Container)) { throw "Missing shader replacements: $shaderDir" }

$xeFiles = 'libxess_fg.dll', 'libxell.dll'
$xeMissing = @($xeFiles | Where-Object { !(Test-Path -LiteralPath (Join-Path $xessDir $_) -PathType Leaf) })
if ($Check) {
    Write-Output "profile=series-s | backend=DirectX12 | xess_fg=2 | output=1920x1080 | missing_xess=$($xeMissing.Count)"
    Write-Output "executable=$exe | game=$title"
    exit 0
}
if ($xeMissing.Count) {
    $temp = Join-Path ([IO.Path]::GetTempPath()) ("louis-xess-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $temp | Out-Null
    try {
        $zip = Join-Path $temp 'xess.zip'
        $sdk = Join-Path $temp 'sdk'
        $url = 'https://github.com/intel/xess/releases/download/v3.0.2/XeSS_SDK_3.0.2.zip'
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        Write-Host 'Downloading XeSS SDK 3.0.2 from Intel.'
        Invoke-WebRequest -UseBasicParsing $url -OutFile $zip -TimeoutSec 900
        $expected = '88B8A373F30E33F3558A77A93E634F11B8132FC3047EA1A8EDEEAD32B8471990'
        if ((Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash -ne $expected) { throw 'XeSS SDK checksum mismatch.' }
        Expand-Archive -LiteralPath $zip -DestinationPath $sdk
        New-Item -ItemType Directory -Path $xessDir -Force | Out-Null
        foreach ($file in $xeFiles) { Copy-Item -LiteralPath (Join-Path $sdk "bin\$file") -Destination $xessDir -Force }
        Copy-Item -LiteralPath (Join-Path $sdk 'LICENSE.txt') -Destination (Join-Path $xessDir 'LICENSE-XeSS.txt') -Force
    } finally {
        if ((Resolve-Path -LiteralPath $temp).ProviderPath -eq $temp) { Remove-Item -LiteralPath $temp -Recurse -Force }
    }
}

Set-Content -LiteralPath $gamePathFile -Value $gameFolder.FullName -Encoding UTF8
Get-ChildItem Env:LARP_* | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$env:LARP_CACHE_DIR = Join-Path $root 'cache'
$env:LARP_DATA_DIR = Join-Path $root 'data'
$env:LARP_FSR_PATH = $fsrDir
$env:LARP_XESS_PATH = $xessDir
$env:LARP_SHADER_REPLACE = $shaderDir
$env:LARP_XESS_FG = '2'
$env:LARP_FRAME_GENERATION = 'off'
$env:LARP_FSR_FG_PROXY = '0'
$env:LARP_PIPELINE_HOLD = 'all'
$env:LARP_CITY_PIPELINES = '1'
$env:LARP_PRESENT_SIZE = '1920x1080'
$env:LARP_TEXTURE_DETAIL = 'full'
$env:LARP_ADAPT_TEXTURE_RADIUS = '1'
$env:LARP_KEPT_MIPS_MB = '512'
$env:LARP_FED_MAPPED = '1'
$env:LARP_NO_TEARING = '1'
$env:LARP_KEEP_GAME_TAA = '1'
$env:LARP_CARD_TIMES = 'queues'
$env:LARP_PRELOAD_THREADS = '4'
$env:LARP_DSTORAGE_ORDER = 'oldest'

$logs = Join-Path $root 'logs'
New-Item -ItemType Directory -Path $logs -Force | Out-Null
$profile = @{}
$recent = Get-ChildItem -LiteralPath $logs -File -Filter 'louis-*.log.err' |
    Sort-Object LastWriteTime -Descending | Select-Object -First 12
foreach ($file in $recent) {
    foreach ($entry in (Select-String -LiteralPath $file.FullName -SimpleMatch 'waited for its pipeline in play')) {
        $line = $entry.Line -replace '\x1b\[[0-9;]*m', ''
        $wait = [regex]::Match($line, 'ms=(\d+).*lasting=false.*shaders=\[([^\]]+)\]')
        $key = [regex]::Match($line, 'pipeline="?([a-f0-9]{32})')
        if (!$wait.Success -or !$key.Success) { continue }
        $shaders = $wait.Groups[2].Value
        $geometry = [regex]::Match($shaders, '(mesh|vertex) ([a-f0-9]{16})')
        if (!$geometry.Success) { continue }
        $pixel = [regex]::Match($shaders, 'pixel ([a-f0-9]{16})')
        $pixelHash = if ($pixel.Success) { $pixel.Groups[1].Value } else { '-' }
        $id = @($geometry.Groups[1].Value, $geometry.Groups[2].Value, $pixelHash, $key.Groups[1].Value) -join '|'
        $ms = [int]$wait.Groups[1].Value
        if (!$profile.ContainsKey($id) -or $ms -gt $profile[$id]) { $profile[$id] = $ms }
    }
}
$hintRows = $profile.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 32 |
    ForEach-Object { '{0}|{1}' -f $_.Value, $_.Key }
$env:LARP_CITY_HOT_PIPELINES = $hintRows -join ','
$log = Join-Path $logs ("louis-" + (Get-Date -Format 'yyyyMMdd-HHmmss-fff') + ".log")
Write-Host "Session log: $log"
$arguments = @('run', ('"{0}"' -f $title), '--execute', '--console', 'series-s', '--', '-skipToIIS')
$process = Start-Process -FilePath $exe -ArgumentList $arguments -WorkingDirectory $root -NoNewWindow -PassThru -Wait -RedirectStandardOutput $log -RedirectStandardError "$log.err"
exit $process.ExitCode
