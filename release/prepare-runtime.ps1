[CmdletBinding()]
param([string]$ArchiveDirectory)
$ErrorActionPreference = 'Stop'
$bin = $PSScriptRoot
function Install-RuntimeFiles {
    param([string]$Name, [string]$Url, [string]$Digest, [hashtable]$Files)
    $missing = @($Files.Keys | Where-Object {
        $Files[$_] -like '*.dll' -and !(Test-Path -LiteralPath (Join-Path $bin $Files[$_]) -PathType Leaf)
    })
    if (!$missing.Count) { return }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = $null
    $tmp = $null
    try {
        if ($ArchiveDirectory) {
            $path = Join-Path $ArchiveDirectory "$Name.zip"
        } else {
            $tmp = [IO.Path]::GetTempFileName()
            $path = $tmp
            Write-Host "Downloading runtime from $Url"
            $ProgressPreference = 'SilentlyContinue'
            Invoke-WebRequest -Uri $Url -OutFile $path -UseBasicParsing
        }
        if ((Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash -ne $Digest) {
            throw "SHA-256 mismatch for $Name.zip. Nothing extracted from this archive."
        }
        $archive = [IO.Compression.ZipFile]::OpenRead($path)
        foreach ($key in $Files.Keys) {
            $out = Join-Path $bin $Files[$key]
            if (Test-Path -LiteralPath $out -PathType Leaf) { continue }
            $entry = $archive.GetEntry($key)
            if (!$entry) { throw "Missing $key in $Name.zip" }
            [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($out))
            $staged = "$out.$([guid]::NewGuid().ToString('N')).part"
            try {
                [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $staged)
                [IO.File]::Move($staged, $out)
            } finally {
                if (Test-Path -LiteralPath $staged -PathType Leaf) { Remove-Item -LiteralPath $staged }
            }
        }
    } finally {
        if ($archive) { $archive.Dispose() }
        if ($tmp) { Remove-Item -LiteralPath $tmp -ErrorAction SilentlyContinue }
    }
}

$amd = @{}
foreach ($file in 'SDL3.dll','msvcp140.dll','vcruntime140.dll','vcruntime140_1.dll',
    'D3D12/D3D12Core.dll','D3D12/d3d12SDKLayers.dll',
    'fsr/amd_fidelityfx_loader_dx12.dll','fsr/amd_fidelityfx_upscaler_dx12.dll') {
    $amd["bin/$file"] = $file
}
Install-RuntimeFiles 'amd' 'https://github.com/iceboerg00/larp-amd/releases/download/amd-4.6/larp-amd-4.6.zip' 'A8F9C2B57D41147A440CC2AA4217C815F78DD9D48D56D27DA0259304F5351A1B' $amd
Install-RuntimeFiles 'intel' 'https://github.com/intel/xess/releases/download/v3.0.2/XeSS_SDK_3.0.2.zip' '88B8A373F30E33F3558A77A93E634F11B8132FC3047EA1A8EDEEAD32B8471990' @{
    'bin/libxess_fg.dll' = 'xess/libxess_fg.dll'
    'bin/libxell.dll' = 'xess/libxell.dll'
    'LICENSE.txt' = 'xess/LICENSE-XeSS.txt'
    'third-party-programs.txt' = 'xess/third-party-programs.txt'
}
