@echo off
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0native\scripts\build-preview.ps1" %*
set "build_result=%errorlevel%"
if not "%build_result%"=="0" echo Native preview build failed with exit code %build_result%.
pause
exit /b %build_result%
