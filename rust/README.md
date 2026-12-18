# The Archiver (Experimental Rust Port)

Native Windows desktop port of **The Archiver** written in Rust using `eframe`/`egui` (pure local rendering — no WebView2, no Microsoft Edge, no embedded web app, no Python runtime needed for end users).

> **Branch note**: This lives inside `rust/` on the isolated `rust_port_feasibility_plan` branch. The original Python app (`yt_archive_app.py`) on `main` is completely untouched.

## What's Pure Rust vs. Sidecars
- **100% Rust**: Desktop GUI, Dark/Light mode, settings, ledgers, history sync, metadata cache, Excel-friendly UTF-8 BOM CSV/JSON/TXT export & diff import, Archive.org Auth/Search/S3 Upload/Metadata JSON-Patch, Wikipedia scraper, Wayback Machine availability & SPN queue, GitHub Releases SHA-256 self-updater + rollback, Windows sleep lock & taskbar flash.
- **External Sidecars** (`bin/`): `yt-dlp.exe` and `ffmpeg.exe` (kept external so YouTube downloader updates stay easy without rebuilding the app).

## Development Commands (from `rust/`)
```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo run --bin TheArchiver
```

## Building a Self-Contained End-User Release Zip
```powershell
.\scripts\package_release.ps1
```
Outputs `dist\TheArchiver-v2.2.1-windows-x64.zip` and `dist\SHA256SUMS.txt`. End users just unzip and double-click `TheArchiver.exe`.
