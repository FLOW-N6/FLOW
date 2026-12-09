@echo off
rem Starts FLOW in the browser on Windows (double-click or from cmd/PowerShell).
rem Same as tools\start-flow.ps1; further arguments are passed on
rem (e.g. start-flow.cmd --port 8080). Stop with Ctrl+C.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0tools\start-flow.ps1" %*
set "FLOW_EXIT=%ERRORLEVEL%"
rem Started by double-click: keep the window open on an error so the message stays readable.
if not "%FLOW_EXIT%"=="0" echo %CMDCMDLINE% | find /i "%~nx0" >nul && pause
exit /b %FLOW_EXIT%
