use reqwest::Client;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;
use thiserror::Error;

pub const DEFAULT_GITHUB_API_BASE: &str = "https://api.github.com";

#[derive(Debug, Error)]
pub enum UpdaterError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Zip error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("SHA-256 verification failed: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("{0}")]
    Message(String),
}

#[derive(Debug, Clone)]
pub struct UpdateTarget {
    pub display_key: String,
    pub kind: String,
    pub git_ref: String,
    pub date: String,
    pub sha: String,
    pub body: String,
    pub asset_url: Option<String>,
    pub asset_name: Option<String>,
    pub asset_sha256: Option<String>,
    pub checksums_url: Option<String>,
    pub is_commit: bool,
}

#[derive(Debug, Clone)]
pub struct UpdaterClient {
    http: Client,
    api_base: String,
}

impl UpdaterClient {
    pub fn new() -> Result<Self, UpdaterError> {
        Self::with_api_base(DEFAULT_GITHUB_API_BASE)
    }

    pub fn with_api_base(api_base: impl Into<String>) -> Result<Self, UpdaterError> {
        let http = Client::builder()
            .user_agent(format!("TheArchiver-Updater/{}", crate::APP_VERSION))
            .connect_timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            http,
            api_base: api_base.into().trim_end_matches('/').to_string(),
        })
    }

    pub async fn fetch_latest_release_tag(&self, repo: &str) -> Result<Option<String>, UpdaterError> {
        let r = repo.trim();
        if !r.contains('/') {
            return Ok(None);
        }
        let url = format!("{}/repos/{r}/releases/latest", self.api_base);
        let resp = self
            .http
            .get(&url)
            .header("Accept", "application/vnd.github.v3+json")
            .timeout(Duration::from_secs(6))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        let data: Value = resp.json().await?;
        Ok(data
            .get("tag_name")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()))
    }

    pub async fn fetch_targets(&self, repo: &str) -> Result<Vec<UpdateTarget>, UpdaterError> {
        let r = repo.trim();
        if !r.contains('/') {
            return Err(UpdaterError::Message(
                "Please enter a valid GitHub repository (owner/repo).".into(),
            ));
        }

        let mut targets = Vec::new();
        let mut seen_keys = std::collections::HashSet::new();

        // 1. Official Releases (looking for Windows Rust binary asset + optional SHA256SUMS.txt)
        let rel_url = format!("{}/repos/{r}/releases?per_page=15", self.api_base);
        if let Ok(resp) = self
            .http
            .get(&rel_url)
            .header("Accept", "application/vnd.github.v3+json")
            .timeout(Duration::from_secs(8))
            .send()
            .await
            && resp.status().is_success()
                && let Ok(Value::Array(releases)) = resp.json::<Value>().await {
                    for rel in releases {
                        let tag = rel.get("tag_name").and_then(Value::as_str).unwrap_or("");
                        let name = rel.get("name").and_then(Value::as_str).unwrap_or(tag);
                        let key = if !name.is_empty() && name != tag {
                            format!("Release: {tag} ({name})")
                        } else {
                            format!("Release: {tag}")
                        };
                        let (asset_url, asset_name, asset_sha256, checksums_url) =
                            pick_windows_asset(&rel);
                        let note_suffix = if asset_url.is_none() {
                            "\n\n[Note: This release does not include a pre-built Windows Rust binary asset.]"
                        } else {
                            ""
                        };
                        seen_keys.insert(format!("Release: {tag}"));
                        targets.push(UpdateTarget {
                            display_key: key,
                            kind: "Official Release".into(),
                            git_ref: tag.into(),
                            date: rel
                                .get("published_at")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .into(),
                            sha: String::new(),
                            body: format!(
                                "{}{note_suffix}",
                                rel.get("body")
                                    .and_then(Value::as_str)
                                    .unwrap_or("No release notes.")
                            ),
                            asset_url,
                            asset_name,
                            asset_sha256,
                            checksums_url,
                            is_commit: false,
                        });
                    }
                }

        // 2. Git Tags
        let tag_url = format!("{}/repos/{r}/tags?per_page=15", self.api_base);
        if let Ok(resp) = self
            .http
            .get(&tag_url)
            .header("Accept", "application/vnd.github.v3+json")
            .timeout(Duration::from_secs(8))
            .send()
            .await
            && resp.status().is_success()
                && let Ok(Value::Array(tags)) = resp.json::<Value>().await {
                    for t in tags {
                        let t_name = t.get("name").and_then(Value::as_str).unwrap_or("");
                        let rel_key = format!("Release: {t_name}");
                        let key = format!("Tag: {t_name}");
                        if seen_keys.contains(&rel_key) || seen_keys.contains(&key) {
                            continue;
                        }
                        seen_keys.insert(key.clone());
                        let sha: String = t
                            .pointer("/commit/sha")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .chars()
                            .take(7)
                            .collect();
                        targets.push(UpdateTarget {
                            display_key: key,
                            kind: "Git Tag".into(),
                            git_ref: t_name.into(),
                            date: String::new(),
                            sha,
                            body: format!(
                                "Git tag: {t_name}\n\n[Note: No compiled Windows binary attached to bare tags.]"
                            ),
                            asset_url: None,
                            asset_name: None,
                            asset_sha256: None,
                            checksums_url: None,
                            is_commit: false,
                        });
                    }
                }

        // 3. Recent Commits (Advanced checkbox)
        let commit_url = format!("{}/repos/{r}/commits?sha=main&per_page=10", self.api_base);
        if let Ok(resp) = self
            .http
            .get(&commit_url)
            .header("Accept", "application/vnd.github.v3+json")
            .timeout(Duration::from_secs(8))
            .send()
            .await
            && resp.status().is_success()
                && let Ok(Value::Array(commits)) = resp.json::<Value>().await {
                    for c in commits {
                        let sha: String = c
                            .get("sha")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .chars()
                            .take(7)
                            .collect();
                        let full_msg = c
                            .pointer("/commit/message")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let first_line: String = full_msg
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(35)
                            .collect();
                        let date = c
                            .pointer("/commit/author/date")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        targets.push(UpdateTarget {
                            display_key: format!("Commit: {sha} - {first_line}"),
                            kind: "Git Commit".into(),
                            git_ref: sha.clone(),
                            date,
                            sha,
                            body: format!(
                                "{full_msg}\n\n[Note: Commits are shown for history; binary updates install from Releases.]"
                            ),
                            asset_url: None,
                            asset_name: None,
                            asset_sha256: None,
                            checksums_url: None,
                            is_commit: true,
                        });
                    }
                }

        Ok(targets)
    }

    /// Downloads a release binary (`.exe` or `.zip`), verifies SHA-256 if published, and stages the extracted `.exe`.
    pub async fn download_and_stage_update(
        &self,
        target: &UpdateTarget,
        staging_dir: &Path,
        mut on_status: impl FnMut(&str),
    ) -> Result<PathBuf, UpdaterError> {
        let url = target.asset_url.as_deref().ok_or_else(|| {
            UpdaterError::Message(
                "This target has no pre-built Windows Rust binary attached.\nSelect a Rust Release (with a windows-x64 .zip or .exe asset).".into(),
            )
        })?;
        let name = target.asset_name.as_deref().unwrap_or("TheArchiver-update.exe");

        fs::create_dir_all(staging_dir)?;
        on_status(&format!("Downloading {name}..."));
        let bytes = self
            .http
            .get(url)
            .timeout(Duration::from_secs(180))
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?;

        let actual_sha = hex::encode(Sha256::digest(&bytes));
        let mut expected_sha = target.asset_sha256.clone();

        if expected_sha.is_none()
            && let Some(ref csum_url) = target.checksums_url {
                on_status("Downloading SHA256SUMS.txt...");
                if let Ok(resp) = self.http.get(csum_url).timeout(Duration::from_secs(15)).send().await
                    && resp.status().is_success()
                        && let Ok(text) = resp.text().await {
                            expected_sha = parse_sha256_for_asset(&text, name);
                        }
            }

        if let Some(exp) = expected_sha {
            let exp_clean = exp.trim().to_lowercase();
            if !exp_clean.is_empty() && actual_sha != exp_clean {
                return Err(UpdaterError::ChecksumMismatch {
                    expected: exp_clean,
                    actual: actual_sha,
                });
            }
            on_status("SHA-256 checksum verified.");
        } else {
            on_status("Warning: No SHA-256 checksum published for this asset; proceeding.");
        }

        let download_path = staging_dir.join(name);
        fs::write(&download_path, &bytes)?;

        if name.to_lowercase().ends_with(".zip") {
            on_status("Extracting Windows binary from archive...");
            let staged_exe = extract_exe_from_zip(&download_path, staging_dir)?;
            Ok(staged_exe)
        } else {
            Ok(download_path)
        }
    }
}

