use crate::cache::{load_metadata_cache, save_metadata_cache, CachedItem, MetadataCache};
use crate::config::{AppPaths, IaCredentials};
use crate::history::{append_history_entry, format_epoch_local, last_local_upload_time, HistoryEntry};
use crate::ia_client::{
    build_ia_upload_request_filename, calc_meta_backoff_secs, calc_upload_backoff_secs, IaClient,
    UploadRequest,
};
use crate::ledger::{append_ledger_entry, clone_ledger_to_temp, normalize_title, sanitize_identifier};
use crate::metadata_io::{append_metadata_audit_log, ImportJob};
use crate::platform::SleepGuard;
use crate::sidecar::{build_ytdlp_command, detect_ytdlp_diagnostic, parse_ytdlp_progress};
use crate::AppEvent;
use chrono::Utc;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock,
};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub struct PipelineConfig {
    pub url: String,
    pub tags_str: String,
    pub max_resolution: String,
    pub base_dir: PathBuf,
    pub keep_files: bool,
    pub prevent_sleep: bool,
    pub delay_minutes: u64,
    pub rapid_mode: bool,
    pub content_type_label: String,
    pub lang_code: Option<String>,
    pub reverse_playlist: bool,
    pub cookies_input: String,
    pub active_ledger_path: PathBuf,
    pub active_ledger_name: String,
    pub ytdlp_path: PathBuf,
    pub ffmpeg_path: Option<PathBuf>,
    pub js_runtime: Option<(&'static str, PathBuf)>,
    pub creds: IaCredentials,
    pub uploader_email: String,
}

#[derive(Clone)]
pub struct PipelineControl {
    pub cancel: CancellationToken,
    pub paused_tx: watch::Sender<bool>,
}

/// Shared mutex preventing concurrent Bulk Overwrite & Batch Import jobs (fixes Python Bug #4).
#[derive(Clone, Default)]
pub struct MetaJobGuard {
    running: Arc<AtomicBool>,
}

/// RAII lease that always clears `MetaJobGuard` when dropped (even on panic or abort).
pub struct MetaJobLease {
    running: Arc<AtomicBool>,
}

impl Drop for MetaJobLease {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
    }
}

