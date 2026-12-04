param(
    [Parameter(Mandatory=$true)][string]$PreviewDirectory,
    [string]$CheckerPath = '',
    [string]$ReportRoot = '',
    [string]$ExamplesDirectory = '',
    [string]$ExpectedUpdateManifestUrl = '',
    [string]$ExpectedProductVersion = '',
    [switch]$SkipWindowSmoke, [switch]$ChannelOnly
)
$ErrorActionPreference = 'Stop'

function Assert-AnalysisPlotGeometry($Result) {
    $plots = @($Result.plots) + @($Result.third_plot)
    if ($plots.Count -ne 3) { throw 'Expected three VIanalysis plot panels.' }
    foreach ($property in @('plot_rect', 'data_rect')) {
        $reference = $plots[0].$property
        $previousBottom = 0.0
        foreach ($plot in $plots) {
            $rect = $plot.$property
            if ($rect.Count -ne 4 -or $rect[2] -le $rect[0] -or $rect[3] -le $rect[1] -or
                $rect[1] -lt $previousBottom -or
                [Math]::Abs($rect[0] - $reference[0]) -gt 1.0 -or
                [Math]::Abs($rect[2] - $reference[2]) -gt 1.0 -or
                [Math]::Abs(($rect[3] - $rect[1]) - ($reference[3] - $reference[1])) -gt 1.0) {
                $geometry = $plots | ForEach-Object { '[' + ($_.${property} -join ',') + ']' }
                throw "VIanalysis $property is not aligned: $($geometry -join ' ')"
            }
            $previousBottom = $rect[3]
        }
    }
}

