param(
    [string]$OutputDirectory = '',
    [string]$ToolDirectory = '',
    [uri]$UpdateManifestUrl,
    [string]$LanOutputDirectory = '',
    [uri]$LanManifestUrl = 'http://172.17.160.21:8095/vna-rust/manifest.json',
    [string]$BuildReport = '',
    [switch]$LanFilesOnly,
    [switch]$ZipOnly,
    [switch]$SkipTests,
    [switch]$SkipWindowSmoke
)
$ErrorActionPreference = 'Stop'
$nativeRoot = Split-Path -Parent $PSScriptRoot
$repository = Split-Path -Parent $nativeRoot
. (Join-Path $PSScriptRoot 'set-release-update-resource.ps1')

function Assert-NewOutput([string]$Directory) {
    foreach ($path in @($Directory, "$Directory.zip", "$Directory.7z")) {
        if (Test-Path -LiteralPath $path) {
            throw "Build output already exists: $path. Choose a new -OutputDirectory."
        }
    }
}

function Assert-ArchiveFiles([string]$Extracted, $Expected) {
    $extractedFiles = @(Get-ChildItem -LiteralPath $Extracted -Recurse -File -Force)
    if ($extractedFiles.Count -ne $Expected.Count) {
        throw "Unexpected file count in $Extracted."
    }
    foreach ($entry in $Expected) {
        $path = Join-Path $Extracted $entry.name
        $file = Get-Item -LiteralPath $path
        if ($file.Length -ne $entry.bytes -or
            (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $entry.sha256) {
            throw "Archive validation failed for $($entry.name) in $Extracted."
        }
    }
}

function New-PreviewPackage([string]$OutputDirectory, [string]$Evidence, [uri]$ManifestUrl, [switch]$ChannelOnly) {
    $outputParent = Split-Path -Parent $OutputDirectory
    $staging = Join-Path $outputParent ('.vna-build-' + [Guid]::NewGuid().ToString('N'))
    $packageDirectory = Join-Path $staging 'package'
    try {
        New-Item -ItemType Directory -Path $packageDirectory -Force | Out-Null
        foreach ($name in @('VNATest.exe', 'VIanalysis.exe', 'VNAUpdater.exe', 'vna_app.dll')) {
            Copy-Item -LiteralPath (Join-Path $cargoTarget "x86_64-pc-windows-msvc\release\$name") -Destination $packageDirectory
        }
        $runtimePath = Join-Path $packageDirectory 'vna_app.dll'
        if ($ManifestUrl) { Set-ReleaseUpdateResource $runtimePath $ManifestUrl.AbsoluteUri }
        $runtime = $utf8.GetString([IO.File]::ReadAllBytes($runtimePath))
        if ($runtime.IndexOf($notices.ToString(), [StringComparison]::Ordinal) -lt 0) {
            throw 'Third-party notices are missing from vna_app.dll.'
        }
        $checkerExe = Join-Path $cargoTarget 'x86_64-pc-windows-msvc\release\vna-native-check.exe'
        $examplesDir = Join-Path $evidence 'examples'
        if (!$ChannelOnly) {
            & $checkerExe --make-impact-demo $examplesDir --no-dialog
            if ($LASTEXITCODE -ne 0) { throw 'Native acquisition example generation failed.' }
        }
        & (Join-Path $PSScriptRoot 'verify-preview.ps1') -PreviewDirectory $packageDirectory `
            -CheckerPath $checkerExe -ReportRoot $evidence -ExamplesDirectory $examplesDir `
            -SkipWindowSmoke:$SkipWindowSmoke -ChannelOnly:$ChannelOnly -ExpectedProductVersion $version `
            -ExpectedUpdateManifestUrl $(if ($ManifestUrl) { $ManifestUrl.AbsoluteUri })
        $packageTestLog = Join-Path $Evidence 'cargo-test.log'
        if (-not $SkipTests -and $packageTestLog -ne $testLog) {
            Copy-Item -LiteralPath $testLog -Destination $packageTestLog
        }
        $runtimeInputs = @(Get-Item -LiteralPath (Join-Path $buildTarget 'format-bridge\Release\vna_formats_static.lib'),
            (Join-Path $repository 'profiles\USB2404_DASP_modes.json') | ForEach-Object {
                [ordered]@{name=$_.Name; sha256=(Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash}
            })
        $files = @(Get-ChildItem -LiteralPath $packageDirectory -File -Recurse | ForEach-Object {
                [ordered]@{name=$_.FullName.Substring($packageDirectory.Length+1).Replace('\','/');
                    bytes=$_.Length; sha256=(Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash}
            })
        $dirtySources = @(& git -C $repository status --porcelain -- native build_native_preview.bat).Count -gt 0
        $sourceRoots = @('VERSION','Cargo.toml','Cargo.lock','rust-toolchain.toml','.cargo','apps','crates','deploy','docs','format-bridge','scripts','third-party','README.md') |
            ForEach-Object { Join-Path $nativeRoot $_ }
        $sourceFiles = @(Get-ChildItem -LiteralPath $sourceRoots -Recurse -File | Sort-Object FullName |
            ForEach-Object {
                [ordered]@{name=$_.FullName.Substring($nativeRoot.Length+1).Replace('\','/');
                    sha256=(Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash}
            })
        $manifest = [ordered]@{
            channel='stable'; version=$version; python_baseline='3.2.41'
            frontend='egui'
            git_head=(& git -C $repository rev-parse HEAD); git_branch=(& git -C $repository branch --show-current)
            includes_uncommitted_sources=$dirtySources; rust_toolchain='1.77.2'
            target='x86_64-pc-windows-msvc'; format_bridge_abi=4
            win7_current_build_tested=$false; real_acquisition_tested=$false
            full_feature_migration_complete=$false
            window_smoke_tested=(-not $SkipWindowSmoke)
            full_package_verification=(-not $ChannelOnly)
            rust_workspace_tested=(-not $SkipTests)
            rust_workspace_test_log_sha256=$(if (-not $SkipTests) {
                (Get-FileHash -LiteralPath $packageTestLog -Algorithm SHA256).Hash
            })
            cargo_lock_sha256=(Get-FileHash -LiteralPath (Join-Path $nativeRoot 'Cargo.lock') -Algorithm SHA256).Hash
            third_party_notices_sha256=$noticesHash
            update_manifest_url=$(if ($ManifestUrl) { $ManifestUrl.AbsoluteUri })
            runtime_inputs=$runtimeInputs
            source_files=$sourceFiles
            files=$files
        }
        [IO.File]::WriteAllText((Join-Path $evidence 'preview-build.json'), ($manifest | ConvertTo-Json -Depth 8), $utf8)
        $archive = "$OutputDirectory.zip"
        $stagedZip = $null
        if (!$ChannelOnly) {
            Add-Type -AssemblyName System.IO.Compression.FileSystem
            $stagedZip = Join-Path $staging 'package.zip'
            [IO.Compression.ZipFile]::CreateFromDirectory($packageDirectory, $stagedZip)
            if ((Get-Item -LiteralPath $stagedZip).Length -gt 49000000) { throw 'ZIP exceeds 49,000,000 bytes.' }
            $zipExtract = Join-Path $evidence 'zip-extract'
            [IO.Compression.ZipFile]::ExtractToDirectory($stagedZip, $zipExtract)
            Assert-ArchiveFiles $zipExtract $files
        }

        $sevenZip = Join-Path $env:ProgramFiles '7-Zip\7z.exe'
        $stagedSeven = $null
        if (!$ChannelOnly -and -not $ZipOnly -and (Test-Path -LiteralPath $sevenZip)) {
            $stagedSeven = Join-Path $staging 'package.7z'
            & $sevenZip a -t7z -mx=9 -mmt=2 $stagedSeven "$packageDirectory\*" | Out-Null
            if ($LASTEXITCODE -ne 0) { throw '7z compression failed.' }
            if ((Get-Item -LiteralPath $stagedSeven).Length -gt 49000000) { throw 'LAN 7z exceeds 49,000,000 bytes.' }
            $sevenExtract = Join-Path $evidence '7z-extract'
            & $sevenZip x $stagedSeven "-o$sevenExtract" | Out-Null
            if ($LASTEXITCODE -ne 0) { throw '7z extraction failed.' }
            Assert-ArchiveFiles $sevenExtract $files
        }

        Assert-NewOutput $OutputDirectory
        $publishedZip = $false
        $publishedSeven = $false
        try {
            if ($stagedZip) {
                [IO.File]::Move($stagedZip, $archive)
                $publishedZip = $true
            }
            if ($stagedSeven) {
                [IO.File]::Move($stagedSeven, "$OutputDirectory.7z")
                $publishedSeven = $true
            }
            [IO.Directory]::Move($packageDirectory, $OutputDirectory)
        } catch {
            if ($publishedSeven) { [IO.File]::Move("$OutputDirectory.7z", $stagedSeven) }
            if ($publishedZip) { [IO.File]::Move($archive, $stagedZip) }
            throw
        }
        [IO.Directory]::Delete($staging)
        Get-ChildItem -LiteralPath $OutputDirectory -File | Select-Object Name,Length
        Write-Host "Native preview: $OutputDirectory"
        if ($stagedZip) { Write-Host "ZIP: $archive" }
    } catch {
        if (Test-Path -LiteralPath $staging) { Write-Warning "Build staging retained at $staging" }
        throw
    }
}

if (-not $ToolDirectory) {
    $localTools = Join-Path $repository 'build\rust-demo-tools'
    $mainRoot = Split-Path -Parent (& git -C $repository rev-parse --path-format=absolute --git-common-dir)
    $mainTools = Join-Path $mainRoot 'build\rust-demo-tools'
    $ToolDirectory = @($localTools, $mainTools) | Where-Object {
        Test-Path -LiteralPath (Join-Path $_ 'cargo\bin\cargo.exe')
    } | Select-Object -First 1
}
if ($ToolDirectory) {
    $env:CARGO_HOME = Join-Path $ToolDirectory 'cargo'
    $env:RUSTUP_HOME = Join-Path $ToolDirectory 'rustup'
    $cargo = Join-Path $env:CARGO_HOME 'bin\cargo.exe'
} else {
    $cargo = (Get-Command cargo -ErrorAction Stop).Source
}
$version = [IO.File]::ReadAllText((Join-Path $nativeRoot 'VERSION')).Trim()
if ($version -cnotmatch '\A\d+\.\d+\.\d+\z') { throw 'Invalid native product version.' }
if (-not $OutputDirectory) {
    $distRoot = if ($env:T3_BUILD_CACHE) { Join-Path $env:T3_BUILD_CACHE 'dist\vna' }
        else { Join-Path $repository 'dist' }
    $suffix = (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
    $OutputDirectory = Join-Path $distRoot "VNA_Native_v${version}_candidate_$suffix"
}
function Resolve-NewOutput([string]$Directory) {
    $Directory = [IO.Path]::GetFullPath($Directory)
    $leaf = Split-Path -Leaf $Directory
    if ($leaf -notlike 'VNA_Native_*' -and $leaf -notlike 'PythonVNA_Native_Extended_Preview_v*') {
        throw 'Use a VNA_Native_* or PythonVNA_Native_Extended_Preview_v* directory separate from existing releases.'
    }
    Assert-NewOutput $Directory
    return $Directory
}

$OutputDirectory = Resolve-NewOutput $OutputDirectory
if ($LanFilesOnly -and !$LanOutputDirectory) { throw '-LanFilesOnly requires -LanOutputDirectory.' }
if ($BuildReport) {
    $BuildReport = [IO.Path]::GetFullPath($BuildReport)
    if (Test-Path -LiteralPath $BuildReport) { throw "Build report already exists: $BuildReport" }
}
if ($LanOutputDirectory) {
    $LanOutputDirectory = Resolve-NewOutput $LanOutputDirectory
    if ($LanOutputDirectory -eq $OutputDirectory) { throw 'Use separate public and LAN output directories.' }
}
foreach ($url in @($UpdateManifestUrl, $LanManifestUrl)) {
    if ($url -and (-not $url.IsAbsoluteUri -or $url.Scheme -notin @('http', 'https'))) {
        throw 'Update manifest URLs must be absolute HTTP or HTTPS URLs.'
    }
}

$buildRoot = if ($env:VNA_NATIVE_BUILD_ROOT) {
    [IO.Path]::GetFullPath($env:VNA_NATIVE_BUILD_ROOT)
} else { $nativeRoot }
$buildTarget = if ($env:VNA_NATIVE_BUILD_ROOT) { $buildRoot } else { Join-Path $nativeRoot 'target' }
$evidence = Join-Path $buildTarget ('candidate-verification\' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $evidence -Force | Out-Null
Write-Host "Candidate verification: $evidence"
$testLog = Join-Path $evidence 'cargo-test.log'
$previousNotices = $env:VNA_THIRD_PARTY_NOTICES
Push-Location $nativeRoot
try {
    $env:VNA_THIRD_PARTY_NOTICES = $null
    & (Join-Path $PSScriptRoot 'build-format-deps.ps1')
    if (-not $SkipTests) {
        & $cargo +1.77.2 build --locked -p vna-app-runtime --target x86_64-pc-windows-msvc
        if ($LASTEXITCODE -ne 0) { throw 'Failed to build vna_app.dll for workspace tests.' }
        & $cargo +1.77.2 test --locked --workspace --target x86_64-pc-windows-msvc |
            Tee-Object -FilePath $testLog
        if ($LASTEXITCODE -ne 0) { throw "Rust tests failed. See $testLog" }
    }
    $metadataJson = & $cargo +1.77.2 metadata --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read Cargo build directory and license metadata.' }
    $metadata = ($metadataJson | Out-String) | ConvertFrom-Json
    $cargoTarget = [IO.Path]::GetFullPath([string]$metadata.target_directory)
    Write-Host "Cargo target: $cargoTarget"
    $notices = New-Object Text.StringBuilder
    [void]$notices.AppendLine('PythonVNA Rust preview - third-party licenses')
    [void]$notices.AppendLine("`r`n===== NumPy SeedSequence and PCG64 [MIT] =====")
    [void]$notices.AppendLine([IO.File]::ReadAllText((Join-Path $nativeRoot 'third-party\notices\numpy-pcg64.txt')))
    [void]$notices.AppendLine([IO.File]::ReadAllText((Join-Path $nativeRoot 'third-party\notices\numpy-ziggurat.txt')))
    foreach ($package in ($metadata.packages | Where-Object { $_.source -or $_.name -eq 'ab_glyph' } | Sort-Object name,version)) {
        [void]$notices.AppendLine("`r`n===== $($package.name) $($package.version) [$($package.license)] =====")
        $licenses = @(Get-ChildItem -LiteralPath (Split-Path -Parent $package.manifest_path) -File |
            Where-Object Name -Match '^(LICENSE|COPYING|COPYRIGHT)')
        if ($licenses.Count -eq 0) {
            $supplement = switch -Regex ($package.name) {
                '^(ecolor|eframe|egui|egui-winit|egui_glow|egui_plot|emath|epaint)$' {
                    "egui-$($package.version)-*.txt"; break
                }
                '^(gl_generator|khronos_api)$' { 'gl-rs-Apache-2.0.txt'; break }
                default { "$($package.name)-$($package.version).txt" }
            }
            $licenses = @(Get-ChildItem -Path (Join-Path $nativeRoot "third-party\notices\$supplement") -File)
            if ($licenses.Count -eq 0) { throw "Missing license for $($package.name)" }
        }
        if ($package.name -eq 'epaint') {
            $licenses += @(Get-ChildItem -LiteralPath (Join-Path (Split-Path -Parent $package.manifest_path) 'fonts') -Filter '*.txt' -File)
        }
        foreach ($license in $licenses) { [void]$notices.AppendLine([IO.File]::ReadAllText($license.FullName)) }
    }
    foreach ($entry in @('zlib\LICENSE', 'hdf5\COPYING', 'hdf5\COPYING_LBNL_HDF5', 'matio\COPYING')) {
        [void]$notices.AppendLine("`r`n===== $entry =====")
        [void]$notices.AppendLine([IO.File]::ReadAllText((Join-Path $buildRoot "vendor-build\$entry")))
    }
    $rustc = if ($ToolDirectory) { Join-Path $env:CARGO_HOME 'bin\rustc.exe' } else { (Get-Command rustc).Source }
    $sysroot = & $rustc +1.77.2 --print sysroot
    if ($LASTEXITCODE -ne 0) { throw 'Cannot locate Rust runtime licenses.' }
    foreach ($name in @('LICENSE-MIT', 'LICENSE-APACHE', 'COPYRIGHT')) {
        [void]$notices.AppendLine("`r`n===== Rust 1.77.2 $name =====")
        [void]$notices.AppendLine([IO.File]::ReadAllText((Join-Path $sysroot "share\doc\rust\$name")))
    }
    $utf8 = New-Object Text.UTF8Encoding($false)
    $noticesPath = Join-Path $evidence 'THIRD_PARTY_NOTICES.txt'
    [IO.File]::WriteAllText($noticesPath, $notices.ToString(), $utf8)
    $noticesHash = (Get-FileHash -LiteralPath $noticesPath -Algorithm SHA256).Hash
    if ($previousNotices -and (Test-Path -LiteralPath $previousNotices -PathType Leaf) -and
        (Get-FileHash -LiteralPath $previousNotices -Algorithm SHA256).Hash -eq $noticesHash) {
        $env:VNA_THIRD_PARTY_NOTICES = [IO.Path]::GetFullPath($previousNotices)
    } else {
        $noticesCache = Join-Path $buildTarget 'notice-inputs'
        New-Item -ItemType Directory -Path $noticesCache -Force | Out-Null
        $env:VNA_THIRD_PARTY_NOTICES = Join-Path $noticesCache "$noticesHash.txt"
        if (-not (Test-Path -LiteralPath $env:VNA_THIRD_PARTY_NOTICES)) {
            Copy-Item -LiteralPath $noticesPath -Destination $env:VNA_THIRD_PARTY_NOTICES
        }
    }
    $releaseBuildTimer = [Diagnostics.Stopwatch]::StartNew()
    & $cargo +1.77.2 build --locked --release --workspace --target x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw 'Rust release build failed.' }
    $releaseBuildTimer.Stop()
    Write-Host ("Shared Rust release build: {0}" -f $releaseBuildTimer.Elapsed)
    New-PreviewPackage $OutputDirectory $evidence $UpdateManifestUrl
    if ($LanOutputDirectory) {
        $lanEvidence = Join-Path $buildTarget ('candidate-verification\' + [Guid]::NewGuid().ToString('N'))
        New-Item -ItemType Directory -Path $lanEvidence | Out-Null
        Write-Host "LAN candidate verification: $lanEvidence"
        New-PreviewPackage $LanOutputDirectory $lanEvidence $LanManifestUrl -ChannelOnly:$LanFilesOnly
    }
    if ($BuildReport) {
        [IO.File]::WriteAllText($BuildReport, ([ordered]@{
            version = $version; public = $OutputDirectory; lan = $LanOutputDirectory
            public_evidence = $evidence; lan_evidence = $lanEvidence
            release_build_seconds = [Math]::Round($releaseBuildTimer.Elapsed.TotalSeconds, 2)
        } | ConvertTo-Json), $utf8)
    }
} finally {
    $env:VNA_THIRD_PARTY_NOTICES = $previousNotices
    Pop-Location
}
