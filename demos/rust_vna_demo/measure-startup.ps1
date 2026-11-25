param([string]$ExeName = '')

$ErrorActionPreference = 'Stop'
$scriptDirectory = Split-Path -Parent $MyInvocation.MyCommand.Path
if (-not $ExeName) {
    if ($env:PROCESSOR_ARCHITECTURE -eq 'x86' -and -not $env:PROCESSOR_ARCHITEW6432) {
        $ExeName = 'RustVNADemo_x86.exe'
    } else {
        $ExeName = 'RustVNADemo_x64.exe'
    }
}
$executablePath = Join-Path $scriptDirectory $ExeName
if (-not (Test-Path -LiteralPath $executablePath)) {
    throw "Executable not found: $executablePath"
}
$reportDirectory = Join-Path $env:TEMP 'RustVNADemo'
if (-not (Test-Path -LiteralPath $reportDirectory)) {
    New-Item -ItemType Directory -Path $reportDirectory -Force | Out-Null
}
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss-fff'
$applicationReport = Join-Path $reportDirectory "application-$stamp.txt"
$timingReport = Join-Path $reportDirectory "startup-$stamp.txt"
$arguments = '--report="' + $applicationReport + '"'
$timer = [Diagnostics.Stopwatch]::StartNew()
$process = Start-Process -FilePath $executablePath -ArgumentList $arguments `
    -WorkingDirectory $scriptDirectory -PassThru
$ready = $false
while ($timer.Elapsed.TotalSeconds -lt 180) {
    $process.Refresh()
    if ($process.HasExited) {
        throw "Demo exited before displaying a ready window. Exit code: $($process.ExitCode)"
    }
    if ($process.MainWindowHandle -ne [IntPtr]::Zero -and $process.MainWindowTitle -like '*| Ready |*') {
        $ready = $true
        break
    }
    Start-Sleep -Milliseconds 20
}
$timer.Stop()
if (-not $ready) { throw 'Window did not become ready within 180 seconds.' }
$message = @"
Rust VNA Demo external startup measurement
Executable: $executablePath
Windows version: $([Environment]::OSVersion.VersionString)
Launch to first ready window: $([Math]::Round($timer.Elapsed.TotalMilliseconds, 1)) ms
Polling interval: 20 ms (measurement is approximate).
This includes Start-Process, executable loading and startup.
This does not guarantee that the SMB or operating-system cache was cold.
Application report: $applicationReport
"@
[IO.File]::WriteAllText($timingReport, $message)
Write-Host ''
Write-Host $message
Write-Host ''
Write-Host "Timing report: $timingReport"
Write-Host 'Close the demo normally to save final frame and DSP statistics.'