impl MetaJobGuard {
    pub fn try_acquire(&self) -> bool {
        self.running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
    pub fn lease(&self) -> MetaJobLease {
        MetaJobLease {
            running: Arc::clone(&self.running),
        }
    }
    pub fn release(&self) {
        self.running.store(false, Ordering::SeqCst);
    }
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
}

async fn wait_if_paused(
    paused_rx: &mut watch::Receiver<bool>,
    cancel: &CancellationToken,
    tx: &mpsc::UnboundedSender<AppEvent>,
) -> bool {
    if *paused_rx.borrow() {
        let _ = tx.send(AppEvent::Log("[PAUSED] Waiting for Resume...".into()));
        while *paused_rx.borrow() {
            tokio::select! {
                _ = cancel.cancelled() => return false,
                res = paused_rx.changed() => {
                    if res.is_err() {
                        return false;
                    }
                }
            }
        }
    }
    !cancel.is_cancelled()
}

#[allow(clippy::too_many_arguments)]
pub async fn run_archival_pipeline(
    cfg: PipelineConfig,
    paths: AppPaths,
    ia: IaClient,
    cache_arc: Arc<Mutex<MetadataCache>>,
    remote_ts_arc: Arc<Mutex<f64>>,
    mut paused_rx: watch::Receiver<bool>,
    cancel: CancellationToken,
    tx: mpsc::UnboundedSender<AppEvent>,
) {
    let _sleep_guard = SleepGuard::acquire(cfg.prevent_sleep);
    let temp_dir = cfg.base_dir.join(".yt_archive_temp");
    if let Err(e) = fs::create_dir_all(&temp_dir) {
        let _ = tx.send(AppEvent::Log(format!("Error creating temp dir: {e}")));
        let _ = tx.send(AppEvent::PipelineFinished);
        return;
    }

    let temp_archive = paths.temp_archive_path();
    let mut artificial_last_upload = 0.0_f64;
    let mut retry_cooldown_until = 0.0_f64;

    loop {
        if cancel.is_cancelled() || !wait_if_paused(&mut paused_rx, &cancel, &tx).await {
            break;
        }

        let _ = tx.send(AppEvent::Log("\n--- Starting yt-dlp to fetch the next video ---".into()));
        clean_dir_contents(&temp_dir, &tx);

        if let Err(e) = clone_ledger_to_temp(&cfg.active_ledger_path, &temp_archive) {
            let _ = tx.send(AppEvent::Log(format!(
                "Error: Could not prepare temp ledger: {e}. Stopping to avoid running on a stale archive list."
            )));
            let _ = tx.send(AppEvent::AlertFlash);
            break;
        }

        let js_ref = cfg.js_runtime.as_ref().map(|(n, p)| (*n, p.as_path()));
        let mut cmd = build_ytdlp_command(
            &cfg.ytdlp_path,
            cfg.ffmpeg_path.as_deref(),
            &temp_archive,
            &temp_dir,
            &cfg.max_resolution,
            cfg.reverse_playlist,
            &cfg.cookies_input,
            js_ref,
            &cfg.url,
        );

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(AppEvent::Log(format!("Error running yt-dlp: {e}")));
                let _ = tx.send(AppEvent::AlertFlash);
                break;
            }
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let tx_out = tx.clone();
        let ct_out = cfg.content_type_label.clone();
        let out_task = tokio::spawn(async move {
            if let Some(s) = stdout {
                let mut lines = BufReader::new(s).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let clean = line.trim();
                    let _ = tx_out.send(AppEvent::Log(format!("[yt-dlp] {clean}")));
                    if let Some((curr, total)) = parse_ytdlp_progress(clean) {
                        let mut label = format!("{curr}/{total} for channel/playlist");
                        if !ct_out.is_empty() && ct_out != "All / Default" {
                            label.push_str(&format!(" ({ct_out})"));
                        }
                        let _ = tx_out.send(AppEvent::PipelineProgress(label));
                    }
                    if let Some(diag) = detect_ytdlp_diagnostic(clean) {
                        let _ = tx_out.send(AppEvent::Log(format!("\n{diag}\n")));
                    }
                }
            }
        });
        let tx_err = tx.clone();
        let ct_err = cfg.content_type_label.clone();
        let err_task = tokio::spawn(async move {
            if let Some(s) = stderr {
                let mut lines = BufReader::new(s).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let clean = line.trim();
                    if !clean.is_empty() {
                        let _ = tx_err.send(AppEvent::Log(format!("[yt-dlp] {clean}")));
                        if let Some((curr, total)) = parse_ytdlp_progress(clean) {
                            let mut label = format!("{curr}/{total} for channel/playlist");
                            if !ct_err.is_empty() && ct_err != "All / Default" {
                                label.push_str(&format!(" ({ct_err})"));
                            }
                            let _ = tx_err.send(AppEvent::PipelineProgress(label));
                        }
                        if let Some(diag) = detect_ytdlp_diagnostic(clean) {
                            let _ = tx_err.send(AppEvent::Log(format!("\n{diag}\n")));
                        }
                    }
                }
            }
        });

        tokio::select! {
            _ = cancel.cancelled() => {
                #[cfg(windows)]
                if let Some(pid) = child.id() {
                    use std::os::windows::process::CommandExt;
                    let _ = std::process::Command::new("taskkill")
                        .args(["/F", "/T", "/PID", &pid.to_string()])
                        .creation_flags(crate::sidecar::CREATE_NO_WINDOW)
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
                let _ = child.kill().await;
                let _ = tx.send(AppEvent::Log("yt-dlp terminated by user.".into()));
                break;
            }
            _ = child.wait() => {}
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), out_task).await;
        let _ = tokio::time::timeout(Duration::from_secs(3), err_task).await;

        if cancel.is_cancelled() {
            break;
        }

        // Locate .info.json
        let info_file = find_info_json(&temp_dir);
        let Some(info_path) = info_file else {
            let _ = tx.send(AppEvent::Log(
                "\nNo new videos found, or yt-dlp finished. The playlist may be fully archived.".into(),
            ));
            break;
        };

        let info: Value = match fs::read_to_string(&info_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
        {
            Some(v) => v,
            None => {
                let _ = tx.send(AppEvent::Log("Error parsing metadata JSON.".into()));
                let _ = tx.send(AppEvent::AlertFlash);
                break;
            }
        };

        let title = info.get("title").and_then(Value::as_str).unwrap_or("Unknown_Title").to_string();
        let description = info.get("description").and_then(Value::as_str).unwrap_or("").to_string();
        let uploader = info.get("uploader").and_then(Value::as_str).unwrap_or("Unknown_Uploader").to_string();
        let raw_date = info.get("upload_date").and_then(Value::as_str).unwrap_or("19700101");
        let upload_date = if raw_date.len() == 8 && raw_date.chars().all(|c| c.is_ascii_digit()) {
            format!("{}-{}-{}", &raw_date[0..4], &raw_date[4..6], &raw_date[6..8])
        } else {
            raw_date.to_string()
        };
        let video_id = info.get("id").and_then(Value::as_str).unwrap_or("Unknown_ID").to_string();

        // Find downloaded media file (FIXES Python Bug #1: never calls missing `remove_from_archive`!)
        let Some(video_file) = find_video_file(&temp_dir) else {
            let _ = tx.send(AppEvent::Log(format!(
                "Error: Metadata found for '{title}' ({video_id}), but video file is missing. Stopping safely without modifying ledger."
            )));
            let _ = tx.send(AppEvent::AlertFlash);
            break;
        };

        let target_ident = sanitize_identifier(&video_id);
        let duplicate_desc = {
            let cache = cache_arc.lock().unwrap();
            find_duplicate_match(&cache, &target_ident, &title)
        };

        if let Some(match_desc) = duplicate_desc {
            let _ = tx.send(AppEvent::Log(format!(
                "\n[Duplicate Prevention] '{title}' is already archived on your account ({match_desc})."
            )));
            let ledger_base = cfg
                .active_ledger_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "archive.txt".into());
            let _ = tx.send(AppEvent::Log(format!(
                "Recording to local ledger '{}' ({ledger_base}) to skip on future runs...",
                cfg.active_ledger_name
            )));
            if let Err(e) = append_ledger_entry(&cfg.active_ledger_path, &title, &video_id, "Account-consolidated") {
                let _ = tx.send(AppEvent::Log(format!(
                    "Error: Could not update ledger ({e}). Stopping to prevent re-downloading this duplicate."
                )));
                let _ = tx.send(AppEvent::AlertFlash);
                break;
            }
            // Do NOT call record_upload here: zero bytes were uploaded, so we must not trigger
            // a full upload cooldown or overwrite existing cache/history metadata.
            clean_dir_contents(&temp_dir, &tx);
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
            continue;
        }

        if !wait_if_paused(&mut paused_rx, &cancel, &tx).await {
            break;
        }

        let _ = tx.send(AppEvent::Log(format!("\nMetadata parsed for '{title}'.")));

        let tags: Vec<String> = cfg
            .tags_str
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();

        let mut upload_success = false;
        let max_attempts = 3usize;

        for attempt in 0..max_attempts {
            if cancel.is_cancelled() || !wait_if_paused(&mut paused_rx, &cancel, &tx).await {
                break;
            }

            if attempt == 0 {
                let _ = tx.send(AppEvent::Log(
                    "Syncing upload cooldown with Archive.org account across devices...".into(),
                ));
                if let Some(ts) = fetch_latest_remote_upload_ts(&ia, &cfg.creds, &cfg.uploader_email).await {
                    let mut r = remote_ts_arc.lock().unwrap();
                    if ts > *r {
                        *r = ts;
                        let _ = tx.send(AppEvent::UploadTimestampUpdated {
                            epoch_secs: ts,
                            is_remote: true,
                        });
                    }
                }
            }

            // Rate-limit wait loop
            let mut aborted_wait = false;
            loop {
                if cancel.is_cancelled() || !wait_if_paused(&mut paused_rx, &cancel, &tx).await {
                    aborted_wait = true;
                    break;
                }
                let now = Utc::now().timestamp() as f64;
                let local_last = last_local_upload_time(&paths.history_log_path());
                let remote_last = *remote_ts_arc.lock().unwrap();
                let last_upload = local_last.max(remote_last).max(artificial_last_upload);
                let standard_wait = (cfg.delay_minutes as f64 * 60.0) - (now - last_upload);
                let backoff_wait = retry_cooldown_until - now;
                let wait_needed = standard_wait.max(backoff_wait);
                if wait_needed <= 0.0 {
                    break;
                }
                let secs = wait_needed as i64;
                if secs % 60 == 0 || secs <= 10 {
                    let _ = tx.send(AppEvent::Log(format!(
                        "--- Enforcing rate limit: Waiting {secs}s before upload is permitted ---"
                    )));
                }
                tokio::select! {
                    _ = cancel.cancelled() => {
                        aborted_wait = true;
                        break;
                    }
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
            }
            if aborted_wait || cancel.is_cancelled() {
                break;
            }

            let _ = tx.send(AppEvent::Log(format!(
                "--- Starting IA S3 upload for identifier: {target_ident} (Attempt {}/{max_attempts}) ---",
                attempt + 1
            )));

            let upload_req = UploadRequest {
                identifier: target_ident.clone(),
                file_path: video_file.clone(),
                remote_filename: build_ia_upload_request_filename(&video_file),
                title: title.clone(),
                description: description.clone(),
                creator: uploader.clone(),
                date: upload_date.clone(),
                tags: tags.clone(),
                language: cfg.lang_code.clone(),
                rapid_mode: cfg.rapid_mode,
            };

            let res = tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = tx.send(AppEvent::Log("IA upload terminated by user.".into()));
                    break;
                }
                r = ia.upload_file_s3(&cfg.creds, &upload_req) => r,
            };

            match res {
                Ok(out) => {
                    if out.hit_rate_limit {
                        let _ = tx.send(AppEvent::Log(
                            "\n[WARNING] Internet Archive S3 write rate limit or throttling detected.".into(),
                        ));
                    }
                    if out.status.is_success() {
                        upload_success = true;
                        retry_cooldown_until = 0.0;
                        if let Err(e) = append_ledger_entry(&cfg.active_ledger_path, &title, &video_id, "Archived") {
                            let _ = tx.send(AppEvent::Log(format!("Warning: Could not update ledger: {e}")));
                        }
                        record_upload(
                            &paths,
                            &cache_arc,
                            &remote_ts_arc,
                            &video_id,
                            &title,
                            &cfg.tags_str,
                            cfg.lang_code.as_deref(),
                            &cfg.active_ledger_name,
                            &uploader,
                            cfg.rapid_mode,
                            &tx,
                        );
                        break;
                    } else {
                        let code = out.status.as_u16();
                        let snippet: String = out.body.chars().take(160).collect();
                        let _ = tx.send(AppEvent::Log(format!(
                            "\n[ERROR] IA upload failed with HTTP {code}: {snippet}"
                        )));
                        let _ = tx.send(AppEvent::AlertFlash);
                        let is_permanent_4xx = matches!(code, 400 | 401 | 403 | 404);
                        if is_permanent_4xx {
                            let _ = tx.send(AppEvent::Log(
                                "Permanent client/auth error detected (no retry). Stopping pipeline.".into(),
                            ));
                            break;
                        }
                        if attempt < max_attempts - 1 {
                            let backoff_secs = calc_upload_backoff_secs(cfg.delay_minutes, attempt);
                            let now = Utc::now().timestamp() as f64;
                            retry_cooldown_until = now + backoff_secs as f64;
                            artificial_last_upload = now;
                            let _ = tx.send(AppEvent::Log(format!(
                                "Applying exponential backoff cooldown (attempt {}/{max_attempts}): waiting {}m {}s before retrying...",
                                attempt + 1,
                                backoff_secs / 60,
                                backoff_secs % 60
                            )));
                        } else {
                            let _ = tx.send(AppEvent::Log(
                                "Max retries reached. Stopping pipeline to prevent hard ban.".into(),
                            ));
                            break;
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::Log(format!("Error running IA upload: {e}")));
                    let _ = tx.send(AppEvent::AlertFlash);
                    break;
                }
            }
        }

        if cancel.is_cancelled() || !upload_success {
            break;
        }

        if cfg.keep_files {
            let _ = tx.send(AppEvent::Log(format!(
                "\nUpload confirmed. Moving video to {}...",
                cfg.base_dir.display()
            )));
            if let Some(fname) = video_file.file_name() {
                let dest = cfg.base_dir.join(fname);
                if fs::rename(&video_file, &dest).is_err()
                    && let Err(e) = fs::copy(&video_file, &dest) {
                        let _ = tx.send(AppEvent::Log(format!("Warning: Could not move file: {e}")));
                    }
            }
        } else {
            let _ = tx.send(AppEvent::Log(
                "\nUpload confirmed successful. Cleaning up temp files...".into(),
            ));
        }
        clean_dir_contents(&temp_dir, &tx);
    }

    let _ = tx.send(AppEvent::Log("\n=== Archival Pipeline Finished/Stopped ===".into()));
    let _ = tx.send(AppEvent::PipelineFinished);
}

