@echo off
setlocal
set "REPORT=%TEMP%\PythonVNA-native\driver-probe.json"
start /wait "" "%~dp0PythonVNATest.exe" "--probe-drivers=%REPORT%"
if errorlevel 1 (
    echo Driver check failed.
) else (
    type "%REPORT%"
    echo.
    echo Driver presence does not verify real acquisition.
)
pause
