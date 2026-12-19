use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use regex::Regex;
use thiserror::Error;

pub const RESOLUTIONS: &[&str] = &[
    "1080p (Recommended)",
    "720p",
    "480p",
    "1440p (2K)",
    "2160p (4K)",
    "Best Available (No limit)",
];

pub const CONTENT_TYPES: &[&str] = &["All / Default", "Videos", "Live", "Shorts"];

pub const TAB1_LANGUAGES: &[&str] = &[
    "None",
    "English (eng)",
    "Spanish (spa)",
    "French (fre)",
    "German (ger)",
    "Italian (ita)",
    "Portuguese (por)",
    "Russian (rus)",
    "Japanese (jpn)",
    "Chinese (chi)",
];

pub const TAB3_LANGUAGES: &[&str] = &[
    "Spanish (spa)",
    "English (eng)",
    "French (fre)",
    "German (ger)",
    "Italian (ita)",
    "Portuguese (por)",
    "Russian (rus)",
    "Japanese (jpn)",
    "Chinese (chi)",
    "None (Clear Language)",
];

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub exe_dir: PathBuf,
}

impl AppPaths {
    /// Resolves portable exe-relative data dir, falling back to OS local/roaming app data
    /// when the executable directory is read-only (e.g. Program Files).
    pub fn resolve() -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        let data_dir = if let Ok(custom) = std::env::var("ARCHIVER_DATA_DIR") {
            let p = PathBuf::from(custom);
            let _ = fs::create_dir_all(&p);
            p
        } else if is_dir_writable(&exe_dir) {
            exe_dir.clone()
        } else if let Some(proj) = directories::ProjectDirs::from("", "TheArchiver", "TheArchiver") {
            let p = proj.data_local_dir().to_path_buf();
            let _ = fs::create_dir_all(&p);
            p
        } else {
            exe_dir.clone()
        };

        Self { data_dir, exe_dir }
    }

    pub fn for_dir(dir: impl Into<PathBuf>) -> Self {
        let d = dir.into();
        let _ = fs::create_dir_all(&d);
        Self {
            exe_dir: d.clone(),
            data_dir: d,
        }
    }

    pub fn settings_path(&self) -> PathBuf {
        self.data_dir.join("settings.json")
    }

    pub fn history_log_path(&self) -> PathBuf {
        self.data_dir.join("archive_history.log")
    }

    pub fn metadata_cache_path(&self) -> PathBuf {
        self.data_dir.join("archive_tags_cache.json")
    }

    pub fn metadata_edits_log_path(&self) -> PathBuf {
        self.data_dir.join("metadata_edits.txt")
    }

    pub fn local_builds_dir(&self) -> PathBuf {
        self.data_dir.join("local_builds")
    }

    pub fn default_ledger_path(&self) -> PathBuf {
        self.data_dir.join("archive.txt")
    }

    pub fn temp_archive_path(&self) -> PathBuf {
        self.data_dir.join("temp_archive.txt")
    }

    pub fn bin_dir(&self) -> PathBuf {
        self.data_dir.join("bin")
    }

    pub fn exe_bin_dir(&self) -> PathBuf {
        self.exe_dir.join("bin")
    }

    pub fn resolve_ledger_path(&self, raw: &str) -> PathBuf {
        let p = PathBuf::from(raw.trim());
        if raw.trim().is_empty() {
            self.default_ledger_path()
        } else if p.is_absolute() {
            p
        } else {
            self.data_dir.join(p)
        }
    }
}

fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".archiver_write_probe_{}", std::process::id()));
    match fs::OpenOptions::new().write(true).create(true).truncate(true).open(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn default_github_repo() -> String {
    crate::DEFAULT_GITHUB_REPO.to_string()
}
fn default_update_branch() -> String {
    crate::updater::DEFAULT_UPDATE_BRANCH.to_string()
}
fn default_ledger_name() -> String {
    "Main Archive".to_string()
}
fn default_ledger_file() -> String {
    "archive.txt".to_string()
}
fn default_ledger_presets() -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert("Main Archive".to_string(), "archive.txt".to_string());
    m
}
fn default_res() -> String {
    "1080p (Recommended)".to_string()
}
fn default_lang() -> String {
    "None".to_string()
}
fn default_true() -> bool {
    true
}
fn default_delay() -> u64 {
    20
}
fn default_rapid_delay() -> u64 {
    5
}
fn default_auto_derive_interval() -> u64 {
    15
}
fn default_content_type() -> String {
    "All / Default".to_string()
}
fn default_spn_delay() -> u64 {
    10
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default = "default_github_repo")]
    pub github_repo: String,
    #[serde(default = "default_update_branch")]
    pub update_branch: String,
    #[serde(default)]
    pub ia_uploader_email: String,
    #[serde(default = "default_ledger_name")]
    pub ledger_name: String,
    #[serde(default = "default_ledger_file")]
    pub ledger_file: String,
    #[serde(default = "default_ledger_presets")]
    pub ledger_presets: BTreeMap<String, String>,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub url_presets: Vec<String>,
    #[serde(default = "default_content_type")]
    pub content_type: String,
    #[serde(default)]
    pub tags: String,
    #[serde(default)]
    pub tags_presets: Vec<String>,
    #[serde(default = "default_res")]
    pub max_resolution: String,
    #[serde(default = "default_lang")]
    pub language: String,
    #[serde(default)]
    pub cookies_browser: String,
    #[serde(default)]
    pub download_dir: String,
    #[serde(default)]
    pub keep_files: bool,
    #[serde(default = "default_true")]
    pub prevent_sleep: bool,
    #[serde(default = "default_delay")]
    pub delay: u64,
    #[serde(default = "default_rapid_delay")]
    pub rapid_delay: u64,
    #[serde(default)]
    pub rapid_mode: bool,
    #[serde(default)]
    pub auto_derive: bool,
    #[serde(default = "default_auto_derive_interval")]
    pub auto_derive_interval: u64,
    #[serde(default)]
    pub dark_mode: bool,
    #[serde(default)]
    pub reverse_playlist: bool,
    #[serde(default = "default_true")]
    pub spn_screenshot: bool,
    #[serde(default)]
    pub spn_outlinks: bool,
    #[serde(default = "default_true")]
    pub spn_personal: bool,
    #[serde(default = "default_spn_delay")]
    pub spn_delay: u64,
    /// Preserves any unrecognized keys from future or Python versions.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            github_repo: default_github_repo(),
            update_branch: default_update_branch(),
            ia_uploader_email: String::new(),
            ledger_name: default_ledger_name(),
            ledger_file: default_ledger_file(),
            ledger_presets: default_ledger_presets(),
            url: String::new(),
            url_presets: Vec::new(),
            content_type: default_content_type(),
            tags: String::new(),
            tags_presets: Vec::new(),
            max_resolution: default_res(),
            language: default_lang(),
            cookies_browser: String::new(),
            download_dir: String::new(),
            keep_files: false,
            prevent_sleep: true,
            delay: default_delay(),
            rapid_delay: default_rapid_delay(),
            rapid_mode: false,
            auto_derive: false,
            auto_derive_interval: default_auto_derive_interval(),
            dark_mode: false,
            reverse_playlist: false,
            spn_screenshot: true,
            spn_outlinks: false,
            spn_personal: true,
            spn_delay: default_spn_delay(),
            extra: BTreeMap::new(),
        }
    }
}

impl AppSettings {
    pub fn load(paths: &AppPaths) -> Self {
        let p = paths.settings_path();
        let mut s = if let Ok(raw) = fs::read_to_string(&p) {
            let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
            match serde_json::from_str::<AppSettings>(trimmed) {
                Ok(parsed) => parsed,
                Err(_) => {
                    let _ = fs::copy(&p, p.with_extension("json.corrupt.bak"));
                    AppSettings::default()
                }
            }
        } else {
            AppSettings::default()
        };

        if s.ledger_presets.is_empty() {
            s.ledger_presets.insert("Main Archive".to_string(), "archive.txt".to_string());
        }
        if !s.ledger_presets.contains_key("Main Archive") && paths.default_ledger_path().exists() {
            s.ledger_presets.insert("Main Archive".to_string(), "archive.txt".to_string());
        }
        if !s.ledger_presets.contains_key(&s.ledger_name) {
            if let Some((k, v)) = s.ledger_presets.iter().next() {
                s.ledger_name = k.clone();
                s.ledger_file = v.clone();
            }
        } else if let Some(v) = s.ledger_presets.get(&s.ledger_name) {
            s.ledger_file = v.clone();
        }
        if s.download_dir.trim().is_empty() {
            s.download_dir = paths.data_dir.to_string_lossy().to_string();
        }
        if s.update_branch.trim().is_empty() {
            s.update_branch = default_update_branch();
        }
        s.delay = s.delay.clamp(1, 1440);
        s.rapid_delay = s.rapid_delay.clamp(1, 1440);
        s.auto_derive_interval = s.auto_derive_interval.clamp(1, 1440);
        s.spn_delay = s.spn_delay.clamp(1, 300);
        s
    }

