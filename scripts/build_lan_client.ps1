param(
    [Parameter(Mandatory=$true)]
    [string]$ReleasePath,

    [ValidateRange(1,49000000)]
    [long]$PartSizeBytes = 49000000
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$distRoot = [IO.Path]::GetFullPath((Join-Path $root 'dist'))
$distPrefix = $distRoot.TrimEnd('\') + '\'
. "$root/deploy/lan-update/common.ps1"

$release = [IO.Path]::GetFullPath($ReleasePath)
if (-not $release.StartsWith($distPrefix, [StringComparison]::OrdinalIgnoreCase)) {
    throw "Release folder must be inside dist: $release"
}
Assert-NoLink $release -AllowCloud
if (-not (Test-Path -LiteralPath $release -PathType Container)) {
    throw "Release folder was not found: $release"
}
$releaseName = Split-Path -Leaf $release
if ($releaseName -notmatch '^PythonVNA_Suite_v(\d+\.\d+\.\d+(\.\d+)?)$') {
    throw "Unexpected release folder name: $releaseName"
}
$version = $Matches[1]
$versionText = [IO.File]::ReadAllText((Join-Path $release 'VERSION.txt'))
if ($versionText -notmatch ('(?m)^Version:\s*' + [regex]::Escape($version) + '\s*$')) {
    throw 'Release folder version does not match VERSION.txt.'
}
$executables = @('PythonVNATest.exe', 'VIanalysis.exe', 'PythonVNAUpdater.exe')
foreach ($name in $executables) {
    if (-not (Test-Path -LiteralPath (Join-Path $release $name) -PathType Leaf)) {
        throw "Required executable was not found: $name"
    }
}
$linked = Get-ChildItem -LiteralPath $release -Recurse -Force |
    Where-Object { $_.Attributes -band [IO.FileAttributes]::ReparsePoint } |
    Select-Object -First 1
if ($linked) {
    throw "Linked release entry is not supported: $($linked.FullName)"
}

$sevenZip = $null
foreach ($candidate in @(
    (Join-Path $env:ProgramFiles '7-Zip/7z.exe'),
    (Join-Path ${env:ProgramFiles(x86)} '7-Zip/7z.exe'),
    '7z.exe'
)) {
    $command = Get-Command $candidate -ErrorAction SilentlyContinue
    if ($command -and (Test-Path -LiteralPath $command.Source -PathType Leaf)) {
        $sevenZip = $command.Source
        break
    }
}
if (-not $sevenZip) {
    throw '7-Zip is required on the build computer.'
}

$clientName = "PythonVNA_Suite_LAN_v$version"
$clientRoot = Join-Path $distRoot $clientName
$deliveryRoot = Join-Path $distRoot "CLIENT_LAN_v${version}_delivery"
foreach ($path in @($clientRoot, $deliveryRoot)) {
    Assert-NoLink $path -AllowCloud
    if (Test-Path -LiteralPath $path) {
        throw "Output already exists; no files were changed: $path"
    }
}

[void][IO.Directory]::CreateDirectory($clientRoot)
Get-ChildItem -LiteralPath $release -Force | ForEach-Object {
    Copy-Item -LiteralPath $_.FullName -Destination $clientRoot -Recurse
}
$settings = [ordered]@{manifest_url=''; channel='stable'}
foreach ($relativePath in @(
    'update_config.json', 'update_config.example.json',
    '_internal/update_config.json', '_internal/update_config.example.json'
)) {
    Write-JsonFile (Join-Path $clientRoot $relativePath) $settings
}

$tools = Join-Path $clientRoot 'lan_tools'
[void][IO.Directory]::CreateDirectory($tools)
foreach ($name in @('common.ps1', 'configure-client.ps1')) {
    Copy-Item -LiteralPath (Join-Path $root "deploy/lan-update/$name") -Destination $tools
}
$configureBatch = @'
@echo off
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0lan_tools\configure-client.ps1" -InstallPath "%~dp0." %*
set "RESULT=%ERRORLEVEL%"
echo Exit code: %RESULT%
pause
exit /b %RESULT%
'@
[IO.File]::WriteAllText(
    (Join-Path $clientRoot 'configure_client.bat'),
    ($configureBatch -replace '\r?\n', "`r`n") + "`r`n",
    [Text.Encoding]::ASCII
)
$notes = @(
    "PythonVNA Suite LAN client v$version"
    ''
    'Keep all .7z.001 / .7z.002 parts in the same folder.'
    'Open the .7z.001 file with 7-Zip and extract the entire software folder.'
    'Use a local disk rather than a network share for faster startup.'
    ''
    'Both applications work offline. No public update server is configured.'
    'For LAN updates, close both applications and run configure_client.bat.'
    'Enter the actual LAN server origin or its /pythonvna/manifest.json URL.'
    'The configuration tool verifies the LAN manifest before saving the address.'
    'Then restart the application and use Check for updates.'
    'Existing PYTHON_VNA_UPDATE_MANIFEST_URL environment overrides must be removed.'
    ''
    'These are client software files. They do not deploy an update server.'
    'Use the separate LAN_vVERSION_delivery folder to update the LAN server.'
    'Online update packages use ZIP and do not require 7-Zip on the client.'
) -join "`r`n"
[IO.File]::WriteAllText((Join-Path $clientRoot 'LAN_README.txt'), $notes + "`r`n", [Text.Encoding]::ASCII)

foreach ($name in $executables) {
    if ((Get-Sha256 (Join-Path $release $name)) -ne (Get-Sha256 (Join-Path $clientRoot $name))) {
        throw "Client executable does not match the tested release: $name"
    }
}
[void][IO.Directory]::CreateDirectory($deliveryRoot)
$archivePath = Join-Path $deliveryRoot "$clientName.7z"
Write-Host "Packing LAN client v$version; maximum part size: $PartSizeBytes bytes"
& $sevenZip a -t7z -mx=9 -m0=LZMA2 -md=256m -mfb=273 -ms=on "-v${PartSizeBytes}b" $archivePath $clientRoot | Out-Host
if ($LASTEXITCODE -ne 0) {
    throw "LAN client archive creation failed: $LASTEXITCODE"
}
$parts = @(Get-ChildItem -LiteralPath $deliveryRoot -File | Sort-Object Name)
if ($parts.Count -eq 0 -or @($parts | Where-Object Length -GT $PartSizeBytes).Count -gt 0) {
    throw 'LAN client archive parts are missing or exceed the configured size limit.'
}
& $sevenZip t $parts[0].FullName | Out-Host
if ($LASTEXITCODE -ne 0) {
    throw "LAN client archive integrity check failed: $LASTEXITCODE"
}
Write-Host "LAN client folder: $clientRoot"
Write-Host "LAN client delivery: $deliveryRoot"
$parts | Select-Object Name, Length | Format-Table -AutoSize | Out-Host
Write-Output $deliveryRoot
