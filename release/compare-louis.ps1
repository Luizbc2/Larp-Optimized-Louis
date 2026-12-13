[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Baseline,
    [string]$Candidate,
    [string]$BaselineSwapChain,
    [string]$CandidateSwapChain,
    [ValidateRange(0,86400)][double]$BaselineStart = 0,
    [ValidateRange(0,86400)][double]$BaselineEnd = 86400,
    [ValidateRange(0,86400)][double]$CandidateStart = 0,
    [ValidateRange(0,86400)][double]$CandidateEnd = 86400,
    [string]$OutputJson
)
$ErrorActionPreference = 'Stop'

function Get-PresentStats([string]$Path, [string]$SwapChain, [double]$Start, [double]$End) {
    $csv = Get-Item -LiteralPath $Path
    $rows = @(Import-Csv -LiteralPath $csv.FullName)
    if (!$rows.Count) { throw "Empty frame capture: $Path" }
    if ($Start -ge $End) { throw "The start must precede the end: $Path" }
    $culture = [Globalization.CultureInfo]::InvariantCulture
    $native = $null -ne $rows[0].PSObject.Properties['BaseIntervalMs']
    if ($native) {
        $chain = @($rows | Where-Object {
            $time = [double]::Parse($_.ElapsedSeconds, $culture)
            $time -ge $Start -and $time -lt $End
        })
    } else {
        if (!$rows[0].PSObject.Properties['MsBetweenPresents'] -or
            !$rows[0].PSObject.Properties['SwapChainAddress'] -or !$rows[0].PSObject.Properties['ProcessID']) {
            throw "Expected a Louis XeSS base capture or a PresentMon --v1_metrics CSV: $Path"
        }
        if (@($rows.ProcessID | Sort-Object -Unique).Count -ne 1) { throw "Capture one process by PID: $Path" }
        if ($Start -ne 0 -or $End -ne 86400) {
            $rows = @($rows | Where-Object {
                $time = [double]::Parse($_.TimeInSeconds, $culture)
                $time -ge $Start -and $time -lt $End
            })
        }
        if (!$rows.Count) { throw "No presents in the requested range: $Path" }
        $chains = @($rows | Group-Object SwapChainAddress | Sort-Object Count -Descending)
        if (!$SwapChain) {
            if ($chains.Count -gt 1 -and $chains[0].Count -lt ($rows.Count * 0.9)) {
                throw "Multiple active swap chains. Supply the address of the game swap chain: $Path"
            }
            $SwapChain = $chains[0].Name
        }
        $chain = @($rows | Where-Object SwapChainAddress -EQ $SwapChain)
    }
    if ($chain.Count -lt 2) { throw "Fewer than two presents in the selected stream: $Path" }
    $durations = [Collections.Generic.List[double]]::new()
    $over50 = $over100 = $inTarget = $dropped = $displayed = 0
    [double]$sum = 0
    # The first interval can straddle the start of the capture.
    foreach ($row in ($chain | Select-Object -Skip 1)) {
        $value = if ($native) { $row.BaseIntervalMs } else { $row.MsBetweenPresents }
        $ms = [double]::Parse($value, $culture)
        if ($ms -le 0 -or [double]::IsNaN($ms) -or [double]::IsInfinity($ms)) {
            throw "Invalid present interval on swap chain $SwapChain in $Path"
        }
        $durations.Add($ms)
        $sum += $ms
        if ($ms -gt 50) { $over50++ }
        if ($ms -gt 100) { $over100++ }
        if ($ms -ge (1000.0 / 30) -and $ms -le 40) { $inTarget++ }
        if ($native) { $displayed += [int]::Parse($row.DisplayedPictures, $culture) }
        elseif ($row.Dropped -in '1','true') { $dropped++ }
    }
    $durations.Sort()
    $n = $durations.Count
    $mid = [int][Math]::Floor($n / 2)
    $median = if ($n % 2) { $durations[$mid] } else { ($durations[$mid - 1] + $durations[$mid]) / 2 }
    $seconds = $sum / 1000
    $manifestPath = Join-Path $csv.DirectoryName 'capture.json'
    $metadata = if (Test-Path -LiteralPath $manifestPath -PathType Leaf) {
        Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
    }
    [pscustomobject]@{
        Csv = $csv.FullName
        Metadata = $metadata
        Source = if ($native) { 'XeSS title presents' } else { 'PresentMon presents' }
        SwapChain = $SwapChain
        Intervals = $n
        Seconds = [Math]::Round($seconds, 3)
        Fps = [Math]::Round($n / $seconds, 3)
        DisplayedFps = if ($native) { [Math]::Round($displayed / $seconds, 3) }
        Low1Pct = Get-Low $durations 0.01
        Low01Pct = Get-Low $durations 0.001
        MedianMs = [Math]::Round($median, 3)
        P95Ms = [Math]::Round($durations[([int][Math]::Ceiling($n * 0.95) - 1)], 3)
        P99Ms = [Math]::Round($durations[([int][Math]::Ceiling($n * 0.99) - 1)], 3)
        MaxMs = [Math]::Round($durations[$n - 1], 3)
        Over50Ms = $over50
        Over100Ms = $over100
        Over50PerMinute = [Math]::Round($over50 * 60 / $seconds, 3)
        Over100PerMinute = [Math]::Round($over100 * 60 / $seconds, 3)
        TargetBandPct = [Math]::Round($inTarget * 100 / $n, 3)
        DroppedPresents = if (!$native) { $dropped }
    }
}

function Get-Low($Sorted, [double]$Fraction) {
    if ($Sorted.Count * $Fraction -lt 1) { return $null }
    $tail = [int][Math]::Ceiling($Sorted.Count * $Fraction)
    [double]$total = 0
    for ($i = $Sorted.Count - $tail; $i -lt $Sorted.Count; $i++) { $total += $Sorted[$i] }
    [Math]::Round(1000 * $tail / $total, 3)
}

$before = Get-PresentStats $Baseline $BaselineSwapChain $BaselineStart $BaselineEnd
if ($Candidate) {
    $after = Get-PresentStats $Candidate $CandidateSwapChain $CandidateStart $CandidateEnd
    foreach ($property in 'scenario','cacheState') {
        if ($before.Metadata -and $after.Metadata -and $before.Metadata.$property -ne $after.Metadata.$property) {
            throw "Mismatching $property. Compare captures of the same scenario and cache state."
        }
    }
    $differences = [ordered]@{}
    foreach ($metric in 'Fps','Low1Pct','Low01Pct','MedianMs','P95Ms','P99Ms','Over50PerMinute','Over100PerMinute','TargetBandPct') {
        if ($null -ne $before.$metric -and $null -ne $after.$metric) {
            $differences[$metric] = [Math]::Round($after.$metric - $before.$metric, 3)
        }
    }
    $result = [pscustomobject]@{ Baseline = $before; Candidate = $after; Delta = $differences }
} else {
    $result = $before
}
if ($OutputJson) { $result | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $OutputJson -Encoding UTF8 }
$result
