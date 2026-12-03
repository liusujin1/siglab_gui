param(
    [Parameter(Mandatory=$true)]
    [string]$ReleasePath,

    [string]$OutputDirectory = '',

    [string]$LanManifestUrl = 'http://172.17.160.21:8095/vna-rust/manifest.json',

    [string]$PublicBaseUrl = 'https://vna.liusujin.de:8443/vna-rust',

    [ValidateRange(1,49000000)]
    [long]$PartSizeBytes = 49000000,

    [switch]$ServerOnly
)

$ErrorActionPreference = 'Stop'
$nativeRoot = Split-Path -Parent $PSScriptRoot
$lanTools = Join-Path $nativeRoot 'deploy\lan-update'
. (Join-Path $lanTools 'common.ps1')
. (Join-Path $lanTools 'delivery.ps1')

$release = [IO.Path]::GetFullPath($ReleasePath)
$distRoot = if ($OutputDirectory) { [IO.Path]::GetFullPath($OutputDirectory) }
    else { Split-Path -Parent $release }
if (-not (Test-Path -LiteralPath $release -PathType Container)) {
    throw "Release directory was not found: $release"
}
$releaseName = Split-Path -Leaf $release
if ($releaseName -notmatch '^VNA_Native_v(\d+\.\d+\.\d+(\.\d+)?)$') {
    throw "Release folder name must match VNA_Native_v<version>: $releaseName"
}
$version = $Matches[1]
$requiredFiles = @('VNATest.exe', 'VIanalysis.exe', 'VNAUpdater.exe', 'vna_app.dll')
foreach ($name in $requiredFiles) {
    if (-not (Test-Path -LiteralPath (Join-Path $release $name) -PathType Leaf)) {
        throw "Required release file missing: $name"
    }
}
$releaseZip = "$release.zip"
if (-not (Test-Path -LiteralPath $releaseZip -PathType Leaf)) {
    throw "Release ZIP missing: $releaseZip"
}
$runtime = [Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes((Join-Path $release 'vna_app.dll')))
if ($runtime.IndexOf($LanManifestUrl, [StringComparison]::Ordinal) -lt 0) {
    throw "LAN update URL is missing from vna_app.dll. Use build-preview.ps1 -UpdateManifestUrl $LanManifestUrl."
}
$archive = [IO.Compression.ZipFile]::OpenRead($releaseZip)
try {
    if ($archive.Entries.Count -ne $requiredFiles.Count) { throw 'Unexpected release ZIP file count.' }
    $hashAlgorithm = [Security.Cryptography.SHA256]::Create()
    try {
        foreach ($name in $requiredFiles) {
            $entry = $archive.GetEntry($name)
            if (-not $entry) { throw "Release ZIP entry missing: $name" }
            $stream = $entry.Open()
            try { $hash = [BitConverter]::ToString($hashAlgorithm.ComputeHash($stream)).Replace('-', '') }
            finally { $stream.Dispose() }
            if ($hash -ne (Get-Sha256 (Join-Path $release $name))) { throw "Release ZIP binary mismatch: $name" }
        }
    } finally { $hashAlgorithm.Dispose() }
} finally { $archive.Dispose() }

$deliveryDir = Join-Path $distRoot "LAN_VNA_v${version}_delivery"
$manifestPath = Join-Path (Split-Path -Parent $release) "vna_rust_v${version}_lan_source.json"
foreach ($path in @($deliveryDir, $manifestPath)) {
    if (Test-Path -LiteralPath $path) { throw "Output already exists: $path" }
}

