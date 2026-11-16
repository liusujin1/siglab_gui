@echo off
setlocal
cd /d "%~dp0"

set "RELEASE_PATH=%~1"
if "%RELEASE_PATH%"=="" (
    if not exist "dist\LATEST_SUITE_PATH.txt" (
        echo Build a suite release before exporting a LAN client.
        pause
        exit /b 1
    )
    set /p RELEASE_PATH=<"dist\LATEST_SUITE_PATH.txt"
)

powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\build_lan_client.ps1" -ReleasePath "%RELEASE_PATH%"
set "RESULT=%ERRORLEVEL%"
echo Exit code: %RESULT%
pause
exit /b %RESULT%