pub async fn fetch_latest_remote_upload_ts(
    ia: &IaClient,
    creds: &IaCredentials,
    uploader_hint: &str,
) -> Option<f64> {
    let username = if !uploader_hint.trim().is_empty() {
        uploader_hint.trim().to_string()
    } else if creds.has_s3_keys() {
        ia.get_username(creds).await.ok()?
    } else {
        creds.fallback_username()?
    };
    if username.is_empty() {
        return None;
    }
    let escaped_user = username.replace('\\', "\\\\").replace('"', "\\\"");
    let query = format!("uploader:\"{escaped_user}\"");
    let (_, items) = ia
        .search_items_scrape(
            &query,
            &["identifier", "addeddate", "publicdate"],
            &["addeddate desc"],
            Some(1),
            Some(creds),
            |_, _| {},
        )
        .await
        .ok()?;
    let item = items.first()?;
    let raw = crate::cache::value_to_single_string(
        item.get("addeddate").or_else(|| item.get("publicdate")),
    );
    let ts = crate::history::parse_ia_date(&raw);
    if ts > 0.0 { Some(ts) } else { None }
}

fn find_duplicate_match(cache: &MetadataCache, target_ident: &str, title: &str) -> Option<String> {
    if cache.contains_key(target_ident) {
        return Some(format!("account item '{target_ident}'"));
    }
    let clean_curr = normalize_title(title);
    if !clean_curr.is_empty() {
        for (c_ident, c_item) in cache {
            if normalize_title(&c_item.title) == clean_curr {
                return Some(format!("pre-existing archive '{c_ident}' ('{}')", c_item.title));
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn record_upload(
    paths: &AppPaths,
    cache_arc: &Arc<Mutex<MetadataCache>>,
    remote_ts_arc: &Arc<Mutex<f64>>,
    video_id: &str,
    title: &str,
    tags_str: &str,
    lang_code: Option<&str>,
    ledger_name: &str,
    creator: &str,
    rapid_mode: bool,
    tx: &mpsc::UnboundedSender<AppEvent>,
) {
    let now = Utc::now().timestamp() as f64;
    let date_str = format_epoch_local(now);
    let ledger_label = if ledger_name.trim().is_empty() {
        "Main Archive"
    } else {
        ledger_name.trim()
    };
    {
        let mut r = remote_ts_arc.lock().unwrap();
        *r = now;
    }
    let entry = HistoryEntry {
        date_str: date_str.clone(),
        ts: now,
        vid: video_id.to_string(),
        title: title.to_string(),
        ledger: ledger_label.to_string(),
    };
    if let Err(e) = append_history_entry(&paths.history_log_path(), &entry) {
        let _ = tx.send(AppEvent::Log(format!("[History] Warning: Could not write history: {e}")));
    } else {
        let _ = tx.send(AppEvent::Log(format!(
            "[History] Recorded successful upload to archive_history.log (Ledger: {ledger_label})"
        )));
    }
    let ident = sanitize_identifier(video_id);
    let tags: Vec<String> = tags_str
        .split(',')
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    {
        let mut cache = cache_arc.lock().unwrap();
        cache.insert(
            ident.clone(),
            CachedItem {
                identifier: ident,
                video_id: video_id.to_string(),
                title: title.to_string(),
                tags,
                language: lang_code.unwrap_or("").to_string(),
                date: date_str.clone(),
                source: "app".to_string(),
                ledger: ledger_label.to_string(),
                creator: creator.to_string(),
                derivation_pending: rapid_mode,
                derivation_state: Some(
                    if rapid_mode { "needs_derivation" } else { "derived" }.to_string(),
                ),
                last_updated: date_str,
            },
        );
        let _ = save_metadata_cache(&paths.metadata_cache_path(), &cache);
    }
    let _ = tx.send(AppEvent::UploadTimestampUpdated {
        epoch_secs: now,
        is_remote: false,
    });
    let _ = tx.send(AppEvent::HistoryUpdated);
    let _ = tx.send(AppEvent::MetadataCacheUpdated);
}

fn find_info_json(dir: &Path) -> Option<PathBuf> {
    fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let p = e.path();
        if p.file_name()?.to_string_lossy().ends_with(".info.json") {
            Some(p)
        } else {
            None
        }
    })
}

fn is_ignored_temp_file(name_lower: &str) -> bool {
    const IGNORED_EXTS: &[&str] = &[
        ".json",
        ".description",
        ".part",
        ".ytdl",
        ".temp",
        ".tmp",
        ".aria2",
        ".jpg",
        ".jpeg",
        ".png",
        ".webp",
        ".vtt",
        ".srt",
        ".ass",
        ".lrc",
        ".txt",
    ];
    if IGNORED_EXTS.iter().any(|ext| name_lower.ends_with(ext)) {
        return true;
    }
    // Skip unmerged single-stream fragments emitted by yt-dlp (e.g., video.f137.mp4, audio.f251.webm).
    static FRAG_RE: OnceLock<Regex> = OnceLock::new();
    let re = FRAG_RE.get_or_init(|| Regex::new(r"\.f\d+\.[a-z0-9]+$").unwrap());
    re.is_match(name_lower)
}

fn find_video_file(dir: &Path) -> Option<PathBuf> {
    const VIDEO_EXTS: &[&str] = &[
        ".mp4", ".mkv", ".webm", ".mov", ".avi", ".flv", ".m4v", ".ts", ".mpeg", ".mpg", ".ogv",
        ".3gp",
    ];
    let mut fallback: Option<PathBuf> = None;
    for e in fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if !p.is_file() {
            continue;
        }
        let Some(name) = p.file_name().map(|n| n.to_string_lossy().to_lowercase()) else {
            continue;
        };
        if is_ignored_temp_file(&name) {
            continue;
        }
        if VIDEO_EXTS.iter().any(|ext| name.ends_with(ext)) {
            return Some(p);
        }
        if fallback.is_none() {
            fallback = Some(p);
        }
    }
    fallback
}

fn clean_dir_contents(dir: &Path, tx: &mpsc::UnboundedSender<AppEvent>) {
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_file()
                && let Err(err) = fs::remove_file(&p) {
                    let _ = tx.send(AppEvent::Log(format!(
                        "Warning: Could not remove {}: {err}",
                        p.display()
                    )));
                }
        }
    }
}

