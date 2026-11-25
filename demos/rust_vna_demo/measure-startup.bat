@echo off
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0measure-startup.ps1"
if errorlevel 1 echo Startup measurement failed. Try opening the EXE directly.
pause
endlocal
