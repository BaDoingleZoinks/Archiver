use crate::config::{format_for_resolution, AppPaths};
use reqwest::Client;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use thiserror::Error;
use tokio::process::Command;

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x08000000;

const YTDLP_WIN_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";
const FFMPEG_WIN_ZIP_URL: &str =
    "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip";

#[derive(Debug, Error)]
pub enum SidecarError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Zip error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("{0}")]
    NotFound(String),
}

#[derive(Debug, Clone, Default)]
pub struct SidecarStatus {
    pub ytdlp: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
    pub js_runtime: Option<(&'static str, PathBuf)>,
}

impl SidecarStatus {
    pub fn ready_for_archiving(&self) -> bool {
        self.ytdlp.is_some() && self.ffmpeg.is_some()
    }
}

pub fn discover_sidecars(paths: &AppPaths) -> SidecarStatus {
    let ytdlp = find_binary(paths, if cfg!(windows) { &["yt-dlp.exe"] } else { &["yt-dlp"] });
    let ffmpeg = find_binary(paths, if cfg!(windows) { &["ffmpeg.exe"] } else { &["ffmpeg"] });
    let js_runtime = find_binary(paths, if cfg!(windows) { &["deno.exe"] } else { &["deno"] })
        .map(|p| ("deno", p))
        .or_else(|| {
            find_binary(paths, if cfg!(windows) { &["node.exe"] } else { &["node"] })
                .map(|p| ("node", p))
        });
    SidecarStatus {
        ytdlp,
        ffmpeg,
        js_runtime,
    }
}

fn find_binary(paths: &AppPaths, names: &[&str]) -> Option<PathBuf> {
    let search_dirs = [
        paths.exe_bin_dir(),
        paths.exe_dir.clone(),
        paths.bin_dir(),
    ];
    for dir in search_dirs {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            for name in names {
                let cand = dir.join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub fn build_ytdlp_command(
    ytdlp_path: &Path,
    ffmpeg_path: Option<&Path>,
    temp_archive_path: &Path,
    temp_dir: &Path,
    max_resolution: &str,
    reverse_playlist: bool,
    cookies_input: &str,
    js_runtime: Option<(&str, &Path)>,
    url: &str,
) -> Command {
    let mut cmd = Command::new(ytdlp_path);
    cmd.args([
        "--max-downloads",
        "1",
        "--download-archive",
    ])
    .arg(temp_archive_path)
    .args([
        "--restrict-filenames",
        "--write-info-json",
        "--write-description",
        "--no-write-playlist-metafiles",
        "--ignore-errors",
        "-f",
        format_for_resolution(max_resolution),
        "--merge-output-format",
        "mp4",
    ]);

    if let Some(ff) = ffmpeg_path {
        cmd.arg("--ffmpeg-location").arg(ff);
    }

    cmd.arg("--paths").arg(temp_dir);

    if reverse_playlist {
        cmd.arg("--playlist-reverse");
    }

    let cookies = cookies_input.trim();
    if !cookies.is_empty() {
        let lower = cookies.to_lowercase();
        let looks_like_path = cookies.contains('/')
            || cookies.contains('\\')
            || lower.ends_with(".txt");
        if looks_like_path {
            cmd.args(["--cookies", cookies]);
        } else {
            cmd.args(["--cookies-from-browser", &lower]);
        }
    }
    if let Some((runtime_name, runtime_path)) = js_runtime {
        cmd.args([
            "--js-runtimes",
            &format!("{runtime_name}:{}", runtime_path.display()),
            "--remote-components",
            "ejs:github",
        ]);
    } else if !cookies.is_empty() {
        cmd.args([
            "--js-runtimes",
            "node",
            "--remote-components",
            "ejs:github",
        ]);
    }

    cmd.arg(url)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    cmd
}

pub fn detect_ytdlp_diagnostic(line: &str) -> Option<&'static str> {
    let lower = line.to_lowercase();
    if lower.contains("could not copy") && lower.contains("cookie database") {
        Some(
            "[DIAGNOSTIC] Browser cookie database is locked because the browser is currently running.\n\
             [DIAGNOSTIC] Fix: Close the browser completely, switch to 'firefox', or select an exported cookies.txt file using 'Browse...'.",
        )
    } else if lower.contains("failed to decrypt with dpapi") {
        Some(
            "[DIAGNOSTIC] Chrome App-Bound Encryption blocked cookie decryption (Chrome 127+ on Windows).\n\
             [DIAGNOSTIC] Fix: Switch to 'firefox', or export cookies with an extension and select the cookies.txt file using 'Browse...'.",
        )
    } else {
        None
    }
}

pub async fn fetch_playlist_title(ytdlp_path: &Path, url: &str) -> Result<String, SidecarError> {
    let mut cmd = Command::new(ytdlp_path);
    cmd.args([
        "--flat-playlist",
        "--print",
        "%(playlist_title)s",
        "--playlist-items",
        "1",
        url,
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| SidecarError::NotFound("Timed out while reading playlist title.".into()))??;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(SidecarError::NotFound(if stderr.is_empty() {
            "yt-dlp failed to read playlist title.".into()
        } else {
            stderr
        }));
    }
    let title = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if title.is_empty() || title == "NA" {
        Ok("Unknown Playlist".to_string())
    } else {
        Ok(title)
    }
}

/// Parses `yt-dlp` progress lines (`Downloading video 3 of 42` / `Downloading item 3 of 42`).
pub fn parse_ytdlp_progress(line: &str) -> Option<(String, String)> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"(?i)Downloading (?:video|item) (\d+) of (\d+)").unwrap());
    let caps = re.captures(line)?;
    Some((caps[1].to_string(), caps[2].to_string()))
}

