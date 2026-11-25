@echo off
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0measure-startup.ps1" %*
pause