/// Shared worker for BOTH Bulk Overwrite and Batch Import (fixes Python Bug #4:
/// enforces `MetaJobGuard` AND applies consistent 1.5s courtesy delay on both paths).
#[allow(clippy::too_many_arguments)]
pub async fn run_metadata_jobs(
    jobs: Vec<ImportJob>,
    audit_label: &str,
    paths: AppPaths,
    ia: IaClient,
    creds: IaCredentials,
    cache_arc: Arc<Mutex<MetadataCache>>,
    guard: MetaJobGuard,
    cancel: CancellationToken,
    tx: mpsc::UnboundedSender<AppEvent>,
) {
    let _lease = guard.lease();
    let total = jobs.len();
    let mut success_count = 0usize;
    let mut fail_count = 0usize;
    let audit_path = paths.metadata_edits_log_path();

    for (idx, job) in jobs.iter().enumerate() {
        if cancel.is_cancelled() {
            break;
        }
        let ident = &job.identifier;
        let (title, old_tags, old_lang, old_title) = {
            let cache = cache_arc.lock().unwrap();
            let c = cache.get(ident);
            (
                c.map(|x| x.title.clone()).unwrap_or_else(|| ident.clone()),
                c.map(|x| x.tags.clone()).unwrap_or_default(),
                c.map(|x| x.language.clone()).unwrap_or_default(),
                c.map(|x| x.title.clone()).unwrap_or_default(),
            )
        };

        let _ = tx.send(AppEvent::MetaJobProgress {
            done: idx + 1,
            total,
            status: format!("{audit_label} ({}/{total}): {ident}...", idx + 1),
        });
        let _ = tx.send(AppEvent::MetaRowStatus {
            identifier: ident.clone(),
            status: "Updating...".into(),
        });

        let mut patch_fields: BTreeMap<String, Value> = BTreeMap::new();
        if job.update_tags {
            patch_fields.insert(
                "subject".into(),
                if job.new_tags.is_empty() {
                    json!("REMOVE_TAG")
                } else {
                    json!(job.new_tags)
                },
            );
        }
        if job.update_lang {
            patch_fields.insert(
                "language".into(),
                if job.new_lang.is_empty() {
                    json!("REMOVE_TAG")
                } else {
                    json!(job.new_lang)
                },
            );
        }
        if job.update_title {
            patch_fields.insert(
                "title".into(),
                if job.new_title.is_empty() {
                    json!("REMOVE_TAG")
                } else {
                    json!(job.new_title)
                },
            );
        }

        let max_retries = 3u32;
        for attempt in 1..=max_retries {
            if cancel.is_cancelled() {
                break;
            }
            match ia.modify_metadata(&creds, ident, &patch_fields, -5).await {
                Ok(resp) if ia_response_succeeded(resp.status.is_success(), &resp.body) => {
                    success_count += 1;
                    let now_str = format_epoch_local(Utc::now().timestamp() as f64);
                    {
                        let mut cache = cache_arc.lock().unwrap();
                        if let Some(item) = cache.get_mut(ident) {
                            if job.update_tags {
                                item.tags = job.new_tags.clone();
                            }
                            if job.update_lang {
                                item.language = job.new_lang.clone();
                            }
                            if job.update_title {
                                item.title = job.new_title.clone();
                            }
                            item.last_updated = now_str;
                        }
                        let _ = save_metadata_cache(&paths.metadata_cache_path(), &cache);
                    }
                    let _ = tx.send(AppEvent::MetaRowUpdated {
                        identifier: ident.clone(),
                        update_tags: job.update_tags,
                        new_tags: job.new_tags.clone(),
                        update_lang: job.update_lang,
                        new_lang: job.new_lang.clone(),
                        update_title: job.update_title,
                        new_title: job.new_title.clone(),
                    });
                    let mut details = Vec::new();
                    if job.update_tags {
                        details.push(format!("Tags: {:?} -> {:?}", old_tags, job.new_tags));
                    }
                    if job.update_lang {
                        details.push(format!("Lang: '{old_lang}' -> '{}'", job.new_lang));
                    }
                    if job.update_title {
                        details.push(format!("Title: '{old_title}' -> '{}'", job.new_title));
                    }
                    append_metadata_audit_log(
                        &audit_path,
                        &format!("SUCCESS ({audit_label}) | {ident} | {title} | {}", details.join(" | ")),
                    );
                    break;
                }
                Ok(resp) if matches!(resp.status.as_u16(), 429 | 503) => {
                    let backoff_sec = calc_meta_backoff_secs(attempt);
                    append_metadata_audit_log(
                        &audit_path,
                        &format!(
                            "RATE_LIMIT ({audit_label}) ({}) | {ident} | Backing off {backoff_sec}s before retry {attempt}/{max_retries}",
                            resp.status.as_u16()
                        ),
                    );
                    if attempt < max_retries {
                        let _ = tx.send(AppEvent::MetaJobProgress {
                            done: idx + 1,
                            total,
                            status: format!(
                                "Rate limited (HTTP {}) on {ident}. Backing off {backoff_sec}s...",
                                resp.status.as_u16()
                            ),
                        });
                        let _ = tx.send(AppEvent::MetaRowStatus {
                            identifier: ident.clone(),
                            status: format!("Backoff ({backoff_sec}s)..."),
                        });
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = tokio::time::sleep(Duration::from_secs(backoff_sec)) => {}
                        }
                    } else {
                        fail_count += 1;
                        let _ = tx.send(AppEvent::MetaRowStatus {
                            identifier: ident.clone(),
                            status: "✗ Rate Limited".into(),
                        });
                        append_metadata_audit_log(
                            &audit_path,
                            &format!("ERROR (Max Retries) | {ident} | Rate limit persisted after {max_retries} attempts"),
                        );
                    }
                }
                Ok(resp) => {
                    fail_count += 1;
                    let snippet: String = resp.body.chars().take(100).collect();
                    let _ = tx.send(AppEvent::MetaRowStatus {
                        identifier: ident.clone(),
                        status: "✗ Error".into(),
                    });
                    append_metadata_audit_log(
                        &audit_path,
                        &format!("ERROR ({}) | {ident} | {title} | {snippet}", resp.status.as_u16()),
                    );
                    break;
                }
                Err(e) => {
                    if attempt < max_retries {
                        let backoff_sec = 2_u64.saturating_pow(attempt).saturating_mul(3);
                        let _ = tx.send(AppEvent::MetaJobProgress {
                            done: idx + 1,
                            total,
                            status: format!("Network error on {ident}. Retrying in {backoff_sec}s..."),
                        });
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = tokio::time::sleep(Duration::from_secs(backoff_sec)) => {}
                        }
                    } else {
                        fail_count += 1;
                        let _ = tx.send(AppEvent::MetaRowStatus {
                            identifier: ident.clone(),
                            status: "✗ Error".into(),
                        });
                        append_metadata_audit_log(
                            &audit_path,
                            &format!("EXCEPTION | {ident} | {title} | {e}"),
                        );
                    }
                }
            }
        }

        // Consistent 1.5s courtesy delay on BOTH bulk overwrite and batch import
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_millis(1500)) => {}
        }
    }

    {
        let cache = cache_arc.lock().unwrap();
        let _ = save_metadata_cache(&paths.metadata_cache_path(), &cache);
    }
    let was_stopped = cancel.is_cancelled();
    guard.release();
    let _ = tx.send(AppEvent::MetaJobFinished {
        success_count,
        fail_count,
        was_stopped,
    });
}

