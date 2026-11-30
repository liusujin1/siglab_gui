param([string]$OutputDirectory = '')
$ErrorActionPreference = 'Stop'
$nativeRoot = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$buildRoot = if ($env:VNA_NATIVE_BUILD_ROOT) {
    [IO.Path]::GetFullPath($env:VNA_NATIVE_BUILD_ROOT)
} else { $nativeRoot }
$vendorRoot = Join-Path $buildRoot 'vendor-build'
$installRoot = Join-Path $vendorRoot 'install'
if (-not $OutputDirectory) {
    $OutputDirectory = if ($env:VNA_NATIVE_BUILD_ROOT) { Join-Path $buildRoot 'format-bridge' }
        else { Join-Path $nativeRoot 'target\format-bridge' }
}
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
if (-not (Test-Path -LiteralPath $vswhere -PathType Leaf)) { throw 'Visual Studio C++ Build Tools are required.' }
$vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -format json |
    Out-String | ConvertFrom-Json
if (-not $vs) { throw 'Visual Studio C++ Build Tools with the x64 toolset are required.' }
$generator = switch (([version]$vs.installationVersion).Major) {
    17 { 'Visual Studio 17 2022' }
    18 { 'Visual Studio 18 2026' }
    default { throw "Unsupported Visual Studio version: $($vs.installationVersion)" }
}
$cmake = (Get-Command cmake -ErrorAction SilentlyContinue).Source
if (-not $cmake) {
    $cmake = Join-Path $vs.installationPath 'Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe'
}
if (-not (Test-Path -LiteralPath $cmake)) { throw 'CMake and Visual Studio C++ Build Tools are required.' }
New-Item -ItemType Directory -Path $vendorRoot -Force | Out-Null
$sources = @(
    @{Name='zlib'; Url='https://github.com/madler/zlib/archive/refs/tags/v1.3.1.tar.gz'; Hash='17E88863F3600672AB49182F217281B6FC4D3C762BDE361935E436A95214D05C'},
    @{Name='hdf5'; Url='https://github.com/HDFGroup/hdf5/archive/refs/tags/hdf5-1_10_7.tar.gz'; Hash='A1B7C2A477090508365D79BB1356D995A90D5C75E9E3FF0F2BD09D54D8A225D0'},
    @{Name='matio'; Url='https://github.com/tbeu/matio/archive/refs/tags/v1.5.27.tar.gz'; Hash='2EFE7C4A206885287C0F56128F3A36AA6E453077D03E4C2C42CDCE9D332B67EB'}
)
foreach ($source in $sources) {
    $archive = Join-Path $vendorRoot ($source.Name + '.tar.gz')
    if (-not (Test-Path -LiteralPath $archive)) {
        Invoke-WebRequest -Uri $source.Url -OutFile $archive -UseBasicParsing
    }
    if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $source.Hash) {
        throw "Source archive hash mismatch: $archive"
    }
    $directory = Join-Path $vendorRoot $source.Name
    $stamp = Join-Path $directory '.vna-source-sha256'
    if (-not (Test-Path -LiteralPath (Join-Path $directory 'CMakeLists.txt') -PathType Leaf) -or
        -not (Test-Path -LiteralPath $stamp -PathType Leaf) -or
        [IO.File]::ReadAllText($stamp) -ne $source.Hash) {
        New-Item -ItemType Directory -Path $directory -Force | Out-Null
        & tar.exe -xzf $archive --strip-components=1 -C $directory
        if ($LASTEXITCODE -ne 0) { throw "Could not unpack $archive" }
        [IO.File]::WriteAllText($stamp, $source.Hash)
    }
}

function Set-VendorSourceText {
    param([string]$RelativePath, [string]$Original, [string]$Replacement)
    $path = Join-Path $vendorRoot $RelativePath
    $contents = [IO.File]::ReadAllText($path)
    if ($contents.Contains($Replacement)) { return }
    if (-not $contents.Contains($Original)) { throw "Unexpected vendor source in $RelativePath" }
    [IO.File]::WriteAllText($path, $contents.Replace($Original, $Replacement), [Text.UTF8Encoding]::new($false))
}