    pub fn save(&self, paths: &AppPaths) -> std::io::Result<()> {
        let p = paths.settings_path();
        if let Some(parent) = p.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        atomic_write(&p, json.as_bytes())
    }

    pub fn active_ledger_path(&self, paths: &AppPaths) -> PathBuf {
        let raw = self
            .ledger_presets
            .get(&self.ledger_name)
            .map(|s| s.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(self.ledger_file.as_str());
        paths.resolve_ledger_path(raw)
    }
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let pid = std::process::id();
    let tmp = path.with_file_name(format!(".{name}.{pid}.tmp"));
    fs::write(&tmp, bytes)?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

pub fn extract_url_from_preset(raw: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\((https?://[^)]+)\)\s*$").unwrap());
    let trimmed = raw.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_string();
    }
    if let Some(caps) = re.captures(trimmed) {
        caps[1].to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn is_channel_content_type_eligible(raw_url_or_preset: &str) -> bool {
    let url = extract_url_from_preset(raw_url_or_preset).to_lowercase();
    !(url.contains("playlist?list=")
        || url.contains("watch?v=")
        || url.contains("&v=")
        || url.contains("youtu.be/")
        || url.contains("/shorts/")
        || url.contains("/live/"))
}

/// Applies YouTube channel tab suffix (`/videos`, `/streams`, `/shorts`) while preserving query params.
pub fn apply_content_type_to_url(url: &str, content_type: &str) -> String {
    let suffix = match content_type {
        "Videos" => "/videos",
        "Live" => "/streams",
        "Shorts" => "/shorts",
        _ => return url.to_string(),
    };
    if !is_channel_content_type_eligible(url) {
        return url.to_string();
    }
    static TAB_RE: OnceLock<Regex> = OnceLock::new();
    let re = TAB_RE.get_or_init(|| Regex::new(r"(?i)/(videos|shorts|streams|live)/?$").unwrap());
    if let Ok(mut parsed) = reqwest::Url::parse(url) {
        let trimmed = re.replace(parsed.path(), "");
        let base = trimmed.trim_end_matches('/');
        parsed.set_path(&format!("{base}{suffix}"));
        parsed.to_string()
    } else {
        let base = re.replace(url.trim_end_matches('/'), "");
        format!("{}{suffix}", base.trim_end_matches('/'))
    }
}

pub fn rename_url_preset_entry(entry: &str, new_title: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\(([^)]+)\)\s*$").unwrap());
    let caps = re.captures(entry)?;
    let url = &caps[1];
    let clean = new_title.trim();
    if clean.is_empty() {
        return None;
    }
    Some(format!("{clean} ({url})"))
}

pub fn extract_lang_code(raw: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?i)\(([a-z0-9]{2,3})\)").unwrap());
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.to_lowercase().starts_with("none") {
        return None;
    }
    if let Some(caps) = re.captures(trimmed) {
        Some(caps[1].to_lowercase())
    } else {
        Some(trimmed.to_lowercase())
    }
}

pub fn format_for_resolution(max_resolution: &str) -> &'static str {
    match max_resolution {
        "480p" => "bestvideo[height<=480]+bestaudio/best[height<=480]/best",
        "720p" => "bestvideo[height<=720]+bestaudio/best[height<=720]/best",
        "1080p (Recommended)" => "bestvideo[height<=1080]+bestaudio/best[height<=1080]/best",
        "1440p (2K)" => "bestvideo[height<=1440]+bestaudio/best[height<=1440]/best",
        "2160p (4K)" => "bestvideo[height<=2160]+bestaudio/best[height<=2160]/best",
        "Best Available (No limit)" => "bestvideo+bestaudio/best",
        _ => "bestvideo[height<=1080]+bestaudio/best[height<=1080]/best",
    }
}

#[derive(Debug, Error)]
pub enum IaConfigError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("INI parse error: {0}")]
    Ini(#[from] ini::Error),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IaCredentials {
    pub access: String,
    pub secret: String,
    pub logged_in_user: String,
    pub logged_in_sig: String,
    pub screenname: String,
}

impl IaCredentials {
    pub fn has_s3_keys(&self) -> bool {
        !self.access.trim().is_empty() && !self.secret.trim().is_empty()
    }

