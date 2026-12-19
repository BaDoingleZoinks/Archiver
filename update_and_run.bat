@echo off
setlocal
cd /d "%~dp0"
echo ========================================================
echo   The Archiver (Rust) - Update & Launch Latest Build
echo ========================================================
echo.
git pull --ff-only origin rust
if %ERRORLEVEL% NEQ 0 (
    echo.
    echo Notice: Fast-forward update skipped (offline or local changes).
    echo Launching local Rust build anyway...
)
powershell -NoProfile -ExecutionPolicy Bypass -Command "$best = Get-ChildItem -Path 'rust\dist' -Directory -ErrorAction SilentlyContinue | Where-Object { $_.Name -match '^TheArchiver-v\d+\.\d+\.\d+-windows-x64$' -and (Test-Path (Join-Path $_.FullName 'TheArchiver.exe')) } | Sort-Object @{E={[version]($_.Name -replace '^TheArchiver-v(\d+\.\d+\.\d+)-windows-x64$','$1')};Descending=$true}, @{E={$_.LastWriteTime};Descending=$true} | Select-Object -First 1; if ($best) { $exe = Join-Path $best.FullName 'TheArchiver.exe'; Write-Host ('Launching ' + $best.Name + '\TheArchiver.exe...') -ForegroundColor Cyan; Start-Process -FilePath $exe -WorkingDirectory $best.FullName } else { Write-Host 'No packaged Rust build found in rust\dist\. Run rust\scripts\package_release.ps1 first.' -ForegroundColor Yellow; pause }"