/// Queues `derive.php` catalog tasks for selected items via the pure-Rust Archive.org Tasks API.
#[allow(clippy::too_many_arguments)]
pub async fn run_bulk_derivation(
    identifiers: Vec<String>,
    paths: AppPaths,
    ia: IaClient,
    creds: IaCredentials,
    cache_arc: Arc<Mutex<MetadataCache>>,
    guard: MetaJobGuard,
    cancel: CancellationToken,
    tx: mpsc::UnboundedSender<AppEvent>,
) {
    let _lease = guard.lease();
    let total = identifiers.len();
    let mut success_count = 0usize;
    let mut fail_count = 0usize;
    let audit_path = paths.metadata_edits_log_path();

    for (idx, ident) in identifiers.iter().enumerate() {
        if cancel.is_cancelled() {
            break;
        }
        let _ = tx.send(AppEvent::MetaJobProgress {
            done: idx + 1,
            total,
            status: format!("Queuing derivation ({}/{total}): {ident}...", idx + 1),
        });
        let _ = tx.send(AppEvent::MetaRowStatus {
            identifier: ident.clone(),
            status: "Queuing...".into(),
        });

        match ia.submit_derive_task(&creds, ident).await {
            Ok(resp) if ia_response_succeeded(resp.status.is_success(), &resp.body) => {
                success_count += 1;
                {
                    let mut cache = cache_arc.lock().unwrap();
                    if let Some(c) = cache.get_mut(ident) {
                        c.derivation_pending = false;
                        c.derivation_state = Some("queued".into());
                    }
                }
                let _ = tx.send(AppEvent::MetaRowStatus {
                    identifier: ident.clone(),
                    status: "⏳ Deriv Queued".into(),
                });
                append_metadata_audit_log(&audit_path, &format!("SUCCESS | {ident} | Derivation Task Queued"));
            }
            Ok(resp) => {
                fail_count += 1;
                let snippet: String = resp.body.chars().take(100).collect();
                let _ = tx.send(AppEvent::MetaRowStatus {
                    identifier: ident.clone(),
                    status: "✗ Error (Deriv)".into(),
                });
                append_metadata_audit_log(
                    &audit_path,
                    &format!("ERROR | {ident} | Derivation failed (HTTP {}): {snippet}", resp.status.as_u16()),
                );
            }
            Err(e) => {
                fail_count += 1;
                let _ = tx.send(AppEvent::MetaRowStatus {
                    identifier: ident.clone(),
                    status: "✗ Error (Deriv)".into(),
                });
                append_metadata_audit_log(&audit_path, &format!("EXCEPTION | {ident} | {e}"));
            }
        }

        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_millis(1500)) => {}
        }
    }

    {
        let cache = cache_arc.lock().unwrap();
        let _ = save_metadata_cache(&paths.metadata_cache_path(), &cache);
    }
    let was_stopped = cancel.is_cancelled();
    guard.release();
    let _ = tx.send(AppEvent::MetaJobFinished {
        success_count,
        fail_count,
        was_stopped,
    });
}

