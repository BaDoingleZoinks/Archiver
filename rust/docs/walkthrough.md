# Walkthrough: Experimental Rust Port of *The Archiver* (**v2.2.1**)

Built on the isolated **`rust_port_feasibility_plan`** worktree branch inside `rust/`. Your Python app (`yt_archive_app.py`) on `main` was **not modified** (v2.2.1 was read from your uncommitted working copy on `main`, which git worktree didn't include automatically because it branched from commit `6915072`, v1.8.2).

## What Was Added in the v1.8.2 → v2.2.1 Upgrade

1. **Header Bar — Live IA Status Indicator** (`ia_client.rs`, `app.rs`)
   - Pings `https://archive.org/` (5s timeout) 3s after launch, every 5 min, and on click (`IA Status: Online` / HTTP code / `Offline`).
2. **Tab 1 — Content Type Selector, Pre-Check, Rapid Upload Mode & Progress Counter** (`config.rs`, `sidecar.rs`, `pipeline.rs`, `tab_youtube.rs`)
   - `Content Type (Channel only)` dropdown (`All / Default`, `Videos`, `Live`, `Shorts`), auto-disabled & reset on playlist/video URLs; safely rewrites channel paths (`/videos`, `/streams`, `/shorts`) while preserving query strings.
   - URL pre-check (`yt-dlp --flat-playlist --print "%(id)s" --playlist-items 1`) with `Empty Tab` warning dialog before starting.
   - Separate `Normal Mode (min)` (20) and `Rapid Mode (min)` (5) delay spinboxes + `Rapid Upload Mode` checkbox sending pure-Rust `x-archive-queue-derive: 0` (and removing `x-archive-meta-ledger`, matching v2.2.1) and tagging cache items `"derivation_state": "needs_derivation"`.
   - Channel/playlist progress counter (`X/Y for channel/playlist`) parsed live from `yt-dlp`.
   - Unindexed local history verification & deletion pruning during `Sync & Refresh from Account`; double-spaced history display and ledger entries; monotonic remote upload timestamp (`max`).
3. **Tab 2 — Concurrent Wayback Availability + 429 Backoff** (`wayback.rs`, `tab_wayback.rs`)
   - Runs up to **5 concurrent** live + Wayback checks (`tokio::sync::Semaphore`) with 3-attempt exponential retry backoff (1s, 2s) on HTTP `429` and transient errors.
4. **Tab 3 — Pure-Rust Derivation Engine & UX Upgrades** (`ia_client.rs`, `cache.rs`, `pipeline.rs`, `metadata_io.rs`, `tab_metadata.rs`)
   - Replaced `ia tasks <ident> --cmd derive.php` completely with pure-Rust **`POST https://archive.org/services/tasks.php`** (`{"cmd": "derive.php", "identifier": ...}` + `Authorization: LOW ...`).
   - Status badges (`⚠ Needs Derivation`, `⏳ Deriv Queued`, `✗ Error (Deriv)`, `✔ Derived`) + orange `| Awaiting Derivation: N` counter.
   - `Queue Derivation for Selected` button + `Enable Auto-Derivation Engine` daemon checkbox + `Sweep Every (min)` spinbox + live status label.
   - `Derivation Locked Warning` before Bulk Overwrite or Batch Import (**fixes a v2.2.1 Python bug** where daemon-queued items used `⏳` while the warning checked for `✔`).
   - Switched audit log to **`metadata_edits.txt`** with double-newline entries + `Open Log` button.
   - Shift-click range selection directly on table checkboxes; unindexed cache verification & pruning during `Sync with Account` (preserving derivation state); double-newline TXT export.
5. **Updater — Multi-Backup `local_builds/` History** (`updater.rs`, `modals.rs`)
   - Archives timestamped backups into `local_builds/TheArchiver_v<ver>_<YYYYMMDD_HHMMSS>.exe.bak`.
   - `Restore Local Build` opens a file picker inside `local_builds/` and safely archives the current executable before swapping and restarting.

## Validation Results (v2.2.1)

| Check | Result |
| :--- | :--- |
| `cargo test --workspace` | **29 passed, 0 failed** (3.03s) — adds tests for IA Tasks API + `x-archive-queue-derive: 0` + derivative/exists check + site status, Wayback 429 retry backoff, content-type URL rewriting, `yt-dlp` progress parsing, and `local_builds/` multi-backup restore |
| `cargo clippy --workspace --all-targets -- -D warnings` | **Passed — 0 warnings, 0 errors** |
| Release build & packaging ([package_release.ps1](file:///C:/Users/aruiz/.gemini/antigravity/worktrees/delightful-turing/rust_port_feasibility_plan/rust/scripts/package_release.ps1)) | `TheArchiver-v2.2.1-windows-x64.zip` (**60.48 MB**) — `TheArchiver.exe` (**21.00 MB**), standalone `bin/yt-dlp.exe` (**22.58 MB**, `2026.12.12`), `bin/ffmpeg.exe` (**83.58 MB**, `7.1`), `README_FIRST.txt`, `SHA256SUMS.txt` |
| Cold launch smoke test (isolated `ARCHIVER_DATA_DIR`) | `TheArchiver.exe` v2.2.1 alive after 3s with zero crashes (PID 26612, 216.7 MB working set incl. DX12/GPU driver heap) |
| Branch isolation | `rust_port_feasibility_plan`: `.gitignore` + `rust/` only; `main` untouched |

## Where to Find v2.2.1
- **Folder:** `C:\Users\aruiz\.gemini\antigravity\worktrees\delightful-turing\rust_port_feasibility_plan\rust\dist`
- **Zip:** [TheArchiver-v2.2.1-windows-x64.zip](file:///C:/Users/aruiz/.gemini/antigravity/worktrees/delightful-turing/rust_port_feasibility_plan/rust/dist/TheArchiver-v2.2.1-windows-x64.zip)
- **Ready-to-run EXE:** [TheArchiver.exe](file:///C:/Users/aruiz/.gemini/antigravity/worktrees/delightful-turing/rust_port_feasibility_plan/rust/dist/TheArchiver-v2.2.1-windows-x64/TheArchiver.exe)

*(Old `v1.8.2` dist artifacts were removed so only `v2.2.1` remains in `dist/`.)*
