@echo off
rem AMD compatibility changes XeSS in memory. Separate Intel permission required.
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0bin\launch-louis.ps1" -ExperimentalXeSS %*
set "louis_exit=%errorlevel%"
if not "%louis_exit%"=="0" pause
exit /b %louis_exit%
