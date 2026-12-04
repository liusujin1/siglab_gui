param([string]$PrepareDirectory = '', [switch]$Elevated)

$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/delivery.ps1"

function New-LanUpdateBundle([string]$Directory) {
    $root = Split-Path -Parent $PSScriptRoot
    $metadataPath = Join-Path $root 'release-metadata.json'
    Assert-NoLink $metadataPath -AllowCloud
    $metadata = Read-JsonFile $metadataPath
    $version = [string]$metadata.version
    Assert-Version $version
    $builtAt = [DateTimeOffset]::ParseExact($metadata.generated_at, 'yyyy-MM-ddTHH:mm:sszzz',
        [Globalization.CultureInfo]::InvariantCulture)
    $expected = @('VIanalysis.exe', 'VNATest.exe', 'VNAUpdater.exe', 'vna_app.dll')
    $package = Join-Path $root 'package'
    Assert-NoLink $package -AllowCloud
    $actual = @(Get-ChildItem -LiteralPath $package -Force | Select-Object -ExpandProperty Name)
    if (@($metadata.files).Count -ne $expected.Count -or $actual.Count -ne $expected.Count -or
        (Compare-Object $expected $metadata.files.name) -or (Compare-Object $expected $actual)) {
        throw 'Invalid VNA Native deployment file list'
    }
    foreach ($item in $metadata.files) {
        $file = Join-Path $package $item.name
        Assert-NoLink $file -AllowCloud
        if (!(Test-Path -LiteralPath $file -PathType Leaf) -or
            (Get-Item -LiteralPath $file).Length -ne $item.bytes -or (Get-Sha256 $file) -ne $item.sha256) {
            throw "Deployment file integrity check failed: $($item.name)"
        }
    }
    if (Test-Path -LiteralPath $Directory) { throw "Staging already exists: $Directory" }
    Assert-NoLink $Directory
    [void][IO.Directory]::CreateDirectory($Directory)
    $pending = Join-Path $Directory 'package.pending'
    $archive = [IO.Compression.ZipFile]::Open($pending, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($name in $expected) {
            $entry = $archive.CreateEntry($name, [IO.Compression.CompressionLevel]::Optimal)
            $entry.LastWriteTime = $builtAt
            $inputStream = [IO.File]::OpenRead((Join-Path $package $name))
            try {
                $outputStream = $entry.Open()
                try { $inputStream.CopyTo($outputStream) } finally { $outputStream.Dispose() }
            } finally { $inputStream.Dispose() }
        }
    } finally { $archive.Dispose() }
    $hash = Get-Sha256 $pending
    $size = (Get-Item -LiteralPath $pending).Length
    $name = "LAN_VNA_Native_v${version}_${hash}.zip"
    [IO.File]::Move($pending, (Join-Path $Directory $name))
    Write-JsonFile (Join-Path $Directory 'manifest.json') ([ordered]@{
        product = 'VNA Native'
        channel = 'stable'
        latest = $version
        generated_at = $metadata.generated_at
        full = [ordered]@{ url = $name; sha256 = $hash; size = $size; archive_type = 'zip' }
        updates = @()
    })
    [void](Test-LanBundle $Directory)
}

if ($PrepareDirectory) {
    New-LanUpdateBundle ([IO.Path]::GetFullPath($PrepareDirectory))
    return
}

$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    if ($Elevated) { throw 'Administrator rights were not granted' }
    $command = "& '" + $PSCommandPath.Replace("'", "''") + "' -Elevated"
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($command))
    $process = Start-Process -FilePath "$PSHOME/powershell.exe" -Verb RunAs `
        -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-EncodedCommand', $encoded) -Wait -PassThru
    exit $process.ExitCode
}

$parent = [IO.Path]::GetTempPath()
$staging = Join-Path $parent ('VNA-Delivery-' + [guid]::NewGuid().ToString('N'))
try {
    New-LanUpdateBundle $staging
    & "$PSHOME/powershell.exe" -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'deploy-to-server.ps1') -BundlePath $staging
    $result = $LASTEXITCODE
} finally {
    if (Test-Path -LiteralPath $staging) {
        try { Remove-LanDeliveryWork $staging $parent }
        catch { Write-Warning "Could not remove deployment staging: $_" }
    }
}
exit $result
