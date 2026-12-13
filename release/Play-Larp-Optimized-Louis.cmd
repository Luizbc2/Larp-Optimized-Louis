@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0bin\launch-louis.ps1" %*
set "louis_exit=%errorlevel%"
if not "%louis_exit%"=="0" pause
exit /b %louis_exit%
