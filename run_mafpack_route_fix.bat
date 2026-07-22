@echo off
setlocal
cd /d "%~dp0"
"%~dp0target\release_route_fix\release\mafpack.exe" %*
endlocal
