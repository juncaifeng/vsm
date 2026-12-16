@echo off
setlocal
rem Launch S side and C side together.
rem Usage: start-vsm.bat [frontend-exe]   (default: vsm-client.exe)

set "FRONT=%~1"
if "%FRONT%"=="" set "FRONT=vsm-client.exe"

rem S side gets its own window so its log stays visible.
start "vsm-server" "%~dp0vsm-server.exe"

rem Wait for /healthz, at most about 10 seconds.
powershell -NoProfile -Command "for ($i=0; $i -lt 50; $i++) { try { $r = Invoke-WebRequest -UseBasicParsing -TimeoutSec 1 'http://127.0.0.1:8080/healthz'; if ($r.StatusCode -eq 200) { exit 0 } } catch {}; Start-Sleep -Milliseconds 200 }; exit 1"
if errorlevel 1 echo [start-vsm] health check timed out, starting frontend anyway.

start "" "%~dp0%FRONT%"
endlocal
