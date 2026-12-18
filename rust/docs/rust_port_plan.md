# Feasibility & Implementation Plan: Porting *The Archiver* (v1.8.2) to Rust

## Goal Description

Evaluate the technical feasibility of porting **The Archiver** (currently a 3,648-line Python/Tkinter desktop app in `yt_archive_app.py` plus 3 helper CLI scripts totaling 402 lines) in its **totality** — including every feature, workflow, file format, and Windows integration — to Rust, executed safely on an isolated experimental branch without touching `main` or the working Python app.

### Bottom-Line Feasibility Verdict

> [!IMPORTANT]
> **Verdict: FEASIBLE (High feasibility) — with one pragmatic boundary.**
> - **App core, UI, networking, IA/Wayback/GitHub APIs, persistence, CSV/JSON/BOM import-export, Windows integration, and updater**: **100% portable to pure Rust.** The codebase is small (~4,050 lines total), uses simple synchronous/threaded workflows, and only hits straightforward REST/S3-style HTTP endpoints.
> - **Media extraction (`yt-dlp`) and muxing (`ffmpeg`)**: **Keep as managed external sidecar binaries — do NOT rewrite in pure Rust.** Reimplementing YouTube extraction (dozens of rotating anti-bot/signature challenges that already require `--js-runtimes node --remote-components ejs:github`) or general MP4 muxing (`ffmpeg`) in pure Rust is practically infeasible to maintain at parity. Shipping/resolving standalone `yt-dlp.exe` + `ffmpeg.exe` lets the **entire application** run with zero Python runtime installed for end users while preserving 100% download/cookie/format parity.

| Subsystem | Pure Rust Feasibility | Strategy |
| :--- | :---: | :--- |
| Desktop UI (3 tabs + 2 modals + diff preview + dark mode) | High | `egui`/`eframe` (pure Rust) **or** Tauri v2 (Rust + WebView2 UI) — see decision below |
| Settings, ledgers, history log, tags cache, audit log | Trivial | `serde`/`serde_json` + exact format compatibility with current files |
| Internet Archive SDK (`internetarchive` 5.11.1) | High | **Eliminate Python `ia` CLI completely** — 5 simple HTTPS endpoints via `reqwest` |
| Wikipedia parser + Wayback Availability & SPN v2 | High | `reqwest` + `scraper` (CSS selectors) + in-process `LOW` auth header |
| Batch Metadata CSV/JSON/TXT Export & Diff Import | High | `csv` + `serde_json` with explicit UTF-8 BOM (`\u{feff}`) handling |
| Win32 sleep prevention, taskbar flash, open file/URL, no-console child spawn | Trivial | `windows-sys` + `open` crate + `CREATE_NO_WINDOW` (`0x08000000`) |
| Self-Updater & Rollback | Medium | **Architectural change required** — GitHub Release binaries + SHA-256 + Windows exe swap (cannot `raw.githubusercontent.com` + `ast.parse()` a compiled binary) |
| YouTube downloader & playlist scanner (`yt-dlp` 2026.8.19) | **Low (Not Recommended)** | Sidecar `yt-dlp.exe` (PyInstaller standalone, no Python install required) |
| Audio/Video muxer (`imageio-ffmpeg` 0.6.0) | **Low (Not Recommended)** | Sidecar `ffmpeg.exe` resolved from app dir / `PATH` / optional download |
| Ledger sync utilities (`advanced_sync.py`, `sync_ledger.py`) | High | Fold into optional CLI subcommand using `similar` crate + `yt-dlp` sidecar |
| Maintainer script (`auto_changelog.py`) | Trivial | Update to read/write `Cargo.toml` version (or keep Python/convert to `cargo xtask`) |

---

## Locked Design Decisions

> [!IMPORTANT]
> **Approved & Locked (2026-12-18):**
> - **Branch Isolation**: All work stays on the isolated `rust_port_feasibility_plan` worktree branch. `main` (the Python app) is completely untouched.
> - **UI Engine**: **Pure local rendering with `eframe` / `egui` + `egui_extras`** — NO WebView2, NO Microsoft Edge, NO embedded web app. Layout, tabs, labels, controls, and Dark/Light toggle closely mirror the existing Tkinter UI.
> - **Media Helpers**: Keep **`yt-dlp.exe`** and **`ffmpeg.exe`** as external sidecars (do not rewrite).
> - **End-User Distribution**: Self-contained release package (`TheArchiver-v<ver>-windows-x64.zip`) containing `TheArchiver.exe`, `bin/yt-dlp.exe`, `bin/ffmpeg.exe`, and clean docs — zero Python, zero experimental scripts, zero personal files required. Also supports `PATH` fallback and in-app download check for missing sidecars.
> - **Runtime Data Directory**: Resolve portable data directory next to `TheArchiver.exe` (matching existing drop-in files), automatically falling back to `%LOCALAPPDATA%\TheArchiver` / `%APPDATA%\TheArchiver` if the executable directory is read-only (e.g., `Program Files`).
> - **Self-Updater**: Full GitHub Releases binary updater (`SHA-256` checksum verification + `.exe.bak` swap & rollback + clean restart), gracefully reporting older Python-only releases that lack compiled Windows binaries.
> - **Bug Fixes**: Fix all 8 discovered Python bugs/quirks with automated unit/integration tests.
> - **Helper Scripts**: Keep `advanced_sync.py` / `sync_ledger.py` untouched on this pass (focus on 100% main app parity + clean packaging).

