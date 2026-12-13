[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PresentMon,
    [Parameter(Mandatory)][ValidateRange(1,2147483647)][int]$GameProcessId,
    [Parameter(Mandatory)][string]$OutputDirectory,
    [Parameter(Mandatory)][ValidateSet('prologue','city','driving','camera','soak','repeat','smoke')][string]$Scenario,
    [Parameter(Mandatory)][ValidateSet('cold','warm')][string]$CacheState,
    [Parameter(Mandatory)][ValidateSet('A','B')][string]$GraphicsCategory,
    [Parameter(Mandatory)][switch]$FrameGenerationOff,
    [ValidateRange(5,7200)][int]$Seconds = 120
)
$ErrorActionPreference = 'Stop'
if (!$FrameGenerationOff) { throw 'Disable all frame generation before capturing.' }
$collector = (Get-Item -LiteralPath $PresentMon).FullName
$game = Get-Process -Id $GameProcessId
$gameExe = $game.Path
if (!$gameExe) { throw 'Cannot verify the target executable.' }
$directory = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
if (Test-Path -LiteralPath $directory) { throw "Capture directory already exists: $directory" }
[IO.Directory]::CreateDirectory($directory) | Out-Null
$csv = Join-Path $directory 'presents.csv'
function Get-Sha256([string]$Path) {
    $stream = [IO.File]::OpenRead($Path)
    $hash = [Security.Cryptography.SHA256]::Create()
    try { [BitConverter]::ToString($hash.ComputeHash($stream)).Replace('-', '') }
    finally { $stream.Dispose(); $hash.Dispose() }
}
$manifest = [ordered]@{
    scenario = $Scenario
    graphicsCategory = $GraphicsCategory
    cacheState = $CacheState
    secondsRequested = $Seconds
    frameGenerationOff = $true
    processId = $GameProcessId
    executableSha256 = Get-Sha256 $gameExe
    collectorSha256 = Get-Sha256 $collector
    startedUtc = [DateTime]::UtcNow.ToString('o')
}
$captureOptions = @{
    FilePath = $collector
    ArgumentList = @('--process_id', $GameProcessId, '--v1_metrics', '--no_track_input',
        '--no_console_stats', '--timed', $Seconds, '--terminate_after_timed', '--terminate_on_proc_exit',
        '--session_name', ('Louis-' + [Guid]::NewGuid().ToString('N')), '--output_file', ('"{0}"' -f $csv))
    NoNewWindow = $true
    PassThru = $true
    RedirectStandardOutput = Join-Path $directory 'collector.out.log'
    RedirectStandardError = Join-Path $directory 'collector.err.log'
}
$capture = Start-Process @captureOptions
$clock = [Diagnostics.Stopwatch]::StartNew()
$probe = @{ OperationTimeoutSec = 3; ErrorAction = 'SilentlyContinue' }
$samples = while (!$capture.WaitForExit(2000)) {
    $game.Refresh()
    if ($game.HasExited) { break }
    $wmiFilter = "Name LIKE 'pid_$($GameProcessId)%'"
    $gpu = @(Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory -Filter $wmiFilter @probe |
        Where-Object Name -Match "^pid_${GameProcessId}_")
    $ram = Get-CimInstance Win32_PerfFormattedData_PerfOS_Memory @probe
    [pscustomobject]@{
        SecondsFromStart = [Math]::Round($clock.Elapsed.TotalSeconds, 3)
        WorkingSetBytes = $game.WorkingSet64
        PrivateBytes = $game.PrivateMemorySize64
        AvailableBytes = $ram.AvailableBytes
        SystemCommitBytes = $ram.CommittedBytes
        SystemCommitLimitBytes = $ram.CommitLimit
        SystemPagesInputPerSecond = $ram.PagesInputPersec
        DedicatedGpuBytes = if ($gpu.Count) { ($gpu | Measure-Object -Property DedicatedUsage -Sum).Sum }
        SharedGpuBytes = if ($gpu.Count) { ($gpu | Measure-Object -Property SharedUsage -Sum).Sum }
    }
}
$capture.WaitForExit()
if (@($samples).Count) {
    $samples | Export-Csv -NoTypeInformation -LiteralPath (Join-Path $directory 'memory.csv')
}
$manifest['collectorExitCode'] = $capture.ExitCode
$manifest['elapsedSeconds'] = [Math]::Round($clock.Elapsed.TotalSeconds, 3)
$manifest | ConvertTo-Json | Set-Content -Encoding UTF8 -LiteralPath (Join-Path $directory 'capture.json')
if ($capture.ExitCode -ne 0 -or !(Test-Path -LiteralPath $csv -PathType Leaf)) {
    throw "PresentMon did not capture the game. See collector logs in $directory"
}
Write-Output $csv