if (-not $ServerOnly) {
    $sevenZip = $null
    foreach ($candidate in @(
        (Join-Path $env:ProgramFiles '7-Zip\7z.exe'),
        (Join-Path ${env:ProgramFiles(x86)} '7-Zip\7z.exe'),
        '7z.exe'
    )) {
        $cmd = Get-Command $candidate -ErrorAction SilentlyContinue
        if ($cmd -and (Test-Path -LiteralPath $cmd.Source -PathType Leaf)) {
            $sevenZip = $cmd.Source
            break
        }
    }
    if (-not $sevenZip) { throw '7-Zip is required to build the LAN client .7z package.' }

    # 1. Build LAN client package
    $lanClientName = "VNA_Native_v${version}_LAN"
    $lanClientDir = Join-Path $distRoot $lanClientName
    $lanClient7z = Join-Path $distRoot "$lanClientName.7z"
    foreach ($path in @($lanClientDir, $lanClient7z)) {
        if (Test-Path -LiteralPath $path) { throw "Output already exists: $path" }
    }
    [void][IO.Directory]::CreateDirectory($lanClientDir)
    foreach ($name in $requiredFiles) {
        Copy-Item -LiteralPath (Join-Path $release $name) -Destination (Join-Path $lanClientDir $name)
    }
    foreach ($name in $requiredFiles) {
        if ((Get-Sha256 (Join-Path $release $name)) -ne (Get-Sha256 (Join-Path $lanClientDir $name))) {
            throw "LAN client binary mismatch: $name"
        }
    }
    & $sevenZip a -t7z -mx=9 -m0=LZMA2 -md=64m -mfb=273 -ms=on $lanClient7z $lanClientDir | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "7z creation failed: $LASTEXITCODE" }
    $clientBytes = (Get-Item -LiteralPath $lanClient7z).Length
    if ($clientBytes -ge 50000000) { throw "LAN client 7z exceeds 50 MB limit: $clientBytes bytes" }
    & $sevenZip t $lanClient7z | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "LAN client 7z integrity check failed: $LASTEXITCODE" }

    # Verify extracted 7z matches every file byte-for-byte
    $verifyParent = [IO.Path]::GetTempPath()
    $verifyExtract = Join-Path $verifyParent ('VNA-Delivery-' + [guid]::NewGuid().ToString('N'))
    [void][IO.Directory]::CreateDirectory($verifyExtract)
    try {
        & $sevenZip x -y "-o$verifyExtract" $lanClient7z | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "LAN client 7z extract verification failed: $LASTEXITCODE" }
        $extractedRoot = Join-Path $verifyExtract $lanClientName
        if (@(Get-ChildItem -LiteralPath $extractedRoot -Recurse -File -Force).Count -ne $requiredFiles.Count) {
            throw 'Unexpected LAN client archive file count.'
        }
        foreach ($name in $requiredFiles) {
            if ((Get-Sha256 (Join-Path $lanClientDir $name)) -ne (Get-Sha256 (Join-Path $extractedRoot $name))) {
                throw "Extracted LAN client file hash mismatch: $name"
            }
        }
    } finally {
        Remove-LanDeliveryWork $verifyExtract $verifyParent
    }
}

# 2. Build the source manifest and compact LAN server delivery bundle
$zipHash = Get-Sha256 $releaseZip
$zipSize = (Get-Item -LiteralPath $releaseZip).Length
$sourceManifest = [ordered]@{
    product = 'VNA Native'
    channel = 'stable'
    latest = $version
    generated_at = (Get-Date).ToString('yyyy-MM-ddTHH:mm:ssK')
    full = [ordered]@{
        url = ($PublicBaseUrl.TrimEnd('/') + "/$releaseName.zip")
        sha256 = $zipHash
        size = $zipSize
        archive_type = 'zip'
    }
    updates = @()
}
Write-JsonFile $manifestPath $sourceManifest

& (Join-Path $lanTools 'export.ps1') -ManifestPath $manifestPath -OutputPath $deliveryDir -PartSizeBytes $PartSizeBytes -DeliveryLayout Compact
if ($LASTEXITCODE -ne 0) { throw "LAN server delivery export failed: $LASTEXITCODE" }
[void](Test-LanDelivery $deliveryDir)

Write-Host ''
if (-not $ServerOnly) {
    Write-Host "LAN Client Folder : $lanClientDir"
    Write-Host "LAN Client 7z     : $lanClient7z ($clientBytes bytes)"
}
Write-Host "LAN Server Bundle : $deliveryDir"
Get-ChildItem -LiteralPath $deliveryDir -File | Select-Object Name, Length | Format-Table -AutoSize | Out-Host