/// Returns true only when HTTP succeeded (2xx) and any JSON body does not report `"success": false`.
fn ia_response_succeeded(status_ok: bool, body: &str) -> bool {
    if !status_ok {
        return false;
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body)
        && v.get("success").and_then(serde_json::Value::as_bool) == Some(false)
    {
        return false;
    }
    true
}

/// Background Auto-Derivation Engine loop (v2.2.1): verifies queued items and queues pending ones.
#[allow(clippy::too_many_arguments)]
pub async fn run_auto_derive_daemon(
    paths: AppPaths,
    ia: IaClient,
    creds: IaCredentials,
    cache_arc: Arc<Mutex<MetadataCache>>,
    meta_job_guard: MetaJobGuard,
    interval_mins_arc: Arc<Mutex<u64>>,
    cancel: CancellationToken,
    tx: mpsc::UnboundedSender<AppEvent>,
) {
    let audit_path = paths.metadata_edits_log_path();
    let mut error_counts: BTreeMap<String, u32> = BTreeMap::new();
    const MAX_AUTO_RETRIES: u32 = 3;

    while !cancel.is_cancelled() {
        if meta_job_guard.is_running() {
            let _ = tx.send(AppEvent::AutoDeriveStatus(
                "Paused while bulk job runs...".into(),
            ));
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_secs(10)) => {}
            }
            continue;
        }
        let _ = tx.send(AppEvent::AutoDeriveStatus("Sweeping...".into()));

        // Phase 1: Verify queued/error items
        let queued_items: Vec<String> = {
            let cache = cache_arc.lock().unwrap();
            cache
                .iter()
                .filter(|(id, d)| {
                    matches!(d.effective_derivation_state(), Some("queued") | Some("error"))
                        && error_counts.get(*id).copied().unwrap_or(0) < MAX_AUTO_RETRIES
                })
                .map(|(id, _)| id.clone())
                .collect()
        };
        for ident in queued_items {
            if cancel.is_cancelled() || meta_job_guard.is_running() {
                break;
            }
            match ia.item_has_derivative(&ident).await {
                Ok(true) => {
                    error_counts.remove(&ident);
                    {
                        let mut cache = cache_arc.lock().unwrap();
                        if let Some(c) = cache.get_mut(&ident) {
                            c.derivation_state = Some("derived".into());
                            c.derivation_pending = false;
                        }
                    }
                    let _ = tx.send(AppEvent::MetaRowStatus {
                        identifier: ident,
                        status: "✔ Derived".into(),
                    });
                }
                Ok(false) => {}
                Err(e) => {
                    *error_counts.entry(ident.clone()).or_insert(0) += 1;
                    append_metadata_audit_log(
                        &audit_path,
                        &format!("ERROR (DAEMON_VERIFY) | {ident} | Exception: {e}"),
                    );
                }
            }
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
        }

        // Phase 2: Queue needs_derivation/error items (capped at MAX_AUTO_RETRIES failures per session)
        let needs_items: Vec<String> = {
            let cache = cache_arc.lock().unwrap();
            cache
                .iter()
                .filter(|(id, d)| {
                    matches!(
                        d.effective_derivation_state(),
                        Some("needs_derivation") | Some("error")
                    ) && error_counts.get(*id).copied().unwrap_or(0) < MAX_AUTO_RETRIES
                })
                .map(|(id, _)| id.clone())
                .collect()
        };
        for ident in needs_items {
            if cancel.is_cancelled() || meta_job_guard.is_running() {
                break;
            }
            match ia.submit_derive_task(&creds, &ident).await {
                Ok(resp) if ia_response_succeeded(resp.status.is_success(), &resp.body) => {
                    error_counts.remove(&ident);
                    {
                        let mut cache = cache_arc.lock().unwrap();
                        if let Some(c) = cache.get_mut(&ident) {
                            c.derivation_state = Some("queued".into());
                            c.derivation_pending = false;
                        }
                    }
                    let _ = tx.send(AppEvent::MetaRowStatus {
                        identifier: ident.clone(),
                        status: "⏳ Deriv Queued".into(),
                    });
                    append_metadata_audit_log(
                        &audit_path,
                        &format!("SUCCESS (DAEMON_QUEUE) | {ident} | Derivation queued."),
                    );
                }
                Ok(resp) => {
                    let tries = {
                        let e = error_counts.entry(ident.clone()).or_insert(0);
                        *e += 1;
                        *e
                    };
                    if resp.status.as_u16() == 429 || resp.status.is_server_error() {
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = tokio::time::sleep(Duration::from_secs(calc_meta_backoff_secs(tries))) => {}
                        }
                    }
                    {
                        let mut cache = cache_arc.lock().unwrap();
                        if let Some(c) = cache.get_mut(&ident) {
                            c.derivation_state = Some("error".into());
                        }
                    }
                    let _ = tx.send(AppEvent::MetaRowStatus {
                        identifier: ident.clone(),
                        status: "✗ Error (Deriv)".into(),
                    });
                    let snippet: String = resp.body.chars().take(200).collect();
                    append_metadata_audit_log(
                        &audit_path,
                        &format!("ERROR (DAEMON_QUEUE) | {ident} | HTTP {}: {snippet}", resp.status.as_u16()),
                    );
                }
                Err(e) => {
                    {
                        let mut cache = cache_arc.lock().unwrap();
                        if let Some(c) = cache.get_mut(&ident) {
                            c.derivation_state = Some("error".into());
                        }
                    }
                    let _ = tx.send(AppEvent::MetaRowStatus {
                        identifier: ident.clone(),
                        status: "✗ Error (Deriv)".into(),
                    });
                    append_metadata_audit_log(
                        &audit_path,
                        &format!("EXCEPTION (DAEMON_QUEUE) | {ident} | {e}"),
                    );
                }
            }
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
        }

        {
            let cache = cache_arc.lock().unwrap();
            let _ = save_metadata_cache(&paths.metadata_cache_path(), &cache);
        }
        let _ = tx.send(AppEvent::MetadataCacheUpdated);

        let mins = (*interval_mins_arc.lock().unwrap()).max(1);
        let _ = tx.send(AppEvent::AutoDeriveStatus(format!(
            "Waiting {mins}m for next sweep..."
        )));
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_secs(mins * 60)) => {}
        }
    }
    let _ = tx.send(AppEvent::AutoDeriveStatus("Engine Stopped".into()));
}

