param(
    [Parameter(Mandatory=$true)][string]$ReleasePath,
    [string]$OutputDirectory = '',
    [string]$LanManifestUrl = 'http://172.17.160.21:8095/vna-rust/manifest.json',
    [switch]$IncludeClient,
    [switch]$ServerOnly
)

$ErrorActionPreference = 'Stop'
$nativeRoot = Split-Path -Parent $PSScriptRoot
$tools = Join-Path $nativeRoot 'deploy\lan-update'
. (Join-Path $tools 'delivery.ps1')
if ($IncludeClient -and $ServerOnly) { throw 'Choose -IncludeClient or -ServerOnly.' }

$release = (Get-Item -LiteralPath $ReleasePath).FullName
if ((Split-Path -Leaf $release) -notmatch '^VNA_Native_v(\d+\.\d+\.\d+(?:\.\d+)?)$') {
    throw 'Release directory must be named VNA_Native_v<version>.'
}
$version = $Matches[1]
$distRoot = if ($OutputDirectory) { [IO.Path]::GetFullPath($OutputDirectory) } else { Split-Path -Parent $release }
$required = @('VIanalysis.exe', 'VNATest.exe', 'VNAUpdater.exe', 'vna_app.dll')
$files = @(foreach ($name in $required) {
    $path = Join-Path $release $name
    Assert-NoLink $path -AllowCloud
    $file = Get-Item -LiteralPath $path
    if ($file.PSIsContainer) { throw "Missing program file: $path" }
    [ordered]@{ name = $name; bytes = $file.Length; sha256 = Get-Sha256 $path }
})
$runtime = [Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes((Join-Path $release 'vna_app.dll')))
if (!$runtime.Contains($LanManifestUrl)) { throw 'LAN update URL is missing from vna_app.dll.' }
$sevenZip = @("$env:ProgramFiles\7-Zip\7z.exe", "${env:ProgramFiles(x86)}\7-Zip\7z.exe", '7z.exe') |
    ForEach-Object { Get-Command $_ -CommandType Application -ErrorAction SilentlyContinue } | Select-Object -First 1
if (!$sevenZip) { throw '7-Zip is required to build the LAN package.' }
[void][IO.Directory]::CreateDirectory($distRoot)
$delivery = Join-Path $distRoot "LAN_VNA_v${version}_delivery.7z"
$client = Join-Path $distRoot "VNA_Native_v${version}_LAN.7z"
if ((Test-Path -LiteralPath $delivery) -or ($IncludeClient -and (Test-Path -LiteralPath $client))) {
    throw 'LAN output already exists. Use a new output directory.'
}
$work = Join-Path $distRoot ('VNA-Delivery-' + [guid]::NewGuid().ToString('N'))
Assert-NoLink $work

function New-VerifiedArchive([string]$Source, [string[]]$Entries, [string]$Archive, [string]$Verification) {
    Push-Location -LiteralPath $Source
    try {
        & $sevenZip.Source a -t7z -mx=1 $Archive @Entries | Out-Null
        if ($LASTEXITCODE) { throw '7z compression failed.' }
    } finally { Pop-Location }
    & $sevenZip.Source x $Archive "-o$Verification" | Out-Null
    if ($LASTEXITCODE) { throw '7z integrity check failed.' }
    $expected = @(foreach ($entry in $Entries) {
        Get-ChildItem -LiteralPath (Join-Path $Source $entry) -Recurse -File -Force
    })
    if (@(Get-ChildItem -LiteralPath $Verification -Recurse -File -Force).Count -ne $expected.Count) {
        throw 'Unexpected LAN archive file count.'
    }
    foreach ($file in $expected) {
        $relative = $file.FullName.Substring($Source.Length + 1)
        if ((Get-Sha256 (Join-Path $Verification $relative)) -ne (Get-Sha256 $file.FullName)) {
            throw "Archive file integrity check failed: $relative"
        }
    }
}

try {
    $source = Join-Path $work 'source'
    $package = Join-Path $source 'package'
    $sourceTools = Join-Path $source 'tools'
    [void][IO.Directory]::CreateDirectory($package)
    [void][IO.Directory]::CreateDirectory($sourceTools)
    foreach ($file in $files) {
        Copy-Item -LiteralPath (Join-Path $release $file.name) -Destination $package
        if ((Get-Sha256 (Join-Path $package $file.name)) -ne $file.sha256) {
            throw "Program file changed while preparing the LAN package: $($file.name)"
        }
    }
    foreach ($tool in @('common.ps1', 'transfer.ps1', 'delivery-runtime.ps1', 'delivery.ps1', 'deploy-to-server.ps1',
        'server-deployment.ps1', 'import.ps1', 'install_server.bat', 'install-server.ps1', 'configure_client.bat',
        'configure-client.ps1', 'deploy-package.ps1')) {
        Copy-Item -LiteralPath (Join-Path $tools $tool) -Destination $sourceTools
    }
    Copy-Item -LiteralPath (Join-Path $tools 'deploy_package.bat') -Destination (Join-Path $source 'deploy_to_server.bat')
    Write-JsonFile (Join-Path $source 'release-metadata.json') ([ordered]@{
        version = $version; generated_at = (Get-Date -Format 'yyyy-MM-ddTHH:mm:sszzz'); files = $files
    })
    $staged = Join-Path $work 'delivery.7z'
    New-VerifiedArchive $source @('deploy_to_server.bat', 'release-metadata.json', 'package', 'tools') $staged (Join-Path $work 'verified-delivery')
    if ($IncludeClient) {
        $stagedClient = Join-Path $work 'client.7z'
        New-VerifiedArchive $package $required $stagedClient (Join-Path $work 'verified-client')
        [IO.File]::Move($stagedClient, $client)
        Write-Host "LAN client 7z: $client"
    }
    [IO.File]::Move($staged, $delivery)
    Write-Host "LAN server 7z: $delivery"
} finally {
    if (Test-Path -LiteralPath $work) { Remove-LanDeliveryWork $work $distRoot }
}