fn pick_windows_asset(rel: &Value) -> (Option<String>, Option<String>, Option<String>, Option<String>) {
    let mut asset_url = None;
    let mut asset_name = None;
    let mut asset_sha256 = None;
    let mut checksums_url = None;

    if let Some(assets) = rel.get("assets").and_then(Value::as_array) {
        for a in assets {
            let name = a.get("name").and_then(Value::as_str).unwrap_or("");
            let lower = name.to_lowercase();
            let dl = a.get("browser_download_url").and_then(Value::as_str).unwrap_or("");
            if lower.contains("sha256") && lower.ends_with(".txt") {
                checksums_url = Some(dl.to_string());
                continue;
            }
            let is_win_bin = (lower.ends_with(".zip") && (lower.contains("win") || lower.contains("x64")))
                || lower.ends_with(".exe");
            if is_win_bin && asset_url.is_none() {
                asset_url = Some(dl.to_string());
                asset_name = Some(name.to_string());
                if let Some(digest) = a.get("digest").and_then(Value::as_str)
                    && let Some(hex_part) = digest.strip_prefix("sha256:") {
                        asset_sha256 = Some(hex_part.to_string());
                    }
            }
        }
    }
    (asset_url, asset_name, asset_sha256, checksums_url)
}

pub fn parse_sha256_for_asset(sums_txt: &str, asset_name: &str) -> Option<String> {
    let target_lower = asset_name.to_lowercase();
    for line in sums_txt.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 {
            let hash = parts[0].trim();
            let fname = parts[1].trim_start_matches('*').to_lowercase();
            if fname == target_lower || fname.ends_with(&format!("/{target_lower}")) {
                return Some(hash.to_lowercase());
            }
        }
    }
    None
}