    pub fn auth_header(&self) -> Option<String> {
        if self.has_s3_keys() {
            Some(format!("LOW {}:{}", self.access.trim(), self.secret.trim()))
        } else {
            None
        }
    }

    pub fn masked_access(&self) -> String {
        let a = self.access.trim();
        if a.chars().count() >= 4 {
            let prefix: String = a.chars().take(4).collect();
            format!("{prefix}***")
        } else if !a.is_empty() {
            "Connected".to_string()
        } else {
            String::new()
        }
    }

    pub fn fallback_username(&self) -> Option<String> {
        if !self.logged_in_user.trim().is_empty() {
            Some(self.logged_in_user.trim().to_string())
        } else if !self.screenname.trim().is_empty() {
            Some(self.screenname.trim().to_string())
        } else {
            None
        }
    }
}

/// Resolves the `ia.ini` path matching `internetarchive.config.parse_config_file`:
/// 1. `IA_CONFIG_FILE`
/// 2. `$XDG_CONFIG_HOME/internetarchive/ia.ini` (when absolute)
/// 3. `~/.config/internetarchive/ia.ini`
/// 4. `~/.config/ia.ini`
/// 5. `~/.ia`
pub fn resolve_ia_config_path() -> PathBuf {
    if let Some(env_file) = std::env::var("IA_CONFIG_FILE").ok().filter(|s| !s.trim().is_empty()) {
        return PathBuf::from(env_file.trim());
    }
    let home = directories::BaseDirs::new()
        .map(|b| b.home_dir().to_path_buf())
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));

    let xdg_base = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let xdg_file = xdg_base.join("internetarchive").join("ia.ini");
    for c in [xdg_file.clone(), home.join(".config").join("ia.ini"), home.join(".ia")] {
        if c.is_file() {
            return c;
        }
    }
    xdg_file
}

pub fn load_ia_credentials_from(path: &Path) -> IaCredentials {
    if !path.is_file() {
        return IaCredentials::default();
    }
    let Ok(conf) = ini::Ini::load_from_file_noescape(path) else {
        return IaCredentials::default();
    };
    let s3 = conf.section(Some("s3"));
    let cookies = conf.section(Some("cookies"));
    let general = conf.section(Some("general"));
    IaCredentials {
        access: s3.and_then(|s| s.get("access")).unwrap_or("").trim().to_string(),
        secret: s3.and_then(|s| s.get("secret")).unwrap_or("").trim().to_string(),
        logged_in_user: cookies
            .and_then(|s| s.get("logged-in-user"))
            .unwrap_or("")
            .trim()
            .to_string(),
        logged_in_sig: cookies
            .and_then(|s| s.get("logged-in-sig"))
            .unwrap_or("")
            .trim()
            .to_string(),
        screenname: general
            .and_then(|s| s.get("screenname"))
            .unwrap_or("")
            .trim()
            .to_string(),
    }
}

pub fn load_ia_credentials() -> IaCredentials {
    load_ia_credentials_from(&resolve_ia_config_path())
}

/// Merges credentials into an existing `ia.ini` while preserving unknown sections & keys.
pub fn write_ia_credentials_to(path: &Path, creds: &IaCredentials) -> Result<(), IaConfigError> {
    let mut conf = if path.is_file() {
        match ini::Ini::load_from_file_noescape(path) {
            Ok(parsed) => parsed,
            Err(_) => {
                let _ = fs::copy(path, path.with_extension("ini.corrupt.bak"));
                ini::Ini::new()
            }
        }
    } else {
        ini::Ini::new()
    };

    conf.with_section(Some("s3"))
        .set("access", creds.access.trim())
        .set("secret", creds.secret.trim());

    if !creds.logged_in_user.trim().is_empty() || !creds.logged_in_sig.trim().is_empty() {
        let mut sec = conf.with_section(Some("cookies"));
        if !creds.logged_in_user.trim().is_empty() {
            sec.set("logged-in-user", creds.logged_in_user.trim());
        }
        if !creds.logged_in_sig.trim().is_empty() {
            sec.set("logged-in-sig", creds.logged_in_sig.trim());
        }
    }

    if !creds.screenname.trim().is_empty() {
        conf.with_section(Some("general"))
            .set("screenname", creds.screenname.trim());
    }

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut buf = Vec::new();
    conf.write_to_policy(&mut buf, ini::EscapePolicy::Nothing)?;
    atomic_write(path, &buf)?;
    Ok(())
}