$PreviewDirectory = (Resolve-Path -LiteralPath $PreviewDirectory).Path
$nativeRoot = Split-Path -Parent $PSScriptRoot
$repository = Split-Path -Parent $nativeRoot
if (-not $ReportRoot) { $ReportRoot = Join-Path $nativeRoot 'target\preview-verification' }
$reportDirectory = Join-Path $ReportRoot ([Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $reportDirectory -Force | Out-Null
$checker = if ($CheckerPath) { (Resolve-Path -LiteralPath $CheckerPath).Path } else { Join-Path $PreviewDirectory 'vna-native-check.exe' }
. (Join-Path $PSScriptRoot 'read-pe.ps1')
$systemDlls = @('advapi32.dll','bcrypt.dll','comdlg32.dll','comctl32.dll','crypt32.dll','dwmapi.dll',
    'gdi32.dll','imm32.dll','kernel32.dll','ntdll.dll','ole32.dll','oleaut32.dll',
    'opengl32.dll','rpcrt4.dll','secur32.dll','shell32.dll','shlwapi.dll','user32.dll','userenv.dll',
    'uxtheme.dll','version.dll','ws2_32.dll')
foreach ($file in @('VNATest.exe','VIanalysis.exe','VNAUpdater.exe','vna_app.dll')) {
    $pe = Get-NativePeInfo (Join-Path $PreviewDirectory $file)
    if ($pe.Machine -ne 0x8664 -or $pe.OsMajor -gt 6 -or
        ($pe.OsMajor -eq 6 -and $pe.OsMinor -gt 1) -or $pe.SubsystemMajor -gt 6 -or
        ($pe.SubsystemMajor -eq 6 -and $pe.SubsystemMinor -gt 1)) {
        throw "Unexpected target machine or minimum Windows version in $file"
    }
    $external = @($pe.Imports | Where-Object { $_ -notin $systemDlls })
    if ($external.Count -ne 0) { throw "$file has unbundled runtime dependencies: $($external -join ', ')" }
}
foreach ($required in @('VNATest.exe', 'VIanalysis.exe', 'VNAUpdater.exe', 'vna_app.dll')) {
    if (-not (Test-Path -LiteralPath (Join-Path $PreviewDirectory $required))) {
        throw "Missing preview dependency: $required"
    }
}
function Test-PreviewWindows([string]$numberedVna) {
    foreach ($product in @('VNATest', 'VIanalysis')) {
        $executable = Join-Path $PreviewDirectory "$product.exe"
        if ($ExpectedProductVersion) {
            $versionInfo = [Diagnostics.FileVersionInfo]::GetVersionInfo($executable)
            if ($versionInfo.ProductVersion -cne $ExpectedProductVersion -or
                $versionInfo.FileVersion -cne $ExpectedProductVersion) {
                throw "$product has an unexpected executable version: $($versionInfo.ProductVersion)"
            }
        }
        if ($SkipWindowSmoke) { continue }
        foreach ($size in @('960x600', '1366x768')) {
            $report = Join-Path $reportDirectory "$product-$size.json"
            $arguments = "--smoke-ms 1800 --size $size --report `"$report`" --no-dialog"
            if ($product -eq 'VIanalysis') { $arguments += " --open `"$numberedVna`"" }
            $process = Start-Process -FilePath $executable -ArgumentList $arguments -WindowStyle Hidden -PassThru
            if (-not $process.WaitForExit(15000)) {
                Stop-Process -Id $process.Id -ErrorAction SilentlyContinue
                throw "$product failed to exit after closing its smoke window."
            }
            if ($process.ExitCode -ne 0) { throw "$product smoke exited with $($process.ExitCode)." }
            $result = Get-Content -LiteralPath $report -Raw -Encoding UTF8 | ConvertFrom-Json
            if ($result.frontend -ne 'egui' -or $result.error -or $result.frames_painted -lt 1 -or $result.samples_received -lt 1) {
                throw "$product did not load valid data: $($result | ConvertTo-Json -Compress)"
            }
            if ($ExpectedProductVersion -and $result.native_version -cne $ExpectedProductVersion) {
                throw "$product loaded a runtime with an unexpected version: $($result.native_version)"
            }
            if ($ExpectedUpdateManifestUrl -and $result.built_in_update_manifest -cne $ExpectedUpdateManifestUrl) {
                throw "$product loaded an unexpected built-in update manifest: $($result.built_in_update_manifest)"
            }
            if (-not $result.main_layout_fits) {
                throw "$product controls or plots did not fit the actual window: $($result | ConvertTo-Json -Compress)"
            }
            if ($product -eq 'VNATest' -and $result.average_count -ne 3) {
                throw 'Simulated averaging did not reach its configured target.'
            }
            if ($product -eq 'VNATest' -and ($result.acquisition_quality.backend -ne 'simulated' -or
                $result.acquisition_quality.channels.ai0.samples -ne $result.samples_received -or
                $result.acquisition_quality.bytes_read -ne (4 * 8 * $result.samples_received))) {
                throw 'Simulated acquisition quality did not account for the received raw samples.'
            }
            if ($product -eq 'VIanalysis') {
                $drawnPlots = @((@($result.plots) + @($result.third_plot)) | Where-Object {
                    $_.series_points | Where-Object { $_ -gt 0 }
                })
                if ($result.workspace_curve_count -lt 1 -or $result.top_trace -ne 'time' -or
                    $result.bottom_trace -ne 'psd' -or $result.third_trace -ne 'frf' -or
                    @($result.plots).Count -ne 2 -or -not $result.third_plot -or $drawnPlots.Count -gt 0) {
                    throw 'The historical VNA should load with Time, PSD and Trans ready for channel selection.'
                }
                Assert-AnalysisPlotGeometry $result
            }
            if ($product -eq 'VIanalysis' -and ($result.readme_number -cne '006' -or -not $result.readme_matched)) {
                throw "Analysis did not bind the numbered readme to the imported dataset: $($result | ConvertTo-Json -Compress)"
            }
            Write-Host "$product $size smoke passed at $($result.dpi) DPI, client $($result.client_size_dip -join 'x') DIP, first paint $($result.first_paint_after_entry_ms) ms"
        }
    }
}

$previousBridge = $env:VNA_FORMATS_DLL
try {
    Remove-Item Env:VNA_FORMATS_DLL -ErrorAction SilentlyContinue
    if ($ChannelOnly) {
        $numberedVna = Join-Path $reportDirectory 'Measurement006.vna'
        Copy-Item -LiteralPath (Join-Path $repository 'dsa\vna\sample.vna') -Destination $numberedVna
        [IO.File]::WriteAllText((Join-Path $reportDirectory 'readme.txt'), "006: sample condition`n", [Text.UTF8Encoding]::new($false))
        Test-PreviewWindows $numberedVna
        Write-Host "Channel verification passed: $reportDirectory"
        return
    }
    & $checker --self-check --output (Join-Path $reportDirectory 'self-check.json') --no-dialog
    if ($LASTEXITCODE -ne 0) { throw 'Native self-check failed.' }
    $defaultReport = Join-Path $reportDirectory 'legacy-acquisition-default.json'
    & $checker --inspect-legacy-acquisition (Join-Path $repository 'dsa\vna\default.vna') --output $defaultReport --no-dialog
    if ($LASTEXITCODE -ne 0) { throw 'Legacy acquisition configuration import failed.' }
    $legacyDefault = Get-Content -LiteralPath $defaultReport -Raw -Encoding UTF8 | ConvertFrom-Json
    $legacyAcquisition = $legacyDefault.settings.session.acquisition
    if ($legacyAcquisition.sample_rate -ne 2560 -or $legacyAcquisition.frame_size -ne 4096 -or
        $legacyAcquisition.averaging.count -ne 3 -or $legacyAcquisition.trigger.source -cne 'ai0' -or
        $legacyAcquisition.trigger.pretrigger_samples -ne -5 -or
        $legacyDefault.settings.display.top -cne 'time' -or $legacyDefault.settings.display.bottom -cne 'frf') {
        throw 'Packaged legacy configuration values differ from the reference capture.'
    }
    $sourceFile = Join-Path $repository 'dsa\vna\sample.vna'
    $originalJson = Join-Path $reportDirectory 'original.json'
    & $checker --dump-dataset $sourceFile --output $originalJson --no-dialog
    if ($LASTEXITCODE -ne 0) { throw 'Historical VNA read failed.' }
    $original = Get-Content -LiteralPath $originalJson -Raw -Encoding UTF8 | ConvertFrom-Json
    foreach ($extension in @('mat','npz','csv')) {
        $converted = Join-Path $reportDirectory "roundtrip.$extension"
        $restoredJson = Join-Path $reportDirectory "$extension.json"
        & $checker --convert $sourceFile --output $converted --no-dialog
        if ($LASTEXITCODE -ne 0) { throw "$extension export failed." }
        & $checker --dump-dataset $converted --output $restoredJson --no-dialog
        if ($LASTEXITCODE -ne 0) { throw "$extension import failed." }
        $restored = Get-Content -LiteralPath $restoredJson -Raw -Encoding UTF8 | ConvertFrom-Json
        if ([Math]::Abs($original.sample_rate - $restored.sample_rate) -gt 1e-6 -or
            ($original.channel_names -join '|') -cne ($restored.channel_names -join '|') -or
            $original.values.Count -ne $restored.values.Count) { throw "$extension data shape changed." }
        for ($channel=0; $channel -lt $original.values.Count; $channel++) {
            $expected = $original.values[$channel]
            $actual = $restored.values[$channel]
            if ($expected.Count -ne $actual.Count) { throw "$extension sample count changed." }
            for ($sample=0; $sample -lt $expected.Count; $sample++) {
                if ([Math]::Abs($expected[$sample]-$actual[$sample]) -gt (1e-10+1e-6*[Math]::Abs($expected[$sample]))) {
                    throw "$extension raw samples changed at channel $channel sample $sample."
                }
            }
        }
    }
    # An independently encoded portable project exercises the shipped loader,
    # including multiple embedded datasets without their original source files.
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    Add-Type -AssemblyName System.IO.Compression
    $channels = @()
    for ($index=0; $index -lt $original.channel_names.Count; $index++) {
        $channels += [ordered]@{
            name=$original.channel_names[$index]; physical_name="ai$index"; enabled=$true
            engineering_unit=$original.units[$index]
        }
    }
    $session = [ordered]@{
        title='Preview project'; ai_channels=$channels
        acquisition=[ordered]@{ sample_rate=$original.sample_rate
            frame_size=[Math]::Min(4096,$original.values[0].Count); reference_channel=$original.channel_names[0] }
    }
    $sessionPath = Join-Path $reportDirectory 'vna-session.json'
    $framePath = Join-Path $reportDirectory 'vna-frame.json'
    $outputVna = Join-Path $reportDirectory 'roundtrip.vna'
    $reopenedVna = Join-Path $reportDirectory 'vna.json'
    $frame = [ordered]@{ sample_rate=$original.sample_rate; channel_names=$original.channel_names
        volts=$original.values; frame_index=0; start_unix_ns=0; metadata=@{} }
    $utf8 = New-Object Text.UTF8Encoding($false)
    [IO.File]::WriteAllText($sessionPath, ($session | ConvertTo-Json -Depth 10 -Compress), $utf8)
    [IO.File]::WriteAllText($framePath, ($frame | ConvertTo-Json -Depth 10 -Compress), $utf8)
    & $checker --write-legacy-vna $framePath --session $sessionPath --output $outputVna --no-dialog
    if ($LASTEXITCODE -ne 0) { throw 'VNA export with the shipped MAT bridge failed.' }
    & $checker --inspect-legacy-vna $outputVna --output $reopenedVna --no-dialog
    if ($LASTEXITCODE -ne 0) { throw 'Written VNA did not reopen.' }
    $document = Get-Content -LiteralPath $reopenedVna -Raw -Encoding UTF8 | ConvertFrom-Json
    if (($document.dataset.channel_names -join '|') -cne ($original.channel_names -join '|') -or
        $document.dataset.values[0].Count -ne $original.values[0].Count -or
        @($document.curves | Where-Object { $_.trace -eq 'frf' }).Count -lt 1) {
        throw 'Written VNA lost its raw data or complex transfer curves.'
    }
    $storedFrf = @($document.curves | Where-Object { $_.trace -eq 'frf' })
    foreach ($curve in $storedFrf) {
        $meta = $curve.provenance.metadata
        $response = [int]$meta.vna_channel_number
        $reference = [int]$meta.vna_reference_number
        if ($response -lt 1 -or $reference -lt 1 -or
            $meta.vna_channel -cne $original.channel_names[$response - 1] -or
            $meta.vna_reference -cne $original.channel_names[$reference - 1] -or
            "$($meta.vna_response_unit)/$($meta.vna_reference_unit)" -cne $curve.unit) {
            throw 'Stored VNA FRF lost original channel numbers or separate transfer units.'
        }
    }
    $outputHdf = Join-Path $reportDirectory 'roundtrip.h5'
    $reopenedHdf = Join-Path $reportDirectory 'hdf5.json'
    & $checker --write-hdf5 $framePath --session $sessionPath --output $outputHdf --no-dialog
    if ($LASTEXITCODE -ne 0) { throw 'HDF5 export with the shipped format bridge failed.' }
    & $checker --inspect-hdf5 $outputHdf --output $reopenedHdf --no-dialog
    if ($LASTEXITCODE -ne 0) { throw 'Written HDF5 did not reopen.' }
    $document = Get-Content -LiteralPath $reopenedHdf -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($document.dataset.sample_rate -ne $original.sample_rate -or
        ($document.dataset.channel_names -join '|') -cne ($original.channel_names -join '|') -or
        $document.dataset.values[0].Count -ne $original.values[0].Count -or
        @($document.curves | Where-Object { $_.trace -eq 'frf' }).Count -lt 1) {
        throw 'Written HDF5 lost its original timing, channels or complex transfer curves.'
    }
    $channels[1].label = '响应通道'
    $document = [ordered]@{
        format='pythonvna-native-project'; version=1; title='Preview project'; session=$session
        notes='Portable project verification'; active_dataset=2; imported=$null
        datasets=@(
            [ordered]@{ id=1; source='missing-first.vna'; dataset=$original; options=@{}
                session=$session; notes='First dataset'; imported=$null; attached_lower=@() }
            [ordered]@{ id=2; source='missing-second.vna'; dataset=$original; options=@{}
                session=$session; notes='Second dataset'; imported=$null; attached_lower=@() }
        )
        workspace=[ordered]@{ format='pythonvna-native-workspace'; version=1; title='Workspace'
            next_id=1; curves=@(); log_sources=@{} }
        workspace_upper=@(); workspace_lower=@(); log_upper=$null; log_lower=$null; mimo_model=$null
        display=[ordered]@{ top='xy'; bottom='time'; value_mode='db'; dark=$true; integration_index=2
            link_x_axes=$true; hold_plots=$true
            visible_channels=@($original.channel_names[1])
            overlays=[ordered]@{ enabled=$true; slots=@(
                ,@([ordered]@{trace='xy';mode='db';name='Recorded XY';color=1;x=@(3,1,3);y=@(-2,0,2)
                    xy_axis=@($original.channel_names[0], 'real')})
                ,@([ordered]@{trace='time';mode='db';name='Recorded time';color=0;x=@(0,0.5,1);y=@(0,2,0)})
            )}
            vc_levels=@('B','C')
            views=@(
                [ordered]@{ x=@(-2,3); y=@(-100,-20); cursor=1; tracking=$false; log_axes=@($false,$false)
                    xy_channel=$original.channel_names[0]
                    appearance=@{show_grid=$false;show_axis_labels=$false;legend_size='small'}
                    vc_levels=@()
                    curve_styles=[ordered]@{ 'Recorded XY'=[ordered]@{palette_index=4; width=3; pattern='dot'} }
                    annotations=@([ordered]@{ name='Project marker'; x=400; y=-50 }) }
                @{
                    interpolation=@{time_points=@{count=101;duration_s=0.1}}
                    held_curves=@(@{trace='time';mode='db';name='Previous time';color=0;x=@(0,0.125,0.25);y=@(0,1,2)})
                }
            )
        }
    }
    $projectPath = Join-Path $reportDirectory 'portable.vnaproject'
    $projectArchive = [IO.Compression.ZipFile]::Open($projectPath,[IO.Compression.ZipArchiveMode]::Create)
    try {
        $entry = $projectArchive.CreateEntry('project.json',[IO.Compression.CompressionLevel]::Optimal)
        $writer = New-Object IO.StreamWriter($entry.Open(),(New-Object Text.UTF8Encoding($false)))
        try { $writer.Write(($document | ConvertTo-Json -Depth 30 -Compress)) } finally { $writer.Dispose() }
    } finally { $projectArchive.Dispose() }
    $projectReport = Join-Path $reportDirectory 'project-inspect.json'
    & $checker --inspect-project $projectPath --output $projectReport --no-dialog
    if ($LASTEXITCODE -ne 0) { throw 'Portable project validation failed.' }
    $projectInfo = Get-Content -LiteralPath $projectReport -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($projectInfo.datasets -ne 2 -or $projectInfo.active_dataset -ne 2) {
        throw 'Portable project dataset selection changed.'
    }
    $numberedVna = Join-Path $reportDirectory 'Measurement006.vna'
    Copy-Item -LiteralPath $sourceFile -Destination $numberedVna
    [IO.File]::WriteAllText((Join-Path $reportDirectory 'readme.txt'), "004: other`n006,007: sample condition`n", $utf8)
    # Clear override before launching shipped GUI apps so they resolve sibling vna_formats.dll naturally.
    Remove-Item Env:VNA_FORMATS_DLL -ErrorAction SilentlyContinue
    Test-PreviewWindows $numberedVna
    if (-not $SkipWindowSmoke) {
        $report = Join-Path $reportDirectory 'VIanalysis-project.json'
        $arguments = "--open `"$projectPath`" --smoke-ms 1800 --size 960x600 --report `"$report`" --no-dialog"
        $process = Start-Process -FilePath (Join-Path $PreviewDirectory 'VIanalysis.exe') -ArgumentList $arguments -PassThru
        if (-not $process.WaitForExit(15000)) {
            Stop-Process -Id $process.Id -ErrorAction SilentlyContinue
            throw 'Portable project window did not exit.'
        }
        if ($process.ExitCode -ne 0) { throw "Portable project window exited with $($process.ExitCode)." }
        $result = Get-Content -LiteralPath $report -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($result.frontend -ne 'egui' -or $result.error -or $result.dataset_count -ne 2 -or $result.active_dataset -ne 2 -or
            $result.samples_received -ne $original.values[0].Count -or $result.frames_painted -lt 1) {
            throw 'Portable project window did not restore embedded datasets.'
        }
        if ($result.top_trace -ne 'xy' -or $result.bottom_trace -ne 'time' -or -not $result.link_x_axes -or -not $result.hold_plots) {
            throw 'egui project window did not restore saved trace, axis link and hold settings.'
        }
        $topPlot, $bottomPlot = $result.plots
        if ($topPlot.appearance.show_grid -ne $false -or $topPlot.appearance.show_axis_labels -ne $false -or
            $topPlot.appearance.legend_size -ne 'small' -or -not $bottomPlot.appearance.show_grid -or
            -not $bottomPlot.appearance.show_axis_labels -or $bottomPlot.appearance.legend_size -ne 'auto') {
            throw 'egui project window did not restore independent plot appearance and legacy defaults.'
        }
        Assert-AnalysisPlotGeometry $result
        if (($result.visible_channels -join '|') -cne $original.channel_names[1] -or
            $topPlot.value_mode -cne 'db' -or $bottomPlot.value_mode -cne 'db' -or
            $topPlot.x_channel -cne $original.channel_names[0] -or
            $topPlot.tracking -ne $false -or $topPlot.cursor -ne 1 -or
            $bottomPlot.tracking -ne $false -or $result.third_plot.tracking -ne $false -or
            $topPlot.curve_styles -ne 1 -or $topPlot.annotation_count -ne 1 -or
            ($topPlot.log_axes -join ',') -ne 'False,False' -or
            @($topPlot.series_points).Count -ne 1 -or $topPlot.series_points[0] -ne $original.values[0].Count -or
            ($bottomPlot.series_points -join ',') -cne '3,101' -or $bottomPlot.held_curves -ne 1 -or
            ($bottomPlot.series_labels -join '|') -cne 'Previous time|响应通道 [Gs]' -or
            $bottomPlot.interpolation.time_points.count -ne 101 -or
            $topPlot.integration -ne 2 -or @($topPlot.vc).Count -ne 0 -or ($bottomPlot.vc -join ',') -ne 'B,C' -or
            $topPlot.overlays -ne 1 -or $bottomPlot.overlays -ne 1 -or
            $topPlot.visible_overlays -ne 1 -or $bottomPlot.visible_overlays -ne 1) {
            throw "egui project window did not restore both plot views: $($result | ConvertTo-Json -Depth 8 -Compress)"
        }
        $hiddenProject = Join-Path $reportDirectory 'all-channels-hidden.vnaproject'
        $document.display.visible_channels = @()
        $document.display.all_channels_hidden = $true
        $document.display.views[1].held_curves = @()
        $hiddenArchive = [IO.Compression.ZipFile]::Open($hiddenProject, [IO.Compression.ZipArchiveMode]::Create)
        try {
            $entry = $hiddenArchive.CreateEntry('project.json')
            $writer = New-Object IO.StreamWriter($entry.Open(), $utf8)
            try { $writer.Write(($document | ConvertTo-Json -Depth 30 -Compress)) } finally { $writer.Dispose() }
        } finally { $hiddenArchive.Dispose() }
        $report = Join-Path $reportDirectory 'VIanalysis-hidden-channels.json'
        $arguments = "--open `"$hiddenProject`" --smoke-ms 1800 --size 960x600 --report `"$report`" --no-dialog"
        $process = Start-Process -FilePath (Join-Path $PreviewDirectory 'VIanalysis.exe') -ArgumentList $arguments -PassThru -WindowStyle Hidden
        if (-not $process.WaitForExit(15000)) {
            Stop-Process -Id $process.Id -ErrorAction SilentlyContinue
            throw 'Hidden-channel project window did not exit.'
        }
        if ($process.ExitCode -ne 0) { throw "Hidden-channel project window exited with $($process.ExitCode)." }
        $result = Get-Content -LiteralPath $report -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($result.frontend -ne 'egui' -or $result.error -or $result.dataset_count -ne 2 -or
            @($result.visible_channels).Count -ne 0 -or @($result.plots[0].series_points).Count -ne 0 -or
            @($result.plots[1].series_points).Count -ne 0) {
            throw "egui project window did not restore an explicitly empty channel selection: $($result | ConvertTo-Json -Depth 8 -Compress)"
        }
        $frequencyTable = Join-Path $reportDirectory 'frequency-only.csv'
        [IO.File]::WriteAllText($frequencyTable, "# plot_kind=psd`nfrequency_hz,PSD[V^2/Hz]`n1,2`n2,`n3,4`n", $utf8)
        $report = Join-Path $reportDirectory 'VIanalysis-frequency-table.json'
        $arguments = "--open `"$frequencyTable`" --smoke-ms 1800 --size 960x600 --report `"$report`" --no-dialog"
        $process = Start-Process -FilePath (Join-Path $PreviewDirectory 'VIanalysis.exe') -ArgumentList $arguments -PassThru -WindowStyle Hidden
        if (-not $process.WaitForExit(15000)) {
            Stop-Process -Id $process.Id -ErrorAction SilentlyContinue
            throw 'Frequency table window did not exit.'
        }
        if ($process.ExitCode -ne 0) { throw "Frequency table window exited with $($process.ExitCode)." }
        $result = Get-Content -LiteralPath $report -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($result.frontend -ne 'egui' -or $result.error -or $result.dataset_count -ne 0 -or
            $result.table_count -ne 1 -or $null -eq $result.active_table -or
            $result.bottom_trace -ne 'psd' -or $result.plots[1].series_points[0] -ne 3) {
            throw "egui frequency table window did not open and plot the raw source: $($result | ConvertTo-Json -Depth 8 -Compress)"
        }
        $report = Join-Path $reportDirectory 'VIanalysis-win32-reference-project.json'
        $arguments = "--analysis-ui --open `"$projectPath`" --smoke-ms 1800 --size 960x600 --report `"$report`" --no-dialog"
        $process = Start-Process -FilePath $checker -ArgumentList $arguments -PassThru -WindowStyle Hidden
        if (-not $process.WaitForExit(15000)) {
            Stop-Process -Id $process.Id -ErrorAction SilentlyContinue
            throw 'Win32 reference project window did not exit.'
        }
        if ($process.ExitCode -ne 0) { throw "Win32 reference project window exited with $($process.ExitCode)." }
        $result = Get-Content -LiteralPath $report -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($result.top_trace -ne 'xy' -or $result.bottom_trace -ne 'time' -or
            $result.display_mode -ne 'db' -or @($result.visible_channels | Where-Object { $_ }).Count -ne 1 -or
            -not $result.visible_channels[1] -or ($result.top_log_axes -join ',') -ne 'False,False' -or
            ($result.bottom_log_axes -join ',') -ne 'False,False' -or $result.top_curve_styles -ne 1) {
            throw 'Portable project window did not restore plot/channel selection.'
        }
        if ($result.top_xy_channel -cne $original.channel_names[0] -or $result.top_xy_x_mode -ne 'real' -or
            $result.top_xy_points -ne $original.values[0].Count) {
            throw 'Portable project window did not render restored XY channel pairs.'
        }
        if (-not $result.overlay_enabled -or $result.overlays[0] -ne 1 -or $result.overlays[1] -ne 1 -or
            $result.visible_overlays[0] -ne 1 -or $result.visible_overlays[1] -ne 1 -or
            ($result.vc_levels -join ',') -ne 'B,C' -or $result.integration_index -ne 2) {
            throw 'Portable project window did not restore overlays and VC reference selection.'
        }
        $report = Join-Path $reportDirectory 'VNATest-replay.json'
        $examplesRoot = if ($ExamplesDirectory) { $ExamplesDirectory } else { Join-Path $PreviewDirectory 'examples' }
        $session = Join-Path $examplesRoot 'hammer-session.json'
        $source = Join-Path $examplesRoot 'hammer-replay.npz'
        $arguments = "--offline-session `"$session`" --replay-file `"$source`" --smoke-ms 5500 --size 960x600 --report `"$report`" --no-dialog"
        $process = Start-Process -FilePath (Join-Path $PreviewDirectory 'VNATest.exe') -ArgumentList $arguments -PassThru
        if (-not $process.WaitForExit(15000)) {
            Stop-Process -Id $process.Id -ErrorAction SilentlyContinue
            throw 'Native impact replay window did not exit.'
        }
        if ($process.ExitCode -ne 0) { throw "Native impact replay exited with $($process.ExitCode)." }
        $result = Get-Content -LiteralPath $report -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($result.frontend -ne 'egui' -or $result.error -or $result.average_count -ne 3 -or
            $null -eq $result.last_frame_end_sample -or $result.samples_received -lt $result.last_frame_end_sample -or
            $result.samples_received -gt 4608 -or
            $result.impact.attempted -ne 5 -or $result.impact.accepted -ne 3 -or -not $result.impact.complete -or
            $result.first_hit.full_scale_v -ne 1.25 -or $result.first_hit.trigger_level_v -ne 0.35 -or
            $result.first_hit.hardware_reconfigured) {
            throw 'Native impact replay did not preserve triggered/accepted counts and software range.'
        }
        if ($result.acquisition_quality.backend -ne 'replay' -or
            $result.acquisition_quality.channels.ai0.samples -ne $result.samples_received) {
            throw 'Replay quality report did not count the raw samples delivered before stopping.'
        }
    }
    Write-Host "Preview verification passed: $reportDirectory"
} finally {
    if ($null -eq $previousBridge) { Remove-Item Env:VNA_FORMATS_DLL -ErrorAction SilentlyContinue }
    else { $env:VNA_FORMATS_DLL = $previousBridge }
}