/// Runs v2.2.1 URL pre-check (`yt-dlp --flat-playlist --print "%(id)s" --playlist-items 1`).
/// Returns `(has_items, stderr_snippet)`.
pub async fn precheck_url_has_items(
    ytdlp_path: &Path,
    url: &str,
    cookies_input: &str,
) -> Result<(bool, String), SidecarError> {
    let mut cmd = Command::new(ytdlp_path);
    cmd.args(["--flat-playlist", "--print", "%(id)s", "--playlist-items", "1"]);
    let cookies = cookies_input.trim();
    if !cookies.is_empty() {
        let lower = cookies.to_lowercase();
        let looks_like_path = cookies.contains('/')
            || cookies.contains('\\')
            || lower.ends_with(".txt");
        if looks_like_path {
            cmd.args(["--cookies", cookies]);
        } else {
            cmd.args(["--cookies-from-browser", &lower]);
        }
    }
    cmd.arg(url)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| SidecarError::NotFound("Timed out while pre-checking URL.".into()))??;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() && stdout.trim().is_empty() {
        return Err(SidecarError::NotFound(if stderr.is_empty() {
            "yt-dlp pre-check failed.".into()
        } else {
            stderr
        }));
    }
    Ok((!stdout.trim().is_empty(), stderr))
}

/// Downloads standalone `yt-dlp.exe` and/or `ffmpeg.exe` into `dest_dir` so end users
/// never need Python installed or manual setup even if they download only `TheArchiver.exe`.
pub async fn download_missing_sidecars(
    paths: &AppPaths,
    mut on_progress: impl FnMut(&str),
) -> Result<String, SidecarError> {
    if !cfg!(windows) {
        return Err(SidecarError::NotFound(
            "Automatic helper download currently supports Windows x64 only. Please install yt-dlp and ffmpeg via your package manager.".into(),
        ));
    }

    let status = discover_sidecars(paths);
    let dest = paths.bin_dir();
    fs::create_dir_all(&dest)?;

    let client = Client::builder()
        .user_agent(format!("TheArchiver/{}", crate::APP_VERSION))
        .connect_timeout(Duration::from_secs(20))
        .build()?;

    let mut installed = Vec::new();

    if status.ytdlp.is_none() {
        on_progress("Downloading standalone yt-dlp.exe...");
        let bytes = client
            .get(YTDLP_WIN_URL)
            .timeout(Duration::from_secs(180))
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?;
        let target = dest.join("yt-dlp.exe");
        crate::config::atomic_write(&target, &bytes)?;
        installed.push("yt-dlp.exe");
    }

    if status.ffmpeg.is_none() {
        on_progress("Downloading ffmpeg.exe (this may take a moment)...");
        struct TempZipGuard(PathBuf);
        impl Drop for TempZipGuard {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        let zip_path = dest.join("ffmpeg-download.zip");
        let _zip_guard = TempZipGuard(zip_path.clone());
        let mut resp = client
            .get(FFMPEG_WIN_ZIP_URL)
            .timeout(Duration::from_secs(300))
            .send()
            .await?
            .error_for_status()?;
        {
            use std::io::Write;
            let mut zf = File::create(&zip_path)?;
            while let Some(chunk) = resp.chunk().await? {
                zf.write_all(&chunk)?;
            }
        }
        on_progress("Extracting ffmpeg.exe...");

        let tmp_exe = dest.join("ffmpeg.exe.tmp");
        let zip_clone = zip_path.clone();
        let tmp_clone = tmp_exe.clone();
        let found = tokio::task::spawn_blocking(move || -> Result<bool, SidecarError> {
            let file = File::open(&zip_clone)?;
            let mut archive = zip::ZipArchive::new(file)?;
            for i in 0..archive.len() {
                let mut entry = archive.by_index(i)?;
                let name = entry
                    .enclosed_name()
                    .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()))
                    .unwrap_or_default();
                if name == "ffmpeg.exe" {
                    let mut out = File::create(&tmp_clone)?;
                    std::io::copy(&mut entry, &mut out)?;
                    return Ok(true);
                }
            }
            Ok(false)
        })
        .await
        .map_err(|e| SidecarError::NotFound(format!("Extraction task failed: {e}")))??;

        if !found {
            let _ = fs::remove_file(&tmp_exe);
            return Err(SidecarError::NotFound("ffmpeg.exe not found inside zip.".into()));
        }
        let final_exe = dest.join("ffmpeg.exe");
        if let Err(e) = fs::rename(&tmp_exe, &final_exe) {
            let _ = fs::remove_file(&tmp_exe);
            return Err(SidecarError::Io(e));
        }
        installed.push("ffmpeg.exe");
    }

    if installed.is_empty() {
        Ok("All helper tools (yt-dlp & ffmpeg) are already available.".into())
    } else {
        Ok(format!(
            "Downloaded {} into {}",
            installed.join(" and "),
            dest.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ytdlp_channel_progress() {
        assert_eq!(
            parse_ytdlp_progress("[download] Downloading item 3 of 42"),
            Some(("3".to_string(), "42".to_string()))
        );
        assert_eq!(
            parse_ytdlp_progress("Downloading video 12 of 100"),
            Some(("12".to_string(), "100".to_string()))
        );
        assert_eq!(parse_ytdlp_progress("[download] 45.2% of 10MiB"), None);
    }
}
