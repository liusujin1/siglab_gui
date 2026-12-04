param(
    [switch]$Publish,
    [string]$RunDirectory = '',
    [string]$BaselineManifest = '',
    [string]$BaselineZip = '',
    [string]$ShareDirectory = 'D:\SynologyDrive\codex'
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$native = Split-Path -Parent $PSScriptRoot
$repository = Split-Path -Parent $native
. (Join-Path $native 'deploy\lan-update\common.ps1')
. (Join-Path $PSScriptRoot 'publish-native-update.ps1')
$publicBase = 'https://vna.liusujin.de:8443/vna-rust'
$publicUrl = "$publicBase/manifest.json"
$lanUrl = 'http://172.17.160.21:8095/vna-rust/manifest.json'
$expectedFiles = @('VIanalysis.exe', 'VNATest.exe', 'VNAUpdater.exe', 'vna_app.dll')
$version = [IO.File]::ReadAllText((Join-Path $native 'VERSION')).Trim()
Assert-Version $version
$commit = git -C $repository rev-parse HEAD
if ($LASTEXITCODE) { throw 'Could not read the release commit.' }
if ($Publish) {
    if ($BaselineManifest) { throw 'Publishing uses the live baseline saved in the release run.' }
    if (@(git -C $repository status --porcelain -- native build_native_preview.bat profiles/USB2404_DASP_modes.json).Count) {
        throw 'Commit the native release sources before publishing.'
    }
    if (!(Test-Path -LiteralPath $ShareDirectory -PathType Container)) { throw 'The shared codex directory is unavailable.' }
}

$cache = if ($env:T3_BUILD_CACHE) { $env:T3_BUILD_CACHE } else { 'C:\BuildCache' }
if (!$RunDirectory) { $RunDirectory = Join-Path $cache "dist\vna\release-v$version" }
$RunDirectory = [IO.Path]::GetFullPath($RunDirectory)
[void][IO.Directory]::CreateDirectory($RunDirectory)
Write-Host "Release run: $RunDirectory"
$runLock = [IO.File]::Open((Join-Path $RunDirectory 'release.lock'), 'OpenOrCreate', 'ReadWrite', 'None')

function Assert-ProgramFiles([string]$Directory, $Files) {
    if (@($Files).Count -ne $expectedFiles.Count -or (Compare-Object $expectedFiles $Files.name)) {
        throw "Unexpected program file list: $Directory"
    }
    foreach ($file in $Files) {
        $path = Join-Path $Directory $file.name
        if ((Get-Item -LiteralPath $path).Length -ne $file.bytes -or (Get-Sha256 $path) -ne $file.sha256) {
            throw "Program file mismatch: $path"
        }
    }
}

function Test-NativeUpgrade([uri]$Manifest, [string]$Name, $Build) {
    $client = Join-Path $verification $Name
    [void][IO.Directory]::CreateDirectory($client)
    foreach ($file in $expectedFiles) {
        Copy-Item -LiteralPath (Join-Path $priorClient $file) -Destination $client
    }
    $updater = Join-Path $verification 'VNAUpdaterRunner.exe'
    if (!(Test-Path -LiteralPath $updater)) {
        Copy-Item -LiteralPath (Join-Path $priorClient 'VNAUpdater.exe') -Destination $updater
    }
    $arguments = @('--manifest-url', "`"$($Manifest.AbsoluteUri)`"", '--current-version', $baseline.latest,
        '--target-dir', "`"$client`"", '--wait-seconds', '0', '--no-dialog')
    $process = Start-Process -FilePath $updater -ArgumentList $arguments -WindowStyle Hidden -PassThru
    if (!$process.WaitForExit(45000)) { Stop-Process -Id $process.Id; throw "Updater timed out: $Name" }
    if ($process.ExitCode) { throw "Updater failed: $Name exited $($process.ExitCode)" }
    $update = Get-Content -LiteralPath (Join-Path $client 'UPDATE_LOG.txt') -Encoding UTF8 |
        Where-Object { $_.StartsWith('{') } | Select-Object -Last 1 | ConvertFrom-Json
    if ($update.updated_to -ne $version -or $update.package_kind -ne 'full') {
        throw "Unexpected updater result: $Name"
    }
    Assert-ProgramFiles $client $Build.files
    Write-Host "$Name upgraded $($baseline.latest) to $version and verified four binaries"
    return $update
}

try {
    $baselineFile = Join-Path $RunDirectory 'baseline-manifest.json'
    $baselineMode = Join-Path $RunDirectory 'baseline-source.txt'
    $mode = if ($BaselineManifest) { 'local' } else { 'public' }
    if (Test-Path -LiteralPath $baselineFile) {
        if ((Get-Content -LiteralPath $baselineMode -Raw).Trim() -ne $mode -or
            ($BaselineManifest -and (Get-Sha256 $BaselineManifest) -ne (Get-Sha256 $baselineFile))) {
            throw 'This run already has a different baseline. Use another run directory.'
        }
    } else {
        $pending = "$baselineFile.pending"
        if ($BaselineManifest) { Copy-Item -LiteralPath $BaselineManifest -Destination $pending }
        else { Invoke-WebRequest -UseBasicParsing -TimeoutSec 20 -Uri $publicUrl -OutFile $pending }
        $candidateBaseline = Read-JsonFile $pending
        Assert-Version $candidateBaseline.latest
        if ([version]$candidateBaseline.latest -ge [version]$version) {
            throw "Release $version must be newer than stable baseline $($candidateBaseline.latest)."
        }
        [IO.File]::WriteAllText($baselineMode, $mode)
        [IO.File]::Move($pending, $baselineFile)
    }
    $baseline = Read-JsonFile $baselineFile
    Assert-Version $baseline.latest
    if ($baseline.product -ne 'VNA Native' -or $baseline.channel -ne 'stable' -or
        [version]$baseline.latest -ge [version]$version -or $baseline.full.archive_type -ne 'zip' -or
        $baseline.full.url -cne "$publicBase/VNA_Native_v$($baseline.latest).zip" -or
        $baseline.full.sha256 -notmatch '^[a-f0-9]{64}$') { throw 'Invalid or unsupported stable upgrade baseline.' }

    $priorZip = Join-Path $RunDirectory 'baseline.zip'
    if (!(Test-Path -LiteralPath $priorZip)) {
        $pending = "$priorZip.pending"
        if ($BaselineZip) { Copy-Item -LiteralPath $BaselineZip -Destination $pending }
        else { Invoke-WebRequest -UseBasicParsing -TimeoutSec 45 -Uri $baseline.full.url -OutFile $pending }
        if ((Get-Item -LiteralPath $pending).Length -ne $baseline.full.size -or (Get-Sha256 $pending) -ne $baseline.full.sha256) {
            throw 'Baseline archive differs from the saved stable manifest.'
        }
        [IO.File]::Move($pending, $priorZip)
    }
    if ((Get-Item -LiteralPath $priorZip).Length -ne $baseline.full.size -or (Get-Sha256 $priorZip) -ne $baseline.full.sha256) {
        throw 'Cached baseline archive differs from the saved stable manifest.'
    }

    $public = Join-Path $RunDirectory "public\VNA_Native_v$version"
    $lan = Join-Path $RunDirectory "lan\VNA_Native_v$version"
    $buildReport = Join-Path $RunDirectory 'build.json'
    if (!(Test-Path -LiteralPath $buildReport)) {
        if (!$env:VNA_NATIVE_BUILD_ROOT) { $env:VNA_NATIVE_BUILD_ROOT = Join-Path $cache 'build\vna\native' }
        $bridge = Join-Path $env:VNA_NATIVE_BUILD_ROOT 'format-bridge\Release\vna_formats.dll'
        if (!$env:VNA_FORMATS_DLL -and (Test-Path -LiteralPath $bridge -PathType Leaf)) { $env:VNA_FORMATS_DLL = $bridge }
        $cachedCmake = Join-Path $cache 'build\vna\tools\cmake\data\bin'
        if (!(Get-Command cmake -ErrorAction SilentlyContinue) -and (Test-Path -LiteralPath (Join-Path $cachedCmake 'cmake.exe'))) {
            $env:PATH = "$cachedCmake;$env:PATH"
        }
        & (Join-Path $PSScriptRoot 'build-preview.ps1') -OutputDirectory $public -UpdateManifestUrl $publicUrl `
            -LanOutputDirectory $lan -LanManifestUrl $lanUrl -ZipOnly -LanFilesOnly -BuildReport $buildReport
    }
    $build = Read-JsonFile $buildReport
    if ($build.version -ne $version -or $build.public -ne $public -or $build.lan -ne $lan) {
        throw 'Build report belongs to a different release. Use another run directory.'
    }
    $publicBuild = Read-JsonFile (Join-Path $build.public_evidence 'preview-build.json')
    $lanBuild = Read-JsonFile (Join-Path $build.lan_evidence 'preview-build.json')
    $testLog = Join-Path $build.public_evidence 'cargo-test.log'
    if (!$publicBuild.rust_workspace_tested -or !$publicBuild.full_package_verification -or
        (Get-Sha256 $testLog) -ne $publicBuild.rust_workspace_test_log_sha256 -or
        (Compare-Object $publicBuild.source_files $lanBuild.source_files -Property name,sha256) -or
        (Compare-Object $publicBuild.runtime_inputs $lanBuild.runtime_inputs -Property name,sha256) -or
        (Compare-Object @($publicBuild.files | Where-Object name -ne 'vna_app.dll') `
            @($lanBuild.files | Where-Object name -ne 'vna_app.dll') -Property name,bytes,sha256)) {
        throw 'Release build evidence or shared binaries differ between channels.'
    }
    foreach ($channel in @($publicBuild, $lanBuild)) {
        if ($channel.version -ne $version -or $channel.git_head -ne $commit -or !$channel.window_smoke_tested -or
            ($Publish -and $channel.includes_uncommitted_sources)) { throw 'Release build evidence is stale or unverified.' }
    }
    $orchestration = @('scripts/release-native.ps1', 'scripts/publish-native-update.ps1')
    foreach ($source in $publicBuild.source_files | Where-Object { $_.name -notin $orchestration }) {
        if ((Get-Sha256 (Join-Path $native $source.name)) -ne $source.sha256) {
            throw "Source changed since the release build: $($source.name)"
        }
    }
    if ($publicBuild.update_manifest_url -cne $publicUrl -or $lanBuild.update_manifest_url -cne $lanUrl) {
        throw 'Release channels use different update addresses than expected.'
    }
    Assert-ProgramFiles $public $publicBuild.files
    Assert-ProgramFiles $lan $lanBuild.files

    $verification = Join-Path $RunDirectory ('verification-' + [guid]::NewGuid().ToString('N'))
    [void][IO.Directory]::CreateDirectory($verification)
    $priorClient = Join-Path $verification 'baseline'
    [IO.Compression.ZipFile]::ExtractToDirectory($priorZip, $priorClient)

    $name = "VNA_Native_v$version.zip"
    $publicZip = "$public.zip"
    $publicEntry = [ordered]@{ url = "$publicBase/$name"; archive_type = 'zip'
        sha256 = Get-Sha256 $publicZip; size = (Get-Item -LiteralPath $publicZip).Length }
    $publicManifest = Join-Path $RunDirectory 'public-manifest.json'
    if (!(Test-Path -LiteralPath $publicManifest)) {
        Write-JsonFile $publicManifest ([ordered]@{
            product = 'VNA Native'; channel = 'stable'; latest = $version
            generated_at = (Get-Date -Format 'yyyy-MM-ddTHH:mm:sszzz'); full = $publicEntry; updates = @()
        })
    }
    $published = Read-JsonFile $publicManifest
    if ($published.product -ne 'VNA Native' -or $published.channel -ne 'stable' -or
        $published.latest -ne $version -or $published.full.archive_type -ne 'zip' -or $published.updates.Count -ne 0 -or
        $published.full.url -cne $publicEntry.url -or
        $published.full.sha256 -ne $publicEntry.sha256 -or $published.full.size -ne $publicEntry.size) {
        throw 'Public package differs from the manifest saved in the release run.'
    }
    $published.full.url = ([uri]::new($publicZip)).AbsoluteUri
    $publicSimulation = Join-Path $verification 'public-simulation.json'
    Write-JsonFile $publicSimulation $published
    $publicTest = Test-NativeUpgrade ([uri]::new($publicSimulation)) 'public-simulation' $publicBuild

    $lanArchive = Join-Path $RunDirectory "LAN_VNA_v${version}_delivery.7z"
    if (!(Test-Path -LiteralPath $lanArchive)) {
        & (Join-Path $PSScriptRoot 'build-lan-release.ps1') -ReleasePath $lan -OutputDirectory $RunDirectory -LanManifestUrl $lanUrl
    }
    $sevenZip = @("$env:ProgramFiles\7-Zip\7z.exe", "${env:ProgramFiles(x86)}\7-Zip\7z.exe", '7z.exe') |
        ForEach-Object { Get-Command $_ -CommandType Application -ErrorAction SilentlyContinue } | Select-Object -First 1
    if (!$sevenZip) { throw '7-Zip is required to verify the LAN delivery.' }
    $extracted = Join-Path $verification 'lan-delivery'
    & $sevenZip.Source x $lanArchive "-o$extracted" | Out-Null
    if ($LASTEXITCODE) { throw 'Could not extract the LAN delivery.' }
    if (Get-ChildItem -LiteralPath $extracted -Recurse -File | Where-Object { $_.Name -match '\.(zip|7z|part\d+)$' }) {
        throw 'LAN delivery contains a nested archive.'
    }
    Assert-ProgramFiles (Join-Path $extracted 'package') $lanBuild.files
    $lanTools = Join-Path $native 'deploy\lan-update'
    if ((Get-Sha256 (Join-Path $extracted 'deploy_to_server.bat')) -ne (Get-Sha256 (Join-Path $lanTools 'deploy_package.bat'))) {
        throw 'The LAN launcher differs from the release source.'
    }
    foreach ($tool in Get-ChildItem -LiteralPath (Join-Path $extracted 'tools') -File -Recurse) {
        if ((Get-Sha256 $tool.FullName) -ne (Get-Sha256 (Join-Path $lanTools $tool.Name))) {
            throw "A LAN deployment tool differs from the release source: $($tool.Name)"
        }
    }
    if ((Read-JsonFile (Join-Path $extracted 'release-metadata.json')).version -ne $version) {
        throw 'Unexpected LAN delivery version.'
    }
    $prepared = Join-Path $verification 'lan-prepared'
    & (Join-Path $extracted 'tools\deploy-package.ps1') -PrepareDirectory $prepared
    $server = Join-Path $verification 'lan-server'
    & (Join-Path $extracted 'tools\import.ps1') -BundlePath $prepared -ServerRoot $server
    $lanTest = Test-NativeUpgrade ([uri]::new((Join-Path $server 'public\vna-rust\manifest.json'))) 'lan-simulation' $lanBuild
    $lanHash = Get-Sha256 $lanArchive

    $liveTest = $null
    $shared = $null
    if ($Publish) {
        $shared = Join-Path $ShareDirectory (Split-Path -Leaf $lanArchive)
        if ((Test-Path -LiteralPath $shared) -and (Get-Sha256 $shared) -ne $lanHash) {
            throw 'The shared LAN package already exists with different content.'
        }
        Publish-NativeUpdate $publicUrl $baselineFile $publicManifest $publicZip $verification
        $liveManifest = Join-Path $verification 'public-live-manifest.json'
        Invoke-WebRequest -UseBasicParsing -TimeoutSec 20 -Uri $publicUrl -OutFile $liveManifest
        if ((Get-Sha256 $liveManifest) -ne (Get-Sha256 $publicManifest)) { throw 'Published manifest differs from the verified manifest.' }
        $liveTest = Test-NativeUpgrade ([uri]$publicUrl) 'public-live' $publicBuild
        if (!(Test-Path -LiteralPath $shared)) {
            $pending = Join-Path $ShareDirectory ('.vna-release-' + [guid]::NewGuid().ToString('N') + '.pending')
            Copy-Item -LiteralPath $lanArchive -Destination $pending
            if ((Get-Sha256 $pending) -ne $lanHash) { throw 'Shared LAN package copy failed integrity verification.' }
            [IO.File]::Move($pending, $shared)
        }
        if ((Get-Sha256 $shared) -ne $lanHash) { throw 'The shared LAN package already exists with different content.' }
    }
    $report = Join-Path $verification 'release-verification.json'
    Write-JsonFile $report ([ordered]@{
        version = $version; git_head = $commit; upgrade_from = $baseline.latest
        public = $publicTest; lan = $lanTest; live = $liveTest; shared = $shared
        lan_archive = $lanArchive; lan_sha256 = $lanHash; build = $buildReport
    })
    Write-Host "Release verification: $report"
} finally {
    $runLock.Dispose()
}
