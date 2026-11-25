@echo off
setlocal
echo Preview packaging artifacts, then type DELETE to confirm permanent cleanup.
echo Current client and server delivery packages are retained.
echo Close old applications and build tasks first. Synology may sync deletions.
echo.
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\cleanup_packaging_artifacts.ps1" -Execute
set "RESULT=%ERRORLEVEL%"
echo.
echo Exit code: %RESULT%
pause
exit /b %RESULT%
