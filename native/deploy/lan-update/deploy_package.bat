@echo off
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0tools\deploy-package.ps1"
set "RESULT=%ERRORLEVEL%"
echo Deployment exit code: %RESULT%
pause
exit /b %RESULT%
