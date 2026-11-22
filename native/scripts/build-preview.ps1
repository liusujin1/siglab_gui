param(
    [string]$OutputDirectory = '',
    [string]$ToolDirectory = '',
    [switch]$SkipTests,
    [switch]$SkipWindowSmoke
)
$ErrorActionPreference = 'Stop'
$nativeRoot = Split-Path -Parent $PSScriptRoot
$repository = Split-Path -Parent $nativeRoot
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
$version = ([regex]::Match([IO.File]::ReadAllText((Join-Path $nativeRoot 'Cargo.toml')),
    '(?m)^version = "([^"]+)"')).Groups[1].Value
if (-not $version) { throw 'Cannot read native workspace version.' }
if (-not $OutputDirectory) {
    $OutputDirectory = Join-Path $repository "dist\PythonVNA_Native_Extended_Preview_v$version"
}
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)
if ((Split-Path -Leaf $OutputDirectory) -notlike 'PythonVNA_Native_Extended_Preview_v*') {
    throw 'Use a PythonVNA_Native_Extended_Preview_v* directory separate from existing releases.'
}
$evidence = Join-Path $nativeRoot ('target\candidate-verification\' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $evidence -Force | Out-Null
Write-Host "Candidate verification: $evidence"
$testLog = Join-Path $evidence 'cargo-test.log'
Push-Location $nativeRoot
try {
    & (Join-Path $PSScriptRoot 'build-format-deps.ps1')
    if (-not $SkipTests) {
        & $cargo +1.77.2 test --locked --workspace --target x86_64-pc-windows-msvc |
            Tee-Object -FilePath $testLog
        if ($LASTEXITCODE -ne 0) { throw "Rust tests failed. See $testLog" }
    }
    & $cargo +1.77.2 build --locked --release --workspace --target x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw 'Rust release build failed.' }
    $metadataJson = & $cargo +1.77.2 metadata --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read Cargo build directory and license metadata.' }
    $metadata = ($metadataJson | Out-String) | ConvertFrom-Json
    $cargoTarget = [IO.Path]::GetFullPath([string]$metadata.target_directory)
    Write-Host "Cargo target: $cargoTarget"
    New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
    foreach ($name in @('PythonVNATest.exe', 'VIanalysis.exe', 'vna-native-check.exe')) {
        Copy-Item -LiteralPath (Join-Path $cargoTarget "x86_64-pc-windows-msvc\release\$name") -Destination $OutputDirectory -Force
    }
    Copy-Item -LiteralPath (Join-Path $nativeRoot 'target\format-bridge\Release\vna_formats.dll') -Destination $OutputDirectory -Force
    Copy-Item -LiteralPath (Join-Path $nativeRoot 'README.md') -Destination $OutputDirectory -Force
    $previewDocs = Join-Path $OutputDirectory 'docs'
    New-Item -ItemType Directory -Path $previewDocs -Force | Out-Null
    foreach ($name in @('migration-roadmap.md', 'offline-development.md', 'validation-usb2404-2026-11-20.md',
        'validation-ni-usb4431-2026-11-20.md',
        'stage-d-preview-checklist.md')) {
        Copy-Item -LiteralPath (Join-Path $nativeRoot "docs\$name") -Destination $previewDocs -Force
    }
    New-Item -ItemType Directory -Path (Join-Path $OutputDirectory 'profiles') -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $repository 'profiles\USB2404_DASP_modes.json') -Destination (Join-Path $OutputDirectory 'profiles') -Force
    & (Join-Path $OutputDirectory 'vna-native-check.exe') --make-impact-demo (Join-Path $OutputDirectory 'examples') --no-dialog
    if ($LASTEXITCODE -ne 0) { throw 'Native acquisition example generation failed.' }

    $notices = New-Object Text.StringBuilder
    [void]$notices.AppendLine('PythonVNA Rust preview - third-party licenses')
    [void]$notices.AppendLine("`r`n===== NumPy SeedSequence and PCG64 [MIT] =====")
    [void]$notices.AppendLine([IO.File]::ReadAllText((Join-Path $nativeRoot 'third-party\notices\numpy-pcg64.txt')))
    [void]$notices.AppendLine([IO.File]::ReadAllText((Join-Path $nativeRoot 'third-party\notices\numpy-ziggurat.txt')))
    foreach ($package in ($metadata.packages | Where-Object source | Sort-Object name,version)) {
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
        [void]$notices.AppendLine([IO.File]::ReadAllText((Join-Path $nativeRoot "vendor-build\$entry")))
    }
    $rustc = if ($ToolDirectory) { Join-Path $env:CARGO_HOME 'bin\rustc.exe' } else { (Get-Command rustc).Source }
    $sysroot = & $rustc +1.77.2 --print sysroot
    if ($LASTEXITCODE -ne 0) { throw 'Cannot locate Rust runtime licenses.' }
    foreach ($name in @('LICENSE-MIT', 'LICENSE-APACHE', 'COPYRIGHT')) {
        [void]$notices.AppendLine("`r`n===== Rust 1.77.2 $name =====")
        [void]$notices.AppendLine([IO.File]::ReadAllText((Join-Path $sysroot "share\doc\rust\$name")))
    }
    $utf8 = New-Object Text.UTF8Encoding($false)
    [IO.File]::WriteAllText((Join-Path $OutputDirectory 'THIRD_PARTY_NOTICES.txt'), $notices.ToString(), $utf8)
    & (Join-Path $PSScriptRoot 'verify-preview.ps1') -PreviewDirectory $OutputDirectory `
        -ReportRoot $evidence -SkipWindowSmoke:$SkipWindowSmoke
    $runtimeInputs = @(Get-Item -LiteralPath (Join-Path $nativeRoot 'target\format-bridge\Release\vna_formats.dll'),
        (Join-Path $repository 'profiles\USB2404_DASP_modes.json') | ForEach-Object {
            [ordered]@{name=$_.Name; sha256=(Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash}
        })
    $files = @(Get-ChildItem -LiteralPath $OutputDirectory -File -Recurse |
        Where-Object Name -ne 'preview-build.json' | ForEach-Object {
            [ordered]@{name=$_.FullName.Substring($OutputDirectory.Length+1).Replace('\','/');
                bytes=$_.Length; sha256=(Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash}
        })
    $dirtySources = @(& git -C $repository status --porcelain -- native build_native_preview.bat).Count -gt 0
    $sourceRoots = @('Cargo.toml','Cargo.lock','rust-toolchain.toml','.cargo','apps','crates','docs','format-bridge','scripts','third-party','README.md') |
        ForEach-Object { Join-Path $nativeRoot $_ }
    $sourceFiles = @(Get-ChildItem -LiteralPath $sourceRoots -Recurse -File | Sort-Object FullName |
        ForEach-Object {
            [ordered]@{name=$_.FullName.Substring($nativeRoot.Length+1).Replace('\','/');
                sha256=(Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash}
        })
    $manifest = [ordered]@{
        channel='native-extended-preview'; version=$version; python_baseline='3.2.41'
        frontend='egui'
        git_head=(& git -C $repository rev-parse HEAD); git_branch=(& git -C $repository branch --show-current)
        includes_uncommitted_sources=$dirtySources; rust_toolchain='1.77.2'
        target='x86_64-pc-windows-msvc'; format_bridge_abi=4
        win7_current_build_tested=$false; real_acquisition_tested=$false
        full_feature_migration_complete=$false
        window_smoke_tested=(-not $SkipWindowSmoke)
        rust_workspace_tested=(-not $SkipTests)
        rust_workspace_test_log_sha256=$(if (-not $SkipTests) {
            (Get-FileHash -LiteralPath $testLog -Algorithm SHA256).Hash
        })
        cargo_lock_sha256=(Get-FileHash -LiteralPath (Join-Path $nativeRoot 'Cargo.lock') -Algorithm SHA256).Hash
        runtime_inputs=$runtimeInputs
        source_files=$sourceFiles
        files=$files
    }
    [IO.File]::WriteAllText((Join-Path $OutputDirectory 'preview-build.json'), ($manifest | ConvertTo-Json -Depth 8), $utf8)
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = "$OutputDirectory.zip"
    if (Test-Path -LiteralPath $archive) { Remove-Item -LiteralPath $archive -Force }
    [IO.Compression.ZipFile]::CreateFromDirectory($OutputDirectory, $archive)
    if ((Get-Item -LiteralPath $archive).Length -gt 49000000) { throw 'LAN ZIP exceeds 49,000,000 bytes.' }
    $sevenZip = Join-Path $env:ProgramFiles '7-Zip\7z.exe'
    if (Test-Path -LiteralPath $sevenZip) {
        $sevenArchive = "$OutputDirectory.7z"
        if (Test-Path -LiteralPath $sevenArchive) { Remove-Item -LiteralPath $sevenArchive -Force }
        & $sevenZip a -t7z -mx=9 $sevenArchive "$OutputDirectory\*" | Out-Null
        if ($LASTEXITCODE -ne 0) { throw '7z compression failed.' }
        if ((Get-Item -LiteralPath $sevenArchive).Length -gt 49000000) { throw 'LAN 7z exceeds 49,000,000 bytes.' }
    }
    Get-ChildItem -LiteralPath $OutputDirectory -File | Select-Object Name,Length
    Write-Host "Native preview: $OutputDirectory"
    Write-Host "ZIP: $archive"
} finally { Pop-Location }
