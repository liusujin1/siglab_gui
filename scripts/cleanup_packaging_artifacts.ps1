param([switch]$Execute)

$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..')).TrimEnd('\')
$dist = Join-Path $root 'dist'
. (Join-Path $root 'deploy/lan-update/common.ps1')
$manifestPath = Join-Path $dist 'manifest.json'
$manifest = Read-JsonFile $manifestPath
if ($manifest.product -ne 'PythonVNA Suite' -or $manifest.latest -ne '3.2.26') {
    throw 'This cleanup plan is only for release 3.2.26. No files were deleted.'
}
$manifestHash = Get-Sha256 $manifestPath
$protected = @(
    'dist/LAN_v3.2.26_delivery',
    'dist/PythonVNA_Suite_v3.2.26_LAN.7z',
    'dist/PythonVNA_Suite_v3.2.26',
    'dist/PythonVNA_Suite_v3.2.25',
    'dist/PythonVNA_Suite_v3.2.26.zip',
    'dist/PythonVNA_Suite_v3.2.26.7z',
    'dist/manifest.json',
    'dist/LATEST_SUITE_PATH.txt'
) | ForEach-Object { [IO.Path]::GetFullPath((Join-Path $root $_)) }
$packageFiles = @()
foreach ($entry in (Get-Entries $manifest)) {
    $name = [IO.Path]::GetFileName(([uri]$entry.url).AbsolutePath)
    if ($name -notmatch '^PythonVNA_(Suite|Update)_v[0-9._a-z]+\.zip$') { throw 'Unexpected manifest package name' }
    $path = Join-Path $dist $name
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { $path = Join-Path (Join-Path $dist 'updates') $name }
    if ((Get-Item -LiteralPath $path).Length -ne [long]$entry.size -or (Get-Sha256 $path) -ne $entry.sha256) {
        throw "Current release package failed validation: $path"
    }
    $packageFiles += [IO.Path]::GetFullPath($path)
}
$protected += $packageFiles
foreach ($path in $protected) {
    Assert-NoLink $path -AllowCloud
    if (-not (Test-Path -LiteralPath $path)) { throw "Required retained artifact missing: $path" }
}
$client = Join-Path $dist 'PythonVNA_Suite_v3.2.26_LAN.7z'
if ((Get-Sha256 $client) -ne '64e48e68ac9b99cd689b8d4dd9ed91e09377ffa4b0c73dfb84f347fd97566d6c') {
    throw 'The verified LAN client package has changed. Review the cleanup plan before proceeding.'
}
$criticalFiles = @($packageFiles) + @($client, $manifestPath, (Join-Path $dist 'LATEST_SUITE_PATH.txt'))
$criticalFiles += @(Get-ChildItem -LiteralPath (Join-Path $dist 'LAN_v3.2.26_delivery') -File | ForEach-Object { $_.FullName })
$hashes = @{}
foreach ($path in $criticalFiles) { $hashes[$path] = Get-Sha256 $path }

$targets = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
foreach ($item in (Get-ChildItem -LiteralPath $dist -Force)) {
    $name = $item.Name
    $remove = $name -match '^LAN_v3\.2\.(23|24|25)(\.|$)'
    if ($name -eq 'LAN_v3.2.26' -or $name -match '^LAN_v3\.2\.26_delivery\.[a-f0-9]{32}\.staging$') { $remove = $true }
    if ($item.PSIsContainer -and $name -match '^PythonVNA_Suite_v(\d+\.\d+\.\d+)$') {
        if ([version]$Matches[1] -lt [version]'3.2.25') { $remove = $true }
    }
    if (-not $item.PSIsContainer -and $name -match '^PythonVNA_Suite_v(\d+\.\d+\.\d+)\.(zip|7z)$') {
        if ([version]$Matches[1] -lt [version]'3.2.26') { $remove = $true }
    }
    if ($name -in @('compat_check','manifest.candidate-v3.2.25.json','manifest.test.json',
        'PythonVNA_diag_stderr.txt','PythonVNA_diag_stdout.txt',
        'PythonVNA_Update_Diagnostic_20260915.zip','PythonVNA_Update_Rescue_20260915.zip')) { $remove = $true }
    if ($remove) { [void]$targets.Add($item.FullName) }
}
foreach ($item in (Get-ChildItem -LiteralPath (Join-Path $dist 'updates') -Force)) {
    if ($item.Name -match '^PythonVNA_Update_v\d+\.\d+\.\d+_to_v\d+\.\d+\.\d+(\.(zip|7z))?$' -and
        $packageFiles -notcontains $item.FullName) { [void]$targets.Add($item.FullName) }
}
$buildTargets = @('build_size_test_optimized','dist_size_test_optimized',
    'build/PythonVNA','build/PythonVNA_diag','build/PythonVNA_NIProbe','build/PythonVNA_Suite',
    'build/PythonVNA_Suite_thin_experiment','build/compat_check',
    'build/audit_20260910/dist','build/audit_20260910/work','build/repair_round2/dist','build/repair_round2/work')
