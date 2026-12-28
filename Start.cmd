@echo off
setlocal
title Porygon-Z
cd /d "%~dp0"
powershell.exe -NoLogo -NoProfile -ExecutionPolicy RemoteSigned -File "%~dp0windows.ps1" %*
if errorlevel 1 (
    echo Porygon-Z stopped with an error.
    pause
    exit /b 1
)
