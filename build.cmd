@echo off
rem Double-click or run from cmd: builds the release exe. Arguments go to build.ps1
rem (for example: build.cmd -Check, build.cmd -Run).
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0build.ps1" %*
set "rc=%errorlevel%"
rem Keep the window open when started from Explorer, so the result can be read.
echo %cmdcmdline% | find /i "/c" >nul && pause
exit /b %rc%