# The statically linked CRT must not pass open measurement files to a child process.
Set-VendorSourceText 'hdf5\src\H5system.c' '_wopen(wpath, oflag, pmode)' '_wopen(wpath, oflag | _O_NOINHERIT, pmode)'
foreach ($mode in @(
    @{ Path='mat.c'; Modes=@('rb','r+b','wb') },
    @{ Path='mat4.c'; Modes=@('w+b') },
    @{ Path='mat5.c'; Modes=@('w+b') },
    @{ Path='mat73.c'; Modes=@('r+b') }
)) {
    foreach ($value in $mode.Modes) {
        Set-VendorSourceText ("matio\src\" + $mode.Path) ('_wfopen(wname, L"{0}")' -f $value) ('_wfopen(wname, L"{0}N")' -f $value)
    }
}

function Invoke-CMake {
    param([string]$LogName, [string[]]$CmakeArguments)
    $log = Join-Path $vendorRoot "$LogName.log"
    $previousPreference = $ErrorActionPreference
    try {
        # Windows PowerShell 5 treats native stderr warnings as ErrorRecords.
        $ErrorActionPreference = 'Continue'
        & $cmake @CmakeArguments *> $log
        $cmakeExit = $LASTEXITCODE
    } finally { $ErrorActionPreference = $previousPreference }
    if ($cmakeExit -ne 0) {
        Get-Content -LiteralPath $log -Tail 70
        throw "CMake failed: $LogName. See $log"
    }
}
$common = @('-G',$generator,'-A','x64',"-DCMAKE_GENERATOR_INSTANCE=$($vs.installationPath)",
    '-DCMAKE_POLICY_VERSION_MINIMUM=3.5',
    '-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded',
    '-DCMAKE_C_FLAGS_RELEASE=/MT /O2 /DNDEBUG /D_WIN32_WINNT=0x0601',
    '-DCMAKE_CXX_FLAGS_RELEASE=/MT /O2 /DNDEBUG /D_WIN32_WINNT=0x0601',
    "-DCMAKE_INSTALL_PREFIX=$installRoot")
$zlibBuild = Join-Path $vendorRoot 'zlib-build'
Invoke-CMake 'zlib-configure' (@('-S',(Join-Path $vendorRoot 'zlib'),'-B',$zlibBuild) + $common)
Invoke-CMake 'zlib-build' @('--build',$zlibBuild,'--config','Release','--target','INSTALL','--parallel','4')
$staticZlib = Join-Path $installRoot 'lib\zlibstatic.lib'
if (-not (Test-Path -LiteralPath $staticZlib)) { throw 'Static zlib library was not built.' }
$zlibOptions = @('-DZLIB_USE_STATIC_LIBS=ON',
    "-DZLIB_LIBRARY:FILEPATH=$staticZlib",
    "-DZLIB_LIBRARY_RELEASE:FILEPATH=$staticZlib",
    "-DZLIB_LIBRARY_DEBUG:FILEPATH=$staticZlib")

$hdfBuild = Join-Path $vendorRoot 'hdf5-build'
Invoke-CMake 'hdf5-configure' (@('-S',(Join-Path $vendorRoot 'hdf5'),'-B',$hdfBuild) + $common + @(
    "-DCMAKE_PREFIX_PATH=$installRoot",'-DBUILD_SHARED_LIBS=OFF','-DBUILD_TESTING=OFF',
    '-DHDF5_BUILD_TOOLS=OFF','-DHDF5_BUILD_EXAMPLES=OFF','-DHDF5_BUILD_CPP_LIB=OFF',
    '-DHDF5_ENABLE_Z_LIB_SUPPORT=ON','-DHDF5_ENABLE_SZIP_SUPPORT=OFF',
    '-DHDF5_BUILD_HL_LIB=ON') + $zlibOptions)
Invoke-CMake 'hdf5-build' @('--build',$hdfBuild,'--config','Release','--target','INSTALL','--parallel','4')

Invoke-CMake 'bridge-configure' (@('-S',(Join-Path $nativeRoot 'format-bridge'),'-B',$OutputDirectory) + $common + @(
    "-DMATIO_SOURCE=$(Join-Path $vendorRoot 'matio')","-DCMAKE_PREFIX_PATH=$installRoot",
    '-DHDF5_USE_STATIC_LIBRARIES=ON','-DBUILD_TESTING=OFF') + $zlibOptions)
Invoke-CMake 'bridge-build' @('--build',$OutputDirectory,'--config','Release','--target','vna_formats_static','vna_formats','--parallel','4')
Write-Host "Format bridge static: $(Join-Path $OutputDirectory 'Release\vna_formats_static.lib')"
