param(
    [switch]$SkipHelperDownload
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
$rustRoot = Split-Path -Parent $PSScriptRoot
Push-Location $rustRoot

try {
    # Read workspace version from Cargo.toml
    $cargoToml = Get-Content -Path "Cargo.toml" -Raw
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $version = $Matches[1]
    } else {
        throw "Could not parse workspace version from Cargo.toml"
    }

    $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
    Write-Host "Building release binary for The Archiver v$version..." -ForegroundColor Cyan
    cargo build --release --bin TheArchiver
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release failed"
    }

    $bundleName = "TheArchiver-v$version-windows-x64"
    $distDir = Join-Path $rustRoot "dist"
    $stageDir = Join-Path $distDir $bundleName
    $binDir = Join-Path $stageDir "bin"

    if (Test-Path $stageDir) { Remove-Item -Recurse -Force $stageDir }
    New-Item -ItemType Directory -Force -Path $binDir | Out-Null

    Copy-Item "target\release\TheArchiver.exe" (Join-Path $stageDir "TheArchiver.exe")

    # Bundle standalone yt-dlp.exe (skip pip launcher shims, which are < 5 MB and require Python!)
    $localYtdlp = (Get-Command yt-dlp.exe -ErrorAction SilentlyContinue).Source
    $ytdlpDest = Join-Path $binDir "yt-dlp.exe"
    $cachedYtdlp = Get-ChildItem (Join-Path $distDir "TheArchiver-*-windows-x64\bin\yt-dlp.exe") -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -ne $ytdlpDest -and $_.Length -gt 5MB } |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    $hasStandaloneLocalYtdlp = $localYtdlp -and ((Get-Item $localYtdlp).Length -gt 5MB)
    if ($hasStandaloneLocalYtdlp) {
        Copy-Item $localYtdlp $ytdlpDest
    } elseif ($cachedYtdlp) {
        Write-Host "Reusing cached standalone yt-dlp.exe from $($cachedYtdlp.FullName)..." -ForegroundColor Cyan
        Copy-Item $cachedYtdlp.FullName $ytdlpDest
    } elseif (-not $SkipHelperDownload) {
        Write-Host "Downloading latest standalone yt-dlp.exe..." -ForegroundColor Cyan
        if (Get-Command curl.exe -ErrorAction SilentlyContinue) {
            curl.exe -L --fail -o $ytdlpDest "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe"
            if ($LASTEXITCODE -ne 0) { throw "curl failed to download yt-dlp.exe" }
        } else {
            Invoke-WebRequest -Uri "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe" -OutFile $ytdlpDest
        }
    } else {
        Write-Warning "No standalone yt-dlp.exe found; end user can click 'Download Missing Helpers' in-app."
    }

    # Bundle ffmpeg.exe (imageio-ffmpeg if present, else BtbN release)
    $ffmpegDest = Join-Path $binDir "ffmpeg.exe"
    $localFfmpeg = (Get-Command ffmpeg.exe -ErrorAction SilentlyContinue).Source
    if (-not $localFfmpeg -and (Get-Command python -ErrorAction SilentlyContinue)) {
        $pyFfmpeg = python -c "import imageio_ffmpeg; print(imageio_ffmpeg.get_ffmpeg_exe())" 2>$null
        if ($LASTEXITCODE -eq 0 -and $pyFfmpeg -and (Test-Path $pyFfmpeg)) {
            $localFfmpeg = $pyFfmpeg.Trim()
        }
    }

    if ($localFfmpeg) {
        Copy-Item $localFfmpeg $ffmpegDest
    } elseif (-not $SkipHelperDownload) {
        Write-Host "Downloading standalone ffmpeg.exe..." -ForegroundColor Cyan
        $ffZip = Join-Path $distDir "ffmpeg-tmp.zip"
        if (Get-Command curl.exe -ErrorAction SilentlyContinue) {
            curl.exe -L --fail -o $ffZip "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip"
            if ($LASTEXITCODE -ne 0) { throw "curl failed to download ffmpeg archive" }
        } else {
            Invoke-WebRequest -Uri "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip" -OutFile $ffZip
        }
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $zip = [System.IO.Compression.ZipFile]::OpenRead($ffZip)
        try {
            $entry = $zip.Entries | Where-Object { $_.Name -ieq "ffmpeg.exe" } | Select-Object -First 1
            if ($entry) {
                [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $ffmpegDest, $true)
            } else {
                Write-Warning "ffmpeg.exe not found in downloaded zip."
            }
        } finally {
            $zip.Dispose()
            Remove-Item -Force $ffZip -ErrorAction SilentlyContinue
        }
    } else {
        Write-Warning "ffmpeg.exe not bundled; end user can click 'Download Missing Helpers' in-app."
    }

    $readme = @"
The Archiver v$version (Windows x64 — Standalone Portable Build)
================================================================

No Python installation required!

How to Run:
1. Extract this entire folder somewhere writable (for example Desktop or Documents\TheArchiver).
2. Double-click TheArchiver.exe.
3. On first launch, click "IA Account Setup" to enter your Internet Archive S3 API keys
   (or log in with your Archive.org email and password).

What's Inside:
- TheArchiver.exe   : Native Windows app (pure local rendering, no browser engine)
- bin\yt-dlp.exe    : YouTube downloader helper (no Python needed)
- bin\ffmpeg.exe    : Audio/video muxer helper

Notes:
- Your settings.json, archive.txt, archive_history.log, archive_tags_cache.json, and
  metadata_edits.log are created automatically next to TheArchiver.exe (or in
  %LOCALAPPDATA%\TheArchiver if placed in a read-only folder like Program Files).
- Optional: If you use browser cookies for age-restricted/logged-in YouTube downloads,
  install Node.js or Deno, or use an exported cookies.txt file.
"@
    Set-Content -Path (Join-Path $stageDir "README_FIRST.txt") -Value $readme -Encoding UTF8

    $zipPath = Join-Path $distDir "$bundleName.zip"
    if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
    Compress-Archive -Path "$stageDir\*" -DestinationPath $zipPath

    $zipHash = (Get-FileHash -Algorithm SHA256 -Path $zipPath).Hash.ToLower()
    $exeHash = (Get-FileHash -Algorithm SHA256 -Path (Join-Path $stageDir "TheArchiver.exe")).Hash.ToLower()
    $sums = "$zipHash  $bundleName.zip`r`n$exeHash  TheArchiver.exe`r`n"
    Set-Content -Path (Join-Path $distDir "SHA256SUMS.txt") -Value $sums -Encoding ASCII

    Write-Host "`nRelease bundle ready:" -ForegroundColor Green
    Write-Host "  $zipPath"
    Write-Host "  $(Join-Path $distDir 'SHA256SUMS.txt')"
} finally {
    Pop-Location
}
