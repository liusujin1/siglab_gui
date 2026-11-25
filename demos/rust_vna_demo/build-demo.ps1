param(
    [string]$OutputDirectory = '',
    [switch]$SkipTests
)

$ErrorActionPreference = 'Stop'
$projectPath = Split-Path -Parent $MyInvocation.MyCommand.Path
$repositoryPath = Split-Path -Parent (Split-Path -Parent $projectPath)
$isolatedTools = Join-Path $repositoryPath 'build\rust-demo-tools'
$isolatedCargo = Join-Path $isolatedTools 'cargo\bin\cargo.exe'
if (Test-Path -LiteralPath $isolatedCargo) {
    $env:CARGO_HOME = Join-Path $isolatedTools 'cargo'
    $env:RUSTUP_HOME = Join-Path $isolatedTools 'rustup'
    $cargo = $isolatedCargo
    $rustup = Join-Path $isolatedTools 'cargo\bin\rustup.exe'
} else {
    $cargo = (Get-Command cargo -ErrorAction Stop).Source
    $rustup = (Get-Command rustup -ErrorAction Stop).Source
}
if (-not $OutputDirectory) {
    $OutputDirectory = Join-Path $repositoryPath 'dist\RustVNADemo_v0.1.0'
}
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)
New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null

Push-Location $projectPath
try {
    if (-not $SkipTests) {
        & $cargo '+1.77.2' test --locked
        if ($LASTEXITCODE -ne 0) { throw 'Rust demo tests failed.' }
    }
    foreach ($target in @('x86_64-pc-windows-msvc', 'i686-pc-windows-msvc')) {
        & $rustup target add --toolchain 1.77.2 $target
        if ($LASTEXITCODE -ne 0) { throw "Could not install target $target." }
        & $cargo '+1.77.2' rustc --locked --release --target $target -- `
            -C 'link-arg=/SUBSYSTEM:WINDOWS,6.01' -C 'link-arg=/OSVERSION:6.1'
        if ($LASTEXITCODE -ne 0) { throw "Rust demo build failed for $target." }
        $architecture = if ($target.StartsWith('x86_64')) { 'x64' } else { 'x86' }
        Copy-Item -LiteralPath (Join-Path $projectPath "target\$target\release\rust-vna-demo.exe") `
            -Destination (Join-Path $OutputDirectory "RustVNADemo_$architecture.exe") -Force
    }
    foreach ($name in @('README.md', 'measure-startup.ps1', 'measure-startup.bat')) {
        Copy-Item -LiteralPath (Join-Path $projectPath $name) -Destination $OutputDirectory -Force
    }
    $metadataJson = & $cargo '+1.77.2' metadata --locked --format-version 1
    if ($LASTEXITCODE -ne 0) { throw 'Could not read third-party dependency metadata.' }
    $metadata = $metadataJson | ConvertFrom-Json
    $notices = New-Object Text.StringBuilder
    [void]$notices.AppendLine('Third-party notices for Rust VNA Demo 0.1.0')
    [void]$notices.AppendLine('Dependencies below are distributed under their MIT license option.')
    foreach ($package in ($metadata.packages | Sort-Object name)) {
        if ($package.name -eq 'rust-vna-demo') { continue }
        $packageDirectory = Split-Path -Parent $package.manifest_path
        $licensePath = @('LICENSE-MIT', 'LICENSE_MIT', 'license-mit', 'license-mit.txt') |
            ForEach-Object { Join-Path $packageDirectory $_ } |
            Where-Object { Test-Path -LiteralPath $_ } |
            Select-Object -First 1
        if (-not $licensePath) { throw "MIT notice not found for $($package.name)." }
        [void]$notices.AppendLine("`r`n----- $($package.name) $($package.version) -----")
        [void]$notices.AppendLine([IO.File]::ReadAllText($licensePath))
    }
    foreach ($rustNotice in @('LICENSE-MIT', 'COPYRIGHT')) {
        $rustNoticeUrl = "https://raw.githubusercontent.com/rust-lang/rust/1.77.2/$rustNotice"
        $response = Invoke-WebRequest -Uri $rustNoticeUrl -UseBasicParsing
        [void]$notices.AppendLine("`r`n----- Rust 1.77.2 $rustNotice -----")
        [void]$notices.AppendLine([string]$response.Content)
    }
    [IO.File]::WriteAllText((Join-Path $OutputDirectory 'THIRD_PARTY_NOTICES.txt'), $notices.ToString())
    Get-ChildItem -LiteralPath $OutputDirectory -File |
        Select-Object Name, @{Name='KiB'; Expression={ [Math]::Round($_.Length / 1KB, 1) }}
    Write-Host "Demo output: $OutputDirectory"
} finally {
    Pop-Location
}
