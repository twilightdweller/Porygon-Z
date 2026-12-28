@echo off
setlocal
title Porygon-Z setup check
cd /d "%~dp0"
echo Checking Porygon-Z. The first build can take several minutes.
echo Progress is saved to build.log in this folder.
powershell.exe -NoLogo -NoProfile -ExecutionPolicy RemoteSigned -File "%~dp0windows.ps1" -Check >build.log 2>&1
set "result=%errorlevel%"
type build.log
pause
exit /b %result%
