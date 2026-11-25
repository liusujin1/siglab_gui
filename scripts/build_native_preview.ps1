param(
    [string]$OutputDirectory = '',
    [switch]$SkipTests
)

$ErrorActionPreference = 'Stop'
$repository = Split-Path -Parent $PSScriptRoot
$native = Join-Path $repository 'native'
$isolated = Join-Path $repository 'build\rust-demo-tools'
$isolatedCargo = Join-Path $isolated 'cargo\bin\cargo.exe'
if (Test-Path -LiteralPath $isolatedCargo) {
    $env:CARGO_HOME = Join-Path $isolated 'cargo'
    $env:RUSTUP_HOME = Join-Path $isolated 'rustup'
    $cargo = $isolatedCargo
} else {
    $cargo = (Get-Command cargo -ErrorAction Stop).Source
}
if (-not $OutputDirectory) {
    $OutputDirectory = Join-Path $repository 'dist\PythonVNA_Native_Preview_v0.1.0'
}
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)
if ((Split-Path -Leaf $OutputDirectory) -notlike '*Native*Preview*') {
    throw 'Output directory must contain Native and Preview to keep it separate from Python releases.'
}

Push-Location $native
try {
    if (-not $SkipTests) {
        & $cargo '+1.77.2' test --locked --workspace
        if ($LASTEXITCODE -ne 0) { throw 'Native workspace tests failed.' }
    }
    & $cargo '+1.77.2' build --locked --release --target x86_64-pc-windows-msvc -p vna-apps
    if ($LASTEXITCODE -ne 0) { throw 'Native preview build failed.' }
    New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
    foreach ($name in @('PythonVNATest.exe', 'VIanalysis.exe')) {
        $source = Join-Path $native "target\x86_64-pc-windows-msvc\release\$name"
        Copy-Item -LiteralPath $source -Destination (Join-Path $OutputDirectory $name) -Force
    }
    Copy-Item -LiteralPath (Join-Path $native 'README.md') -Destination $OutputDirectory -Force
    foreach ($name in @('measure-startup.ps1', 'measure-startup.bat', 'check-drivers.bat')) {
        Copy-Item -LiteralPath (Join-Path $native "tools\$name") -Destination $OutputDirectory -Force
    }
    $metadataText = & $cargo '+1.77.2' metadata --locked --format-version 1
    if ($LASTEXITCODE -ne 0) { throw 'Could not read locked dependency metadata.' }
    $metadata = $metadataText | ConvertFrom-Json
    $notices = New-Object Text.StringBuilder
    [void]$notices.AppendLine('PythonVNA Native Preview - third-party notices')
    foreach ($package in ($metadata.packages | Where-Object source | Sort-Object name)) {
        [void]$notices.AppendLine("`r`n===== $($package.name) $($package.version) ($($package.license)) =====")
        $packageDirectory = Split-Path -Parent $package.manifest_path
        $licenses = @(Get-ChildItem -LiteralPath $packageDirectory -File |
            Where-Object { $_.Name -match '^(LICENSE|COPYING|COPYRIGHT)' })
        if ($licenses.Count -eq 0) { throw "License text not found for $($package.name)." }
        foreach ($license in $licenses) {
            [void]$notices.AppendLine("`r`n$($license.Name)")
            [void]$notices.AppendLine([IO.File]::ReadAllText($license.FullName))
        }
    }
    $demoNotice = Join-Path $repository 'dist\RustVNADemo_v0.1.0\THIRD_PARTY_NOTICES.txt'
    # The demo notices include the fixed Rust runtime's MIT license and COPYRIGHT.
    if (Test-Path -LiteralPath $demoNotice) {
        [void]$notices.AppendLine([IO.File]::ReadAllText($demoNotice))
    } else {
        foreach ($name in @('LICENSE-MIT', 'COPYRIGHT')) {
            $response = Invoke-WebRequest -UseBasicParsing -Uri "https://raw.githubusercontent.com/rust-lang/rust/1.77.2/$name"
            [void]$notices.AppendLine("`r`n===== Rust 1.77.2 $name =====")
            [void]$notices.AppendLine([string]$response.Content)
        }
    }
    [IO.File]::WriteAllText((Join-Path $OutputDirectory 'THIRD_PARTY_NOTICES.txt'), $notices.ToString())

    $files = @(Get-ChildItem -LiteralPath $OutputDirectory -File | Where-Object Name -ne 'preview-build.json' | ForEach-Object {
        [ordered]@{ name = $_.Name; bytes = $_.Length; sha256 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash }
    })
    $head = & git -C $repository rev-parse HEAD
    $branch = & git -C $repository branch --show-current
    $dirty = @(& git -C $repository status --porcelain -- native scripts/build_native_preview.ps1 build_native_preview.bat).Count -gt 0
    $manifest = [ordered]@{
        channel = 'native-preview'; version = '0.1.0'; python_baseline = '3.2.41'
        git_head = [string]$head; includes_uncommitted_sources = $dirty
        git_branch = [string]$branch
        cargo_lock_sha256 = (Get-FileHash -LiteralPath (Join-Path $native 'Cargo.lock') -Algorithm SHA256).Hash
        rust_toolchain = '1.77.2'; target = 'x86_64-pc-windows-msvc'
        minimum_os_test_target = 'Windows 7 SP1 x64'
        win7_current_build_tested = $false; real_acquisition_tested = $false
        full_feature_migration_complete = $false; files = $files
    }
    $utf8 = New-Object Text.UTF8Encoding($false)
    [IO.File]::WriteAllText((Join-Path $OutputDirectory 'preview-build.json'), ($manifest | ConvertTo-Json -Depth 6), $utf8)
    $archive = "$OutputDirectory.zip"
    if (Test-Path -LiteralPath $archive) { Remove-Item -LiteralPath $archive -Force }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::CreateFromDirectory($OutputDirectory, $archive)
    if ((Get-Item -LiteralPath $archive).Length -gt 49000000) {
        throw 'Preview ZIP exceeds LAN maximum of 49,000,000 bytes.'
    }
    $sevenZip = Join-Path $env:ProgramFiles '7-Zip\7z.exe'
    if (Test-Path -LiteralPath $sevenZip) {
        $sevenArchive = "$OutputDirectory.7z"
        if (Test-Path -LiteralPath $sevenArchive) { Remove-Item -LiteralPath $sevenArchive -Force }
        & $sevenZip a -t7z -mx=9 $sevenArchive "$OutputDirectory\*" | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'Could not create native preview 7z archive.' }
        if ((Get-Item -LiteralPath $sevenArchive).Length -gt 49000000) {
            throw 'Preview archive exceeds LAN maximum of 49,000,000 bytes.'
        }
    }
    Get-ChildItem -LiteralPath $OutputDirectory -File | Select-Object Name, Length
    Write-Host "Native preview: $OutputDirectory"
    Write-Host "ZIP archive: $archive"
} finally {
    Pop-Location
}
