param(
    [ValidateSet('PythonVNATest', 'VIanalysis')][string]$Product = 'PythonVNATest',
    [ValidateRange(1, 100)][int]$Runs = 5
)
$ErrorActionPreference = 'Stop'
$executable = Join-Path $PSScriptRoot "$Product.exe"
$reports = Join-Path $env:TEMP 'PythonVNA-native'
New-Item -ItemType Directory -Path $reports -Force | Out-Null
$timings = @()
foreach ($run in 1..$Runs) {
    $report = Join-Path $reports ("startup-" + [guid]::NewGuid().ToString('N') + '.json')
    $arguments = '--smoke-ms=900 --report="' + $report + '"'
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $process = Start-Process -FilePath $executable -ArgumentList $arguments -WorkingDirectory $PSScriptRoot -PassThru
    $ready = $false
    while ($clock.Elapsed.TotalSeconds -lt 60) {
        if (Test-Path -LiteralPath $report) {
            try {
                $application = Get-Content -LiteralPath $report -Raw -Encoding UTF8 | ConvertFrom-Json
                if ($null -ne $application.first_paint_after_entry_ms) { $ready = $true; break }
            } catch {
                # A report can be observed before its initial write finishes.
            }
        }
        if ($process.HasExited) { break }
        Start-Sleep -Milliseconds 10
    }
    $clock.Stop()
    if (-not $ready) {
        if (-not $process.HasExited) { Stop-Process -Id $process.Id }
        throw "No first-paint report for run $run."
    }
    $timings += $clock.Elapsed.TotalMilliseconds
    if (-not $process.WaitForExit(10000)) {
        Stop-Process -Id $process.Id
        throw 'Native preview failed to close after smoke test.'
    }
    if ($process.ExitCode -ne 0) { throw "Native preview exit code: $($process.ExitCode)" }
    Write-Host ("Run {0}: {1:N1} ms" -f $run, $timings[-1])
}
$sorted = @($timings | Sort-Object)
$p95 = $sorted[[Math]::Ceiling($sorted.Count * .95) - 1]
$summary = [ordered]@{
    executable = $executable; windows = [Environment]::OSVersion.VersionString
    launch_to_report_ms = $timings; p95_ms = $p95
    note = 'Approximate external timing; 10ms polling and report writing included. OS/SMB cache is not controlled.'
}
$summaryPath = Join-Path $reports ("timings-$Product-" + (Get-Date -Format 'yyyyMMdd-HHmmss') + '.json')
$summary | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $summaryPath -Encoding UTF8
Write-Host ("P95: {0:N1} ms; runs: {1}" -f $p95, $Runs)
Write-Host "Report: $summaryPath"