---

## User Review Required

> [!NOTE]
> **Local Toolchain Prerequisites (Approved to Install)**
> - **Present**: `git` 2.55.0.5, `python` 3.12.10, `node` 24.19.0, `yt-dlp.exe`, `winget`.
> - **Installing**: `rustup` (`x86_64-pc-windows-msvc`) and **Visual Studio C++ Build Tools / Windows SDK** via `winget`.

> [!CAUTION]
> **Branch & Side-by-Side Safety Guarantee**
> - `main` worktree (`C:/Users/aruiz/Antigravity projects/delightful-turing`) stays **100% untouched**.
> - Experimental worktree (`.../worktrees/delightful-turing/rust_port_feasibility_plan`) keeps `yt_archive_app.py` intact and places all Rust code under `rust/`.
> - **Live Data Rule**: Automated tests run strictly against synthetic/copied fixtures and local mock HTTP servers (`wiremock`) — never against your live Internet Archive account, `ia.ini`, or production ledgers.

### Existing Bugs & Quirks Discovered in `yt_archive_app.py`

During the full 3,648-line audit, the following bugs/quirks were found. By default this plan **fixes** the objective bugs in Rust (marked *Fix*) while preserving user-visible data formats:

1. **Missing method (`yt_archive_app.py:1356`)**: Calls `self.remove_from_archive(video_id)` if `.info.json` exists without a video file — method does not exist (`AttributeError`). *Fix*: clean error handling + log entry without crashing.
2. **Broken Creator column sort (`yt_archive_app.py:2674-2682`)**: `sort_metadata_table` omits `"creator"` from `key_funcs`, so sorting by Creator silently sorts by date. *Fix*: add `"creator"` sort key.
3. **Unencoded Wayback availability URL (`yt_archive_app.py:1684`)**: Interpolates raw URL into `?url={url}` without percent-encoding (breaks URLs containing `&` or `#`). *Fix*: use `reqwest` query parameter encoding.
4. **Concurrency & throttle mismatch (`yt_archive_app.py:2433` vs `2895`)**: `meta_is_running` is set by Batch Import but not Bulk Overwrite, and Batch Import omits the 1.5s courtesy delay between IA Metadata API calls. *Fix*: unified job mutex + configurable courtesy delay on both paths.
5. **Null/non-string crash risk in JSON import (`yt_archive_app.py:2397-2398`)**: `norm_row.get("language", "").strip()` raises if JSON contains `null` or a number. *Fix*: tolerant `serde` deserializer coercing `null` -> `""` and numbers/bools cleanly.
6. **Hardcoded `"archive.txt"` in sync popup (`yt_archive_app.py:2821`)**: Displays `archive.txt` even when a custom ledger is active. *Fix*: display actual active ledger filename.
7. **Duplicate error dispatch (`yt_archive_app.py:3535-3536`)**: Updater error handler calls `dialog.after(0, on_err)` twice. *Fix*: single dispatch.
8. **Shelling out for auth header (`yt_archive_app.py:1720-1732`)**: Spawns `ia configure --print-auth-header` just to format `LOW access:secret`. *Fix*: construct in-memory from `ia.ini`.
9. **CWD-relative state files**: `settings.json`, `archive_history.log`, `archive_tags_cache.json`, `metadata_edits.log`, and `temp_archive.txt` are read/written relative to the working directory. (See Open Question #4.)
10. **Updater self-replacement model (`yt_archive_app.py:3551-3598`)**: Raw `.py` download + `ast.parse()` cannot work for a compiled binary; Rust must fetch GitHub Release binary assets (`.exe` / `.zip`), verify SHA-256 (and ideally Ed25519 signature), rename the running `.exe` aside to `.exe.bak`, place the new `.exe`, and restart.

---

## Open Questions

> [!IMPORTANT]
> Please weigh in on these design decisions before I start scaffolding or installing tools:

1. **GUI Framework Choice** *(biggest architectural choice)*:
   - **Option A — `eframe` / `egui` + `egui_extras` *(Recommended for pure Rust)***: 100% Rust, zero JS/HTML/CSS build step, single ~10–15 MB portable `.exe`, instant startup, trivial dark/light mode, easy modals & log viewers. Trade-off: non-native custom look, slightly more manual code for the 8-column checkbox table (sorting, Shift/Ctrl multi-select, Space toggle, horizontal scroll).
   - **Option B — Tauri v2 (Rust backend + WebView2 HTML/CSS/TS frontend)**: `node` 24 and WebView2 `159` are *already installed*. Best visual polish, effortless sortable/virtualized table, native text selection/copy in URL pills & logs, turnkey signed auto-updater (`tauri-plugin-updater`). Trade-off: UI layer is TypeScript/HTML/CSS instead of pure Rust.
   - **Option C — `iced`**: 100% pure Rust Elm-style UI with nicer default aesthetics than `egui`, but lacks a built-in sortable multi-column data table and has steeper modal/multi-window ergonomics.
2. **External Sidecars (`yt-dlp` & `ffmpeg`)**:
   - **Bundle** standalone `yt-dlp.exe` + `ffmpeg.exe` in release zip *(bigger download ~150 MB, zero setup)*, **or** resolve from `PATH`/app dir with an optional one-click download button *(tiny ~15 MB app binary, downloads sidecars into local `bin/` on first run)*?
   - Note: `--js-runtimes node --remote-components ejs:github` is currently passed whenever cookies are set (`yt_archive_app.py:1271-1283`). Should Rust preserve that flag verbatim (auto-detecting `node` or `deno` on `PATH` and logging a diagnostic if missing)?
3. **Updater Compatibility**:
   - Move updater to **GitHub Release binary assets** (`TheArchiver-windows-x64.exe` + `SHA256SUMS.txt`), keeping rollback via `.exe.bak`? Or temporarily disable auto-update during the experimental branch while keeping the dialog UI wired to GitHub Releases API?
4. **Runtime Data Directory**:
   - Keep **portable CWD-relative** paths (`settings.json`, `archive_history.log`, `archive_tags_cache.json`, `metadata_edits.log`) so it is drop-in compatible with existing installations and cloud-synced folders, **or** switch to `%APPDATA%\TheArchiver\` with auto-migration?
5. **Helper Scripts (`advanced_sync.py`, `sync_ledger.py`, `auto_changelog.py`)**:
   - Fold `sync_ledger` / `advanced_sync` into parameterized CLI subcommands (`archiver sync-ledger --channel <url> --dir <path> --ledger <file> --mode fuzzy|overlap`) removing the hardcoded `@argenvia` and `D:\ARCHIVE`, or leave them untouched for now?
6. **App Scope / Platforms**:
   - Windows-first (`x86_64-pc-windows-msvc`, matching current `.bat` launchers and `ctypes.windll`), with clean `#[cfg(windows)]` abstractions so macOS/Linux remain buildable later? Or must macOS/Linux work in v1 of the port?
7. **Branch Naming**:
   - Keep working directly on the current worktree branch `rust_port_feasibility_plan`, or rename/create a separate branch like `exp/rust-port`?

---

## Complete Feature-Parity Inventory (All 3,648 Lines Mapped)

### Header Toolbar (`yt_archive_app.py:264-279`)
- App title & version (`The Archiver (v1.8.2)` -> `env!("CARGO_PKG_VERSION")`)
- `Dark Mode` switch (persisted in `settings.json`, live toggle across all tabs/logs/dialogs)
- `IA Account Setup` button (displays `🔑 IA: {access[..4]}***` once configured)
- `Check for Updates / Sync` button (background startup GitHub Releases check turns it into `✨ Update Available ({tag})`)

### Tab 1: YouTube Video Archiver (`lines 296-473, 627-1556`)
- **Inputs**: URL preset combobox (`Save Preset` via `yt-dlp --print "%(playlist_title)s" --playlist-items 1`, `Rename`, `Delete`), Tags preset combobox (synced with Tab 3), Max Resolution (6 presets -> exact `yt-dlp` format strings), Metadata Language (`None` + 9 languages with 3-letter codes), Cookies (browser name or `.txt` file via Browse), Upload Delay (`1..=1440` min, default `20`), Download Directory + Browse, Active Ledger friendly-name selector (`Rename`, `Remove` with optional physical file deletion, `Choose File...`, `New Ledger...`, file path label).
- **Checkboxes**: Keep video files locally, Prevent PC from sleeping (`SetThreadExecutionState`), Download Oldest First (`--playlist-reverse`).
- **Controls & Live Status**: `Start Archiving`, `Pause`/`Resume`, `Stop` (kills active child process), `Open Active Ledger`, `Open Settings`, clickable `Time since last upload` timer (1s tick, 120s cloud sync poll, `☁` indicator when remote > local, click forces refresh).
- **Sub-tabs**: `Activity Log` (thread-safe streaming log + locked cookie DB & Chrome 127+ App-Bound Encryption DPAPI diagnostics), `Archive History` (`archive_history.log` parser/viewer + `Sync & Refresh from Account` button with case-insensitive/underscore-preserving video ID deduplication and `ledger` field enrichment).
- **Pipeline**: `.yt_archive_temp` staging dir; `temp_archive.txt` clone; `yt-dlp` single-video loop with `--max-downloads 1 --restrict-filenames --write-info-json --write-description --no-write-playlist-metafiles --ignore-errors --merge-output-format mp4 --ffmpeg-location ...`; duplicate prevention by both sanitized `yt-archive-{video_id}` AND `normalize_title()` (NFKD accent strip + ASCII alphanumeric lowercase); blocking remote cooldown sync before attempt 0; native IA S3 upload (`collection:opensource_movies`, `mediatype:movies`, `ledger:<name>`, `subject:...`, `language:...`, `title`, `description`, `creator`, `date`); rate-limit phrase detection; 3-attempt exponential backoff `max(delay_min * 60 * 1.5^(attempt+1), 120 * (attempt+1))`; taskbar flash on error; ledger locking during active run; atomic/safe append to pinned ledger + `archive_history.log` + `archive_tags_cache.json`; move or delete video; clean temp dir.

### Tab 2: Wayback Page Archiver (`lines 474-553, 1559-1832`)
- Wikipedia URL input + `Fetch References` button.
- SPN toggles: `Save Screenshot` (default on), `Save Outlinks` (default off), `Save to My Web Archive` (default on), `SPN Cooldown (s)` (`1..=300`, default `10`).
- Scrollable URL pill list: `[DEAD]` badge, selectable readonly URL field, status label (color-coded green/red/orange/gray), `Archive Now`/`Queued...`/`Saving...`/`Saved!`/`Retry` button, revealed readonly archived snapshot URL field on success.
- HTML scraping via CSS selectors `ol.references a.external` and `#bodyContent a.external`, keeping `http*` links excluding `archive.org`.
- Background availability checker: live GET probe (5s timeout, >=400 or error -> `[DEAD]`) + `https://archive.org/wayback/available` (10s timeout, properly URL-encoded), 0.5s throttle.
- Sequential SPN worker queue: optional `Authorization: LOW access:secret` header, POST `https://web.archive.org/save/` (`url`, `capture_screenshot`, `capture_outlinks`, `force_get=1`), 429 handling + taskbar flash, status polling `https://web.archive.org/save/status/{job_id}` up to 15x at 5s intervals (75s), configurable cooldown.

### Tab 3: Metadata Editor (`lines 1836-3092`)
- Live search across title, identifier, video_id, tags, language, creator; `Clear`; Source filter (`All`, `App Uploads`, `Legacy / Pre-App`); `Sync with Account` (Archive.org Scraping API `uploader:{username}`, classifies `yt-archive-*` as `app` vs `legacy`, appends missing `app` video IDs to active ledger).
- Selection bar: `Select Filtered`, `Select All`, `Deselect All`, `Invert Selection`, count label, `Export Table`, `Import Table (Batch)`.
- 8-column sortable checkbox table: `sel`, `date`, `id`, `title`, `lang`, `tags`, `status`, `creator` (single-click checkbox col, header toggle-all-filtered, Space toggles highlighted rows, double-click loads row tags & language into inputs).
- Bulk overwrite bar: `Update Tags` checkbox + combobox (shared `tags_presets`) + `Save`/`Delete Preset`, `Update Language` checkbox + combobox (9 languages + `None (Clear Language)` + custom), `Overwrite Metadata for Selected Items` (confirmation dialog with clear-tags warning), `Cancel`, progress bar, status label.
- **Export**: CSV / JSON (both UTF-8 with BOM `\u{feff}` for Excel compatibility!) and TXT (`ID: ... | Title: ... | Date: ... | Tags: ...`), exporting currently visible filtered rows in current sort order.
- **Batch Import + Preview Diff Window**: CSV (UTF-8 BOM tolerant, case-insensitive headers, `identifier` or `id` column) or JSON; diffs tags (unordered set), non-empty language, non-empty title; reports unknown local IDs and local items missing from file; modal 5-column diff preview (`Identifier`, `Title`, `Field`, `Old Value`, `New Value`) with Enter/Escape shortcuts; worker applies Metadata API JSON-Patch (`priority=-5`, `REMOVE_TAG` sentinel), retries 429/503 with `(2^attempt)*5`s backoff, logs to `metadata_edits.log`, updates cache + rows live.

### Modal Dialogs (`lines 3093-3644`)
- **IA Account Setup** (plus startup prompt if unconfigured): status banner, Tab 1 S3 API Keys (`https://archive.org/account/s3.php` button, Access Key, Secret Key w/ show toggle, optional email/screenname), Tab 2 Email/Password login (`POST https://archive.org/services/xauthn/?op=login`, 2FA note). Reads/writes `ia.ini` preserving existing sections (`IA_CONFIG_FILE` -> `$XDG_CONFIG_HOME/internetarchive/ia.ini` -> `~/.config/ia.ini` -> `~/.ia`).
- **Version & Update Manager**: GitHub `owner/repo` config, installed version + local backup metadata, fetches `main` branch + top 15 Releases + top 15 Tags + optional top 10 Commits, notes viewer, update/switch action, rollback action.

---

## Verified Internet Archive HTTP Protocol Mapping (Replacing Python `internetarchive` 5.11.1)

Inspected directly from installed `internetarchive` 5.11.1 library code (no credential files accessed):

| Current Python Call | Exact HTTP Equivalent in Pure Rust |
| :--- | :--- |
| `ia.config.get_config()` / `write_config_file()` | INI parser (`rust-ini`) checking `IA_CONFIG_FILE`, `$XDG_CONFIG_HOME/internetarchive/ia.ini`, `~/.config/ia.ini`, `~/.ia`; merges `[s3]`, `[cookies]`, `[general]` without clobbering unknown keys |
| `ia.config.get_auth_config(email, password)` | `POST https://archive.org/services/xauthn/?op=login` form body `{email, password}` -> parse JSON `values.s3.{access,secret}`, `values.cookies.{logged-in-user,logged-in-sig}`, `values.screenname` (handle `account_not_found`, `account_bad_password`) |
| `ia.get_username(ak, sk)` | `GET https://s3.us.archive.org?check_auth=1` with `Authorization: LOW {ak}:{sk}` -> JSON `.username` |
| `ia.search_items(query, fields, sorts)` | `POST https://archive.org/services/search/v1/scrape` with params `q`, `fields` (comma-joined), `sorts` (comma-joined), looping `cursor` until absent (`total` == `num_found`) |
| `ia upload <ident> <file> -m ...` | `PUT https://s3.us.archive.org/{ident}/{filename}` streaming file body (`tokio::fs::File`), headers: `Authorization: LOW {ak}:{sk}`, `x-archive-auto-make-bucket: 1`, `x-archive-size-hint: {len}`, `x-archive-meta-title`, `x-archive-meta-description`, `x-archive-meta-creator`, `x-archive-meta-date`, `x-archive-meta-collection: opensource_movies`, `x-archive-meta-mediatype: movies`, `x-archive-meta-ledger`, `x-archive-meta01-subject` / `x-archive-meta02-subject` (or indexed per IA S3 spec — verify UTF-8 URI-encoding `uri(...)` rule for non-ASCII titles/descriptions!), `x-archive-meta-language` |
| `item.modify_metadata(patch, priority=-5)` | Fetch current `GET https://archive.org/metadata/{ident}` -> compute RFC-6902 draft-02 JSON-Patch array (`add`/`replace`/`remove` on `/subject`, `/language`, `/title`, treating `REMOVE_TAG` as `remove`) -> `POST https://archive.org/metadata/{ident}` form `{ -patch: json, -target: "metadata", priority: -5 }` with `Authorization: LOW {ak}:{sk}` |
| `ia configure --print-auth-header` | In-memory `format!("LOW {}:{}", access, secret)` |

> [!TIP]
> **Critical IAS3 Header Subtlety**: Archive.org S3 headers must be HTTP/ASCII-safe. Non-ASCII metadata values (e.g., Spanish accents like `Línea Roca`, `Constitución`, `España` — heavily used in `tag cluster prompt.txt`!) must use IA's `uri(...)` percent-encoding format (`x-archive-meta-title: uri(L%C3%ADnea%20Roca)`), and multi-value `subject` tags must use indexed headers (`x-archive-meta01-subject`, `x-archive-meta02-subject`, ...). This MUST be covered by unit tests and a live test item before cutover.

---

## Architecture & Proposed Changes

```mermaid
flowchart TD
    subgraph UI["archiver-gui (eframe/egui or Tauri v2)"]
        Header["Header Bar (Dark Mode, IA Setup, Updater)"]
        T1["Tab 1: YouTube Archiver + Log + History"]
        T2["Tab 2: Wayback Page Archiver"]
        T3["Tab 3: Metadata Editor + Import Preview"]
    end

    subgraph Core["archiver-core (Pure Rust library + unit tests)"]
        Models["Config, Ledger, History, Cache, Normalize"]
        IO["CSV/JSON/TXT (UTF-8 BOM), Settings, Diff Engine"]
        IA["IA HTTP Client (xauthn, check_auth, scrape, IAS3 PUT, JSON-Patch)"]
        WB["Wiki Scraper + Wayback Availability & SPN Queue"]
        GH["GitHub Releases API + SHA-256 Updater"]
        Pipe["Archival Pipeline State Machine (Start/Pause/Stop/Backoff)"]
        Win["Platform Layer (Sleep Lock, FlashWindowEx, Open Path)"]
    end

    subgraph Sidecars["External Binaries (Zero Python Required)"]
        YTDLP["yt-dlp.exe (+ optional node/deno for cookies/EJS)"]
        FFMPEG["ffmpeg.exe"]
    end

    subgraph CLI["archiver-cli (Optional)"]
        Sync["sync-ledger (ports advanced_sync.py & sync_ledger.py)"]
    end

    UI -->|"Commands (mpsc/tokio)"| Core
    Core -->|"Events / Progress"| UI
    CLI --> Core
    Pipe --> YTDLP
    YTDLP --> FFMPEG
    Sync --> YTDLP
```

### Cargo Workspace Layout (All New Files Under `rust/`)

No existing Python files are modified or deleted during the experimental port.

```text
rust/
├── Cargo.toml                         # Workspace root (shared deps, version = "1.8.2", LTO release profile)
├── Cargo.lock
├── crates/
│   ├── archiver-core/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── config.rs              # Settings (settings.json schema parity) + ia.ini parser/writer
│   │       ├── ledger.rs              # Friendly ledger presets, append/read, safe delete, normalize_title
│   │       ├── history.rs             # archive_history.log read/write/dedup/sort
│   │       ├── cache.rs               # archive_tags_cache.json load/save/enrich
│   │       ├── metadata_io.rs         # CSV/JSON/TXT export + BOM-aware import + diff builder
│   │       ├── ia_client.rs           # Archive.org auth, check_auth, scrape, IAS3 upload, JSON-Patch
│   │       ├── wayback.rs             # Wikipedia HTML parser, live probe, availability API, SPN queue
│   │       ├── updater.rs             # GitHub Releases/Tags/Commits + SHA-256 + Windows exe swap
│   │       ├── sidecar.rs             # Resolve yt-dlp.exe / ffmpeg.exe / node, CREATE_NO_WINDOW spawn
│   │       ├── pipeline.rs            # Start/Pause/Stop/Cooldown/Retry/Duplicate-check state machine
│   │       ├── sync_tools.rs          # Optional port of advanced_sync.py + sync_ledger.py (similar crate)
│   │       └── platform.rs            # SetThreadExecutionState, FlashWindowEx, open file/URL
│   ├── archiver-gui/
│   │   ├── Cargo.toml                 # #![windows_subsystem = "windows"] in release
│   │   └── src/
│   │       ├── main.rs
│   │       ├── app.rs                 # App shell, header bar, theme toggle, event pump
│   │       ├── tab_youtube.rs         # Tab 1: Config form, controls, elapsed timer, logs, history
│   │       ├── tab_wayback.rs         # Tab 2: Wiki input, SPN flags, URL pills
│   │       ├── tab_metadata.rs        # Tab 3: Search, sortable checkbox table, bulk edit, import/export
│   │       ├── dialog_ia_setup.rs     # IA S3 keys & login modal
│   │       ├── dialog_preview.rs      # Batch import diff preview modal
│   │       └── dialog_updater.rs      # Version & update manager modal
│   └── archiver-cli/                  # Optional CLI wrapper (sync-ledger, doctor/check-sidecars)
│       ├── Cargo.toml
│       └── src/main.rs
└── tests/
    └── fixtures/                      # Copied/synthetic JSON/CSV/ledger/history/ia.ini test fixtures
```

### Root Repo Additions (Minimal)
#### [MODIFY] `.gitignore`
Append `rust/target/`, `*.pdb`, and build artifact ignores so compiled Rust outputs never pollute git.

### Dependency Mapping (Python -> Rust Crates)

| Python Dependency | Rust Crate(s) | Purpose |
| :--- | :--- | :--- |
| `requests` 2.34.2 | `reqwest` (`rustls-tls`, `json`, `stream`, `query`) | Async HTTPS client (no OpenSSL build hassle on Windows!) |
| `beautifulsoup4` 4.15.0 | `scraper` | CSS selector parsing (`ol.references a.external`, `#bodyContent a.external`) |
| `csv` / `json` | `csv`, `serde`, `serde_json` | BOM-safe CSV/JSON export & import (`\u{feff}` strip/prepend) |
| `unicodedata` + `re` | `unicode-normalization`, `regex` | `normalize_title()` NFKD ASCII fold + ID/URL extraction |
| `difflib.SequenceMatcher` | `similar` | Fuzzy title matching for `sync_ledger` utility |
| `threading` / `queue` | `tokio` (`rt-multi-thread`, `process`, `sync`, `time`, `fs`) | Non-blocking downloads, uploads, SPN queue, cancellation tokens (`tokio_util::sync::CancellationToken`) |
| `configparser` (`ia.ini`) | `rust-ini` | Read/merge/write `ia.ini` preserving custom sections |
| `ctypes.windll` | `windows-sys` (`Win32_System_Power`, `Win32_UI_WindowsAndMessaging`) | `SetThreadExecutionState` + `FlashWindowEx` |
| `os.startfile` / `webbrowser.open` | `open` | Open active ledger, `settings.json`, browser URLs |
| `tkinter` + `sv-ttk` | `eframe` + `egui_extras` *(or Tauri v2)* | Desktop GUI + light/dark theme |
| `yt-dlp` / `imageio-ffmpeg` | External `yt-dlp.exe` / `ffmpeg.exe` | Managed sidecars spawned via `tokio::process::Command` with `creation_flags(0x08000000)` |
| Tests (none exist today) | `wiremock`, `tempfile`, `insta` | Mock IA/Wayback/GitHub HTTP servers, temp filesystem isolation |

### Core Crate Interfaces Sketch (`archiver-core`)

```rust
// Clean UI-agnostic event/command boundary so egui or Tauri can plug into the exact same core.
pub enum PipelineCommand {
    Start(PipelineConfig),
    Pause,
    Resume,
    Stop,
}

pub enum AppEvent {
    Log(String),
    HistoryUpdated,
    MetadataCacheUpdated,
    UploadTimestampUpdated { epoch_secs: u64, is_remote: bool },
    WaybackPillUpdated { url: String, state: WaybackState },
    MetaJobProgress { done: usize, total: usize, status: String },
    MetaRowStatus { identifier: String, status: String },
    MetaRowUpdated { identifier: String, patch: MetadataPatch },
    AlertFlash,
    PipelineFinished,
}

// IAS3 header encoding helper for Spanish/Unicode metadata (e.g., "Línea Roca", "España").
pub fn encode_ia_meta_value(raw: &str) -> String {
    if raw.is_ascii() && !raw.contains('\n') && !raw.contains('\r') {
        raw.to_string()
    } else {
        format!("uri({})", urlencoding::encode(raw))
    }
}
```

---

## Phased Implementation Roadmap

### Phase 0 — Tooling & Golden Fixtures
- Install `rustup` (`x86_64-pc-windows-msvc`) + VS C++ Build Tools + verify `cargo --version`.
- Confirm sidecar strategy (`yt-dlp.exe`, `ffmpeg.exe`, optional `node`).
- Generate synthetic/sanitized golden test fixtures in `rust/tests/fixtures/` matching real schemas: `settings.json`, `archive.txt`, `archive_history.log`, `archive_tags_cache.json`, UTF-8 BOM CSV (with accents like `Constitución`, `Línea Roca`), JSON export, and mock `ia.ini`.

### Phase 1 — `archiver-core` Local Data & Format Layer
- Implement `config.rs`, `ledger.rs`, `history.rs`, `cache.rs`, `metadata_io.rs`, `platform.rs`.
- Guarantee **byte-level / schema-level round-trip compatibility** with existing Python files (UTF-8 BOM on CSV/JSON/TXT exports, BOM stripping on imports, case-insensitive header lookup, `id` vs `identifier` alias, unordered tag-set diffing, `archive_history.log` pipe-delimited format, mixed-case video ID preservation).
- Write unit tests for every edge case (accented characters, Excel BOM, `null` JSON fields, duplicate title normalization, empty tags clear confirmation).

### Phase 2 — Network Clients (IA, Wayback, Wikipedia, GitHub)
- Implement `ia_client.rs`, `wayback.rs`, `updater.rs`.
- Verify every endpoint against `wiremock` integration tests:
  - `xauthn` login success / `account_not_found` / `account_bad_password`
  - `check_auth=1` username resolution
  - `services/search/v1/scrape` multi-page cursor pagination
  - IAS3 streaming `PUT` with ASCII + Unicode `uri(...)` headers + indexed `subject` headers + `429`/throttle detection
  - Metadata API draft-02 JSON-Patch (`add`, `replace`, `remove` via `REMOVE_TAG`, `priority=-5`, `429`/`503` exponential backoff)
  - Wikipedia extraction (`ol.references a.external` + `#bodyContent a.external`, `archive.org` exclusion)
  - Wayback availability (properly URL-encoded) + SPN POST/poll/429
  - GitHub Releases/Tags/Commits + SHA-256 verification & Windows exe-swap helper

### Phase 3 — Sidecar Runner & Archival Pipeline State Machine
- Implement `sidecar.rs` (lookup order: app `bin/` -> `PATH` -> Python `Scripts/` fallback during transition) and `pipeline.rs`.
- Port full loop: pause/resume/stop responsiveness (instant process kill on Stop!), `.yt_archive_temp` cleanup, `temp_archive.txt` clone, `yt-dlp` format map + cookies + `--js-runtimes node` + diagnostics, duplicate detection, remote cooldown sync, retry backoff, sleep prevention guard (RAII Drop so sleep lock is **always** released even on panic/early return!).
- Optional: port `sync_tools.rs` (`advanced_sync.py` + `sync_ledger.py`) into `archiver-cli`.

### Phase 4 — Desktop GUI (`archiver-gui`)
- Implement using chosen framework (Option A `egui` or Option B Tauri v2).
- Build header bar + Dark/Light theme, all 3 tabs, and all 3 modals (`IA Account Setup`, `Batch Import Diff Preview`, `Version & Update Manager`).
- Keep **zero blocking I/O on the UI thread** — all work communicates via `tokio` channels to avoid freezing (also improves on Tkinter responsiveness!).

### Phase 5 — Parity Verification, Packaging & Release Strategy
- Run automated suite (`cargo test --workspace`) + `cargo clippy -- -D warnings`.
- Perform side-by-side manual parity checklist against the Python app using a **scratch folder copy** and a **single test YouTube video**.
- Build release artifact (`cargo build --release`), measure binary size, startup time, RAM, and test portable launch with no Python installed.
- Update `auto_changelog.py` (or add `cargo` version bump helper) if/when you decide to merge to `main`.

---

## Risk Register

| Risk | Likelihood | Impact | Mitigation |
| :--- | :---: | :---: | :--- |
| **IAS3 upload header / Unicode mismatch** causing rejected uploads or garbled Spanish metadata | Medium | High | Test `uri(...)` encoding + indexed `x-archive-metaXX-subject` against a real scratch IA test item before trusting batch runs |
| **Metadata Write API JSON-Patch edge cases** (draft-02 vs RFC-6902) | Medium | Medium | Mirror `internetarchive` 5.11.1 `MetadataPreparedRequest` semantics exactly + verify single-tag vs array-tag `subject` payloads with `wiremock` and 1 live test item |
| **Windows Defender false positives** on unsigned Rust `.exe` + self-updater rename/swap | Medium | Medium | Test locally first; document code-signing / SHA-256 verification; optionally defer self-updater swap until release automation exists |
| **YouTube cookie/EJS breakage** (Chrome 127+ App-Bound Encryption, `yt-dlp` updates) | High (ongoing) | Medium | Keep `yt-dlp` decoupled as replaceable sidecar so users can update `yt-dlp -U` independently without rebuilding Rust |
| **GUI table UX regressions** (Tkinter `Treeview` selection/Space/double-click/sort/scroll quirks) | Medium | Medium | Define explicit interaction tests for click-checkbox, Shift/Ctrl range, Space toggle, header toggle-all, Creator sort, double-click load, and live search filtering |
| **Feature drift** while `main` continues evolving on Python | Medium | Low | Freeze baseline at `v1.8.2` (`6915072`) during the port, then cherry-pick any new `main` commits once parity milestone passes |

---

## Verification Plan

### Automated Tests (Zero Risk to Live Account/Files)
Once the Rust workspace is scaffolded:
- `cargo fmt --check` — formatting gate
- `cargo clippy --workspace --all-targets -- -D warnings` — lint gate
- `cargo test --workspace` — covers:
  - `normalize_title()` parity with Python (`NFKD`, accents, punctuation)
  - `settings.json`, `ia.ini` (preserve unknown keys, env/XDG fallback order), `archive_history.log` dedup (preferring mixed-case/`_`), `archive_tags_cache.json`
  - CSV/JSON/TXT export BOM presence (`\xef\xbb\xbf`), BOM-tolerant import, Excel case-insensitive columns, `id`/`identifier` alias, unordered tag-set diff, `null` handling
  - `wiremock` HTTP tests for IA `xauthn`, `check_auth`, `scrape` cursor pagination, IAS3 `PUT` (ASCII + UTF-8 Spanish tags), Metadata API JSON-Patch + `429`/`503` backoff, Wayback unencoded-safe URLs + SPN poll + `429`, Wikipedia HTML fixture selector parsing, GitHub updater JSON + SHA-256 mismatch rejection
  - Pipeline state machine tests using a fake stub `yt-dlp` script in `tempfile`: pause/resume, mid-run stop kills child, duplicate consolidation skips upload, exponential backoff math, RAII sleep-lock cleanup

### Manual Verification (Side-by-Side Parity Checklist)
Using a **temporary directory** containing copies of `settings.json` / ledger / history / cache (never live data until verified):
1. **Cold launch**: Window geometry, Dark Mode toggle persistence, `IA Account Setup` status banner, startup GitHub update check badge.
2. **File compatibility**: Open files written by Python v1.8.2 in Rust, then re-open files written by Rust in Python v1.8.2 — verify zero schema drift or corrupted BOM/UTF-8.
3. **Tab 1 (YouTube)**: Save/rename/delete URL preset, ledger create/choose/rename/remove (test cancel on delete physical file!), run 1 short Creative Commons / owned test video with `Keep local files` on and off, test Pause/Resume/Stop mid-download, verify sleep prevention active during run (`powercfg /requests`) and cleared after Stop, verify `Archive History` sync and clickable cloud cooldown timer (`☁`).
4. **Tab 2 (Wayback)**: Fetch a real Wikipedia article, confirm `[DEAD]` badge + availability dates on URLs containing `&`/`#`, archive 1 link with SPN queue + cooldown, confirm readonly output URL field and Retry on failure.
5. **Tab 3 (Metadata Editor)**: Live search across all 5 fields, Source filter, sort every column including **Creator**, Space toggle, Shift/Ctrl multi-select, double-click load, Export CSV -> open in Microsoft Excel (confirm accents display cleanly) -> re-import modified CSV -> verify Preview Diff dialog -> apply to **1 test item** -> confirm in `metadata_edits.log` and on Archive.org.
6. **Updater Dialog**: Verify listing Releases/Tags/Commits and notes rendering; confirm rollback button state with and without `.exe.bak`.
7. **Zero-Python check**: Run release `.exe` from a clean `PATH` without Python (only `yt-dlp.exe` + `ffmpeg.exe` sidecars present).

### Rough Effort Estimate (Full Parity, Single Developer / Agent-Assisted)
- **Phase 0–1** (Toolchain + core data/BOM/ledger/cache): ~1 session
- **Phase 2** (IA/Wayback/Wiki/GitHub HTTP + mock tests): ~1–2 sessions
- **Phase 3** (Sidecar runner + pipeline + Win32 RAII): ~1 session
- **Phase 4** (Full 3-tab GUI + 3 modals): ~2–3 sessions (`egui`) or ~2 sessions (Tauri v2)
- **Phase 5** (Live test-item parity, packaging, release updater): ~1 session

> [!NOTE]
> Once you review the open questions above (especially **GUI Framework**, **Sidecar bundling**, **Updater**, and **Data directory**), I will lock the exact choices into this plan and execute Phase 0–1 inside the isolated experimental branch.