/// Ensures `load_metadata_cache` is reachable cleanly when initializing core state.
pub fn init_shared_cache(paths: &AppPaths) -> Arc<Mutex<MetadataCache>> {
    Arc::new(Mutex::new(load_metadata_cache(&paths.metadata_cache_path())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sidecar::detect_ytdlp_diagnostic;

    #[test]
    fn meta_job_guard_prevents_concurrent_runs() {
        let guard = MetaJobGuard::default();
        assert!(!guard.is_running());
        assert!(guard.try_acquire());
        assert!(guard.is_running());
        assert!(!guard.try_acquire(), "second concurrent acquire must fail");
        guard.release();
        assert!(!guard.is_running());
        assert!(guard.try_acquire());
    }

    #[test]
    fn duplicate_match_detects_by_id_and_normalized_title() {
        let mut cache = MetadataCache::new();
        cache.insert(
            "yt-archive-abc123".into(),
            CachedItem {
                identifier: "yt-archive-abc123".into(),
                title: "Línea Roca — Constitución!".into(),
                ..Default::default()
            },
        );
        assert!(find_duplicate_match(&cache, "yt-archive-abc123", "Other").is_some());
        assert!(find_duplicate_match(&cache, "yt-archive-xyz999", "Linea Roca Constitucion").is_some());
        assert!(find_duplicate_match(&cache, "yt-archive-xyz999", "Completely Different").is_none());
    }

    #[test]
    fn ytdlp_diagnostics_match_cookie_and_dpapi_errors() {
        assert!(detect_ytdlp_diagnostic("ERROR: Could not copy Chrome cookie database.").is_some());
        assert!(detect_ytdlp_diagnostic("WARNING: Failed to decrypt with DPAPI").is_some());
        assert!(detect_ytdlp_diagnostic("[download] 42.3% of 10MiB").is_none());
    }

    #[tokio::test]
    async fn pipeline_stops_cleanly_when_info_json_has_no_video_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::for_dir(dir.path());
        let base_dir = dir.path().join("dl");
        let temp_dir = base_dir.join(".yt_archive_temp");
        fs::create_dir_all(&temp_dir).unwrap();

        // Write a tiny stub .bat script that creates a .info.json without a video file
        // (simulating the exact Python Bug #1 trigger where yt-dlp leaves .info.json only).
        let stub_script = dir.path().join("fake_ytdlp.bat");
        let bat = format!(
            "@echo off\r\necho {{\"id\":\"vid1\",\"title\":\"No Video\",\"upload_date\":\"20260101\",\"uploader\":\"Tester\"}} > \"{}\"\r\n",
            temp_dir.join("vid1.info.json").display()
        );
        fs::write(&stub_script, bat).unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_paused_tx, paused_rx) = watch::channel(false);
        let cancel = CancellationToken::new();
        let cache = init_shared_cache(&paths);
        let remote = Arc::new(Mutex::new(0.0));
        let ia = IaClient::with_bases("http://127.0.0.1:9", "http://127.0.0.1:9").unwrap();

        let cfg = PipelineConfig {
            url: "https://example.com/playlist".into(),
            tags_str: "".into(),
            max_resolution: "720p".into(),
            base_dir,
            keep_files: false,
            prevent_sleep: false,
            delay_minutes: 1,
            rapid_mode: false,
            content_type_label: "All / Default".into(),
            lang_code: None,
            reverse_playlist: false,
            cookies_input: "".into(),
            active_ledger_path: paths.default_ledger_path(),
            active_ledger_name: "Main Archive".into(),
            ytdlp_path: stub_script,
            ffmpeg_path: None,
            js_runtime: None,
            creds: IaCredentials::default(),
            uploader_email: "".into(),
        };

        run_archival_pipeline(cfg, paths, ia, cache, remote, paused_rx, cancel, tx).await;
        let mut logs = Vec::new();
        let mut finished = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AppEvent::Log(l) => logs.push(l),
                AppEvent::PipelineFinished => finished = true,
                _ => {}
            }
        }
        assert!(finished);
        assert!(
            logs.iter().any(|l| l.contains("video file is missing")),
            "expected graceful missing-video message, got: {logs:?}"
        );
    }

    #[test]
    fn ia_response_succeeded_rejects_json_false_and_non_2xx() {
        assert!(ia_response_succeeded(true, r#"{"success": true}"#));
        assert!(ia_response_succeeded(true, "success: derived"));
        assert!(!ia_response_succeeded(true, r#"{"success": false, "error": "locked"}"#));
        assert!(!ia_response_succeeded(false, r#"{"success": false}"#));
        assert!(!ia_response_succeeded(false, r#"{"success": true}"#));
    }

    #[test]
    fn find_video_file_skips_partial_streams_and_non_videos() {
        let dir = tempfile::tempdir().unwrap();
        for f in [
            "clip.info.json",
            "clip.description",
            "clip.mp4.part",
            "clip.mp4.ytdl",
            "clip.webp",
            "clip.f137.mp4",
            "clip.f251.webm",
        ] {
            fs::write(dir.path().join(f), b"x").unwrap();
        }
        assert!(find_video_file(dir.path()).is_none());

        fs::write(dir.path().join("clip.mkv"), b"video").unwrap();
        let found = find_video_file(dir.path()).unwrap();
        assert_eq!(found.file_name().unwrap(), "clip.mkv");
    }

    #[test]
    fn meta_job_lease_releases_automatically_on_drop() {
        let guard = MetaJobGuard::default();
        assert!(guard.try_acquire());
        {
            let _lease = guard.lease();
            assert!(guard.is_running());
        }
        assert!(!guard.is_running());
        assert!(guard.try_acquire());
    }
}