fn extract_exe_from_zip(zip_path: &Path, out_dir: &Path) -> Result<PathBuf, UpdaterError> {
    let file = File::open(zip_path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(enclosed) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };
        if entry.is_dir() {
            continue;
        }
        let name_lower = enclosed
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_lowercase();
        if name_lower.ends_with(".exe") && !name_lower.contains("yt-dlp") && !name_lower.contains("ffmpeg") {
            let target = out_dir.join("TheArchiver-new.exe");
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf)?;
            fs::write(&target, buf)?;
            return Ok(target);
        }
    }
    Err(UpdaterError::Message(
        "Archive did not contain TheArchiver executable.".into(),
    ))
}

pub fn backup_exe_path(current_exe: &Path) -> PathBuf {
    current_exe.with_extension("exe.bak")
}

/// Lists all timestamped `.bak` backups in `local_builds/` (v2.2.1 multi-backup support).
pub fn list_local_builds(builds_dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(builds_dir) else {
        return Vec::new();
    };
    let mut items: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("bak")))
        .collect();
    items.sort();
    items.reverse();
    items
}

fn timestamped_backup_path(builds_dir: &Path) -> PathBuf {
    let ts = chrono::Local::now().format("%Y%m%d_%H%M%S");
    builds_dir.join(format!("TheArchiver_v{}_{ts}.exe.bak", crate::APP_VERSION))
}

/// Windows-safe self-update swap preserving timestamped backups inside `local_builds/`.
pub fn apply_binary_swap_with_history(
    staged_exe: &Path,
    current_exe: &Path,
    builds_dir: &Path,
) -> Result<PathBuf, UpdaterError> {
    fs::create_dir_all(builds_dir)?;
    let bak = timestamped_backup_path(builds_dir);
    if current_exe.exists() {
        fs::rename(current_exe, &bak)?;
    }
    if let Err(e) = fs::rename(staged_exe, current_exe) {
        if fs::copy(staged_exe, current_exe).is_err() {
            if bak.exists() && !current_exe.exists() {
                let _ = fs::rename(&bak, current_exe);
            }
            return Err(UpdaterError::Io(e));
        }
        let _ = fs::remove_file(staged_exe);
    }
    Ok(bak)
}

/// Restores a user-selected backup from `local_builds/`, archiving the running exe first.
pub fn restore_local_build(
    selected_bak: &Path,
    current_exe: &Path,
    builds_dir: &Path,
) -> Result<PathBuf, UpdaterError> {
    if !selected_bak.is_file() {
        return Err(UpdaterError::Message("Selected backup file does not exist.".into()));
    }
    fs::create_dir_all(builds_dir)?;
    let archive_curr = timestamped_backup_path(builds_dir);
    let temp_new = current_exe.with_extension("exe.restore.tmp");
    fs::copy(selected_bak, &temp_new)?;
    if current_exe.exists() {
        fs::rename(current_exe, &archive_curr)?;
    }
    if let Err(e) = fs::rename(&temp_new, current_exe) {
        if archive_curr.exists() && !current_exe.exists() {
            let _ = fs::rename(&archive_curr, current_exe);
        }
        return Err(UpdaterError::Io(e));
    }
    Ok(archive_curr)
}

