@echo off
rem CNF-KittyGasm debug launcher: crash capture, a log of its own under logs\debug\, a summary after.
rem docs\debugging-gpu-hangs.md (in the source) says how to use it. Without arguments it shows a menu.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0bin\debug-launch.ps1" %*
pause