pub fn write_ia_credentials(creds: &IaCredentials) -> Result<PathBuf, IaConfigError> {
    let path = resolve_ia_config_path();
    write_ia_credentials_to(&path, creds)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::for_dir(dir.path());
        let fixture = include_str!("../../../tests/fixtures/settings_v182.json");
        fs::write(paths.settings_path(), fixture).unwrap();

        let loaded = AppSettings::load(&paths);
        assert_eq!(loaded.github_repo, "BaDoingleZoinks/Archiver");
        assert_eq!(loaded.ledger_presets.len(), 2);
        assert_eq!(loaded.language, "Spanish (spa)");
        assert!(loaded.dark_mode);
        assert_eq!(loaded.delay, 20);
        assert_eq!(loaded.spn_delay, 10);

        loaded.save(&paths).unwrap();
        let reloaded = AppSettings::load(&paths);
        assert_eq!(reloaded.tags_presets, loaded.tags_presets);
        assert_eq!(reloaded.url_presets, loaded.url_presets);
    }

    #[test]
    fn url_and_lang_helpers_match_python() {
        assert_eq!(
            extract_url_from_preset("My Playlist (https://www.youtube.com/playlist?list=PL123)"),
            "https://www.youtube.com/playlist?list=PL123"
        );
        assert_eq!(
            rename_url_preset_entry("Old (https://youtube.com/playlist?list=PL1)", "New Name"),
            Some("New Name (https://youtube.com/playlist?list=PL1)".to_string())
        );
        assert_eq!(extract_lang_code("Spanish (spa)"), Some("spa".to_string()));
        assert_eq!(extract_lang_code("None"), None);
        assert_eq!(extract_lang_code("None (Clear Language)"), None);
        assert_eq!(extract_lang_code("cat"), Some("cat".to_string()));
        assert_eq!(
            format_for_resolution("720p"),
            "bestvideo[height<=720]+bestaudio/best[height<=720]/best"
        );
        assert!(is_channel_content_type_eligible("https://www.youtube.com/@argenvia"));
        assert!(!is_channel_content_type_eligible("https://www.youtube.com/playlist?list=PL1"));
        assert!(!is_channel_content_type_eligible("https://youtu.be/abc123"));
        assert_eq!(
            apply_content_type_to_url("https://www.youtube.com/@argenvia/videos?sort=dd", "Shorts"),
            "https://www.youtube.com/@argenvia/shorts?sort=dd"
        );
        assert_eq!(
            apply_content_type_to_url("https://www.youtube.com/@argenvia", "Live"),
            "https://www.youtube.com/@argenvia/streams"
        );
    }

    #[test]
    fn ia_ini_preserves_unknown_sections_and_builds_auth_header() {
        let dir = tempfile::tempdir().unwrap();
        let ini_path = dir.path().join("ia.ini");
        let fixture = include_str!("../../../tests/fixtures/mock_ia.ini");
        fs::write(&ini_path, fixture).unwrap();

        let mut creds = load_ia_credentials_from(&ini_path);
        assert_eq!(creds.access, "FAKE_ACCESS_1234");
        assert_eq!(creds.auth_header().as_deref(), Some("LOW FAKE_ACCESS_1234:FAKE_SECRET_5678"));
        assert_eq!(creds.masked_access(), "FAKE***");

        creds.access = "NEW_ACCESS_9999".to_string();
        write_ia_credentials_to(&ini_path, &creds).unwrap();

        let raw = fs::read_to_string(&ini_path).unwrap();
        assert!(raw.contains("[custom]"), "unknown section must be preserved");
        assert!(raw.contains("keep_me=yes") || raw.contains("keep_me = yes"));
        let reloaded = load_ia_credentials_from(&ini_path);
        assert_eq!(reloaded.access, "NEW_ACCESS_9999");
        assert_eq!(reloaded.screenname, "tester");
    }

    #[test]
    fn atomic_write_replaces_existing_file_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("data.json");
        fs::write(&target, b"old").unwrap();
        atomic_write(&target, b"new-content").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new-content");
    }
}
