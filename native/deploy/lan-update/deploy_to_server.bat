@echo off
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0tools\deploy-to-server.ps1" -BundlePath "%~dp0."
set "RESULT=%ERRORLEVEL%"
echo Deployment exit code: %RESULT%
pause
exit /b %RESULT%