foreach ($relative in $buildTargets) {
    $path = [IO.Path]::GetFullPath((Join-Path $root $relative))
    if (Test-Path -LiteralPath $path) { [void]$targets.Add($path) }
}
$sessionTempTargets = @(
    (Join-Path $env:TEMP 'PythonVNA-LAN-Client-b254d42c6dd04df1934074dba2a24505'),
    (Join-Path $env:TEMP 'PythonVNA-LAN-Acceptance-01d849ad98eb4f1eb4e9a0bb4f02cb42')
) | ForEach-Object { [IO.Path]::GetFullPath($_) }
foreach ($path in $sessionTempTargets) { if (Test-Path -LiteralPath $path) { [void]$targets.Add($path) } }

function Assert-CleanupTarget([string]$Path) {
    $absolute = [IO.Path]::GetFullPath($Path).TrimEnd('\')
    $allowed = $sessionTempTargets -contains $absolute
    foreach ($parent in @($dist, (Join-Path $root 'build'))) {
        if ($absolute.StartsWith($parent.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) { $allowed = $true }
    }
    if ($absolute -in @((Join-Path $root 'build_size_test_optimized'), (Join-Path $root 'dist_size_test_optimized'))) { $allowed = $true }
    if (-not $allowed -or -not $targets.Contains($absolute)) { throw "Refusing out-of-scope target: $absolute" }
    foreach ($keep in $protected) {
        if ($absolute -ieq $keep -or $keep.StartsWith($absolute + '\', [StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing protected artifact: $absolute"
        }
    }
    Assert-NoLink $absolute -AllowCloud
}

function Assert-CleanupTree([string]$Path) {
    Assert-CleanupTarget $Path
    if (-not (Get-Item -LiteralPath $Path -Force).PSIsContainer) { return }
    $pending = [Collections.Generic.Queue[string]]::new()
    $pending.Enqueue($Path)
    while ($pending.Count) {
        foreach ($item in (Get-ChildItem -LiteralPath $pending.Dequeue() -Force)) {
            if ($item.LinkType) { throw "Linked entry inside deletion tree: $($item.FullName)" }
            if (-not $item.PSIsContainer) { continue }
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                $details = & "$env:windir/System32/fsutil.exe" reparsepoint query $item.FullName 2>&1
                if ($LASTEXITCODE -ne 0 -or ($details -join ' ') -notmatch '0x([0-9a-fA-F]{8})') {
                    throw "Cannot verify reparse directory: $($item.FullName)"
                }
                $tag = [Convert]::ToUInt32($Matches[1], 16)
                if (($tag -band [Convert]::ToUInt32('ffff0fff',16)) -ne [Convert]::ToUInt32('9000001a',16)) {
                    throw "Refusing linked directory: $($item.FullName)"
                }
            }
            $pending.Enqueue($item.FullName)
        }
    }
}

$git = (Get-Command git.exe -ErrorAction Stop).Source
$tracked = @(& $git -c core.quotepath=false -C $root ls-files -- dist build build_size_test_optimized dist_size_test_optimized)
if ($LASTEXITCODE -ne 0) { throw 'Cannot verify tracked files. No deletion allowed.' }
$trackedPaths = @($tracked | ForEach-Object { [IO.Path]::GetFullPath((Join-Path $root $_)) })
$rows = @()
foreach ($path in ($targets | Sort-Object)) {
    Assert-CleanupTarget $path
    foreach ($trackedPath in $trackedPaths) {
        if ($trackedPath -ieq $path -or $trackedPath.StartsWith($path + '\', [StringComparison]::OrdinalIgnoreCase)) {
            throw "Tracked source file inside deletion target: $trackedPath"
        }
    }
    $item = Get-Item -LiteralPath $path -Force
    if ($item.PSIsContainer) {
        $measure = Get-ChildItem -LiteralPath $path -File -Recurse -Force | Measure-Object -Property Length -Sum
        $bytes = [long]$measure.Sum
        $count = $measure.Count
    } else { $bytes = $item.Length; $count = 1 }
    $rows += [pscustomobject]@{path=$path; bytes=$bytes; files=$count}
}
$logDirectory = Join-Path $env:LOCALAPPDATA 'PythonVNA/ArtifactCleanup'
Assert-NoLink $logDirectory
[void][IO.Directory]::CreateDirectory($logDirectory)
$logPath = Join-Path $logDirectory ((Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [guid]::NewGuid().ToString('N') + '.json')
$report = [ordered]@{mode='preview'; root=$root; version=$manifest.latest; planned=$rows; retained=$protected; deleted=@(); failed=@(); integrity_errors=@()}
Write-JsonFile $logPath $report
Write-Host 'RETAIN: current LAN client, current server delivery, current release and manifest packages.'
Write-Host 'RETAIN: 3.2.25 release directory as the incremental-build baseline; source and data are not cleanup targets.'
foreach ($row in $rows) { Write-Host ('DELETE {0,10:N2} MiB  {1}' -f ($row.bytes / 1MB), $row.path) }
$total = [long]($rows | Measure-Object -Property bytes -Sum).Sum
Write-Host ('TOTAL: {0} targets; {1:N2} GiB of logical file sizes.' -f $rows.Count, ($total / 1GB))
Write-Host "Report: $logPath"
if (-not $Execute) { Write-Host 'PREVIEW ONLY. No files were deleted. Use -Execute to preview and then confirm deletion.'; return }
if (-not $rows.Count) { Write-Host 'Nothing to clean.'; return }
Write-Warning 'Deletion is permanent (not the Recycle Bin). Synology Drive may synchronize these deletions.'
Write-Host 'Close old software and all build/publish tasks before proceeding.'
if ((Read-Host 'Type DELETE exactly to delete the listed artifacts; anything else cancels') -cne 'DELETE') {
    Write-Host 'Cancelled. No files were deleted.'
    return
}
if ((Get-Sha256 $manifestPath) -ne $manifestHash) { throw 'Manifest changed during preview. No files were deleted.' }
Write-Host 'Checking all deletion trees for links before deleting any files...'
foreach ($row in $rows) { Assert-CleanupTree $row.path }
foreach ($path in $criticalFiles) {
    if ((Get-Sha256 $path) -ne $hashes[$path]) { throw "Protected artifact changed during preview: $path" }
}
$report.mode = 'execute'
foreach ($row in $rows) {
    try {
        Assert-CleanupTarget $row.path
        Remove-Item -LiteralPath $row.path -Recurse -Force -ErrorAction Stop
        $report.deleted += $row
        Write-Host "REMOVED: $($row.path)"
    } catch {
        $report.failed += [pscustomobject]@{path=$row.path; error=$_.Exception.Message}
        Write-Warning "FAILED: $($row.path) : $_"
    }
    Write-JsonFile $logPath $report
}
foreach ($path in $criticalFiles) {
    try { if ((Get-Sha256 $path) -ne $hashes[$path]) { throw 'Hash mismatch' } }
    catch { $report.integrity_errors += [pscustomobject]@{path=$path; error=$_.Exception.Message} }
}
Write-JsonFile $logPath $report
Write-Host "FINISHED: removed=$(@($report.deleted).Count); failed=$(@($report.failed).Count); protected-artifact-errors=$(@($report.integrity_errors).Count)"
Write-Host "Report: $logPath"
if (@($report.failed).Count -or @($report.integrity_errors).Count) { exit 1 }