/// Windows-safe self-update swap: renames the currently running `.exe` to `.exe.bak`
/// (allowed on Windows while running!) and moves `staged_exe` into `current_exe`.
pub fn apply_binary_swap(staged_exe: &Path, current_exe: &Path) -> Result<PathBuf, UpdaterError> {
    let bak = backup_exe_path(current_exe);
    if bak.exists() {
        let _ = fs::remove_file(&bak);
    }
    if current_exe.exists() {
        fs::rename(current_exe, &bak)?;
    }
    if let Err(e) = fs::rename(staged_exe, current_exe) {
        // Attempt cross-device copy fallback; restore backup on failure
        if fs::copy(staged_exe, current_exe).is_err() {
            if bak.exists() && !current_exe.exists() {
                let _ = fs::rename(&bak, current_exe);
            }
            return Err(UpdaterError::Io(e));
        }
        let _ = fs::remove_file(staged_exe);
    }
    Ok(bak)
}

/// Swaps `current_exe` and `current_exe.bak` so the user can roll back or re-apply.
pub fn rollback_binary_swap(current_exe: &Path) -> Result<(), UpdaterError> {
    let bak = backup_exe_path(current_exe);
    if !bak.exists() {
        return Err(UpdaterError::Message(
            "No local backup file (.exe.bak) found.".into(),
        ));
    }
    let temp = current_exe.with_extension("exe.tmp");
    if temp.exists() {
        let _ = fs::remove_file(&temp);
    }
    fs::rename(current_exe, &temp)?;
    if let Err(e) = fs::rename(&bak, current_exe) {
        let _ = fs::rename(&temp, current_exe);
        return Err(UpdaterError::Io(e));
    }
    let _ = fs::rename(&temp, &bak);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn updater_verifies_sha256_and_rejects_tampered_binary() {
        let server = MockServer::start().await;
        let payload = b"valid-exe-bytes";
        let valid_hash = hex::encode(Sha256::digest(payload));

        Mock::given(method("GET"))
            .and(path("/dl/TheArchiver-win-x64.exe"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(payload.as_slice()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/dl/SHA256SUMS.txt"))
            .respond_with(ResponseTemplate::new(200).set_body_string(format!(
                "{valid_hash}  TheArchiver-win-x64.exe\n"
            )))
            .mount(&server)
            .await;

        let client = UpdaterClient::with_api_base(server.uri()).unwrap();
        let dir = tempfile::tempdir().unwrap();

        let good_target = UpdateTarget {
            display_key: "Release: v1.9.0".into(),
            kind: "Official Release".into(),
            git_ref: "v1.9.0".into(),
            date: "".into(),
            sha: "".into(),
            body: "".into(),
            asset_url: Some(format!("{}/dl/TheArchiver-win-x64.exe", server.uri())),
            asset_name: Some("TheArchiver-win-x64.exe".into()),
            asset_sha256: None,
            checksums_url: Some(format!("{}/dl/SHA256SUMS.txt", server.uri())),
            is_commit: false,
        };
        let staged = client
            .download_and_stage_update(&good_target, dir.path(), |_| {})
            .await
            .unwrap();
        assert!(staged.exists());

        let mut bad_target = good_target.clone();
        bad_target.asset_sha256 = Some("0".repeat(64));
        let err = client
            .download_and_stage_update(&bad_target, dir.path(), |_| {})
            .await
            .unwrap_err();
        assert!(matches!(err, UpdaterError::ChecksumMismatch { .. }));
    }

    #[test]
    fn binary_swap_and_rollback_preserve_contents() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("TheArchiver.exe");
        let staged = dir.path().join("staged.exe");
        fs::write(&current, b"v1").unwrap();
        fs::write(&staged, b"v2").unwrap();

        let bak = apply_binary_swap(&staged, &current).unwrap();
        assert_eq!(fs::read(&current).unwrap(), b"v2");
        assert_eq!(fs::read(&bak).unwrap(), b"v1");

        rollback_binary_swap(&current).unwrap();
        assert_eq!(fs::read(&current).unwrap(), b"v1");
        assert_eq!(fs::read(&bak).unwrap(), b"v2");

        // v2.2.1 multi-backup local_builds/ history + restore
        let builds_dir = dir.path().join("local_builds");
        let staged_v3 = dir.path().join("staged_v3.exe");
        fs::write(&staged_v3, b"v3").unwrap();
        let archived = apply_binary_swap_with_history(&staged_v3, &current, &builds_dir).unwrap();
        assert_eq!(fs::read(&current).unwrap(), b"v3");
        assert_eq!(fs::read(&archived).unwrap(), b"v1");
        assert_eq!(list_local_builds(&builds_dir).len(), 1);

        restore_local_build(&archived, &current, &builds_dir).unwrap();
        assert_eq!(fs::read(&current).unwrap(), b"v1");
    }

    #[test]
    fn fetch_targets_handles_python_only_release_gracefully() {
        let rel = serde_json::json!({
            "tag_name": "v1.8.2",
            "assets": []
        });
        let (url, _, _, _) = pick_windows_asset(&rel);
        assert!(url.is_none());
    }
}
