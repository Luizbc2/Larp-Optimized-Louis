@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0bin\launch-louis.ps1" %*
exit /b %errorlevel%
