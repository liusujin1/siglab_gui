param([Parameter(Mandatory=$true)][string]$PreviewDirectory)

$ErrorActionPreference = 'Stop'
$PreviewDirectory = [IO.Path]::GetFullPath($PreviewDirectory)
$testExe = Join-Path $PreviewDirectory 'PythonVNATest.exe'
$analysisExe = Join-Path $PreviewDirectory 'VIanalysis.exe'
$workspace = Join-Path $env:TEMP ('PythonVNA-native-smoke-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $workspace | Out-Null

function Invoke-Preview([string]$Executable, [string]$Arguments) {
    $process = Start-Process -FilePath $Executable -ArgumentList $Arguments -WindowStyle Hidden -PassThru
    if (-not $process.WaitForExit(20000)) {
        Stop-Process -Id $process.Id -ErrorAction SilentlyContinue
        throw "Preview process timed out: $Executable"
    }
    if ($process.ExitCode -ne 0) { throw "Preview failed ($($process.ExitCode)): $Executable" }
}

$sample = Join-Path $workspace 'raw snapshot.csv'
Invoke-Preview $testExe ('--export-sample="' + $sample + '"')
if (-not (Test-Path -LiteralPath $sample)) { throw 'Sample export did not create a file.' }
foreach ($size in @('960x600', '1366x768')) {
    $report = Join-Path $workspace "capture-$size.json"
    Invoke-Preview $testExe ('--smoke-ms=1300 --size=' + $size + ' --report="' + $report + '"')
    $capture = Get-Content -LiteralPath $report -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($capture.error -or $capture.average_count -lt 2 -or $capture.acquisition_active) {
        throw "Acquisition smoke failed: $report"
    }
    $report = Join-Path $workspace "analysis-$size.json"
    Invoke-Preview $analysisExe ('--smoke-ms=1300 --size=' + $size + ' --open="' + $sample + '" --report="' + $report + '"')
    $analysis = Get-Content -LiteralPath $report -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($analysis.error -or $analysis.average_count -ne 1 -or $analysis.status -notlike '*raw snapshot.csv*') {
        throw "Analysis import smoke failed: $report"
    }
}
$processes = @(Get-CimInstance Win32_Process | Where-Object {
    $_.ExecutablePath -and
    ($_.ExecutablePath -ieq $testExe -or $_.ExecutablePath -ieq $analysisExe) -and
    $_.CommandLine -like '*--acquisition-host*'
})
if ($processes.Count) { throw 'Acquisition host remained running after the smoke test.' }
Write-Host "Native preview background smoke passed (no visual acceptance). Reports: $workspace"
