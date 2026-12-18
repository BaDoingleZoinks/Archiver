use chrono::Local;
use regex::Regex;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

/// Normalizes titles by stripping accents, symbols, and whitespace for duplicate matching.
/// Exact parity with Python `normalize_title()` (NFKD -> ASCII ignore -> [^a-zA-Z0-9] -> lower).
pub fn normalize_title(text: &str) -> String {
    text.nfkd()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Builds the Archive.org identifier (`yt-archive-<id>`, lowercased, non `[a-z0-9-]` -> `-`).
pub fn sanitize_identifier(video_id: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"[^a-z0-9\-]").unwrap());
    let raw = format!("yt-archive-{video_id}").to_lowercase();
    re.replace_all(&raw, "-").into_owned()
}

pub fn safe_ledger_filename(friendly_name: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"[^a-zA-Z0-9_\-]").unwrap());
    let lowered = friendly_name.to_lowercase();
    let base = re.replace_all(&lowered, "_");
    format!("{base}.txt")
}

pub fn read_ledger_ids(path: &Path) -> HashSet<String> {
    let mut ids = HashSet::new();
    let Ok(content) = fs::read_to_string(path) else {
        return ids;
    };
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("youtube ")
            && let Some(id) = rest.split_whitespace().next() {
                ids.insert(id.to_string());
            }
    }
    ids
}

pub fn ensure_ledger_exists(path: &Path, friendly_name: &str) -> std::io::Result<()> {
    if !path.exists() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let now = Local::now().format("%Y-%m-%d %H:%M:%S");
        let content = format!("# Archive Ledger: {friendly_name}\n# Created {now}\n\n\n");
        fs::write(path, content)?;
    }
    Ok(())
}

pub fn append_ledger_entry(
    path: &Path,
    title: &str,
    video_id: &str,
    reason_label: &str,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    let now = Local::now().format("%Y-%m-%d %H:%M:%S");
    let block = if reason_label.is_empty() {
        format!("# {title}\nyoutube {video_id}\n\n\n")
    } else {
        format!("# {title} ({reason_label}: {now})\nyoutube {video_id}\n\n\n")
    };
    f.write_all(block.as_bytes())
}

pub fn clone_ledger_to_temp(active_path: &Path, temp_path: &Path) -> std::io::Result<()> {
    if active_path.exists() {
        if let Some(parent) = temp_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(active_path, temp_path)?;
    } else if temp_path.exists() {
        fs::remove_file(temp_path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_title_matches_python() {
        assert_eq!(
            normalize_title("Línea Roca — Plaza Constitución! (1998)"),
            "linearocaplazaconstitucion1998"
        );
        assert_eq!(normalize_title("España & Café"), "espanacafe");
        assert_eq!(normalize_title(""), "");
    }

    #[test]
    fn identifier_and_ledger_io() {
        assert_eq!(sanitize_identifier("AbCdEf_1234"), "yt-archive-abcdef-1234");
        assert_eq!(safe_ledger_filename("Trenes Archive!"), "trenes_archive_.txt");

        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("archive.txt");
        let fixture = include_str!("../../../tests/fixtures/archive_sample.txt");
        fs::write(&ledger, fixture).unwrap();

        let ids = read_ledger_ids(&ledger);
        assert!(ids.contains("AbCdEf_1234"));
        assert!(ids.contains("zyxwv-98765"));

        append_ledger_entry(&ledger, "New Video", "newVid_0001", "Archived").unwrap();
        let updated = read_ledger_ids(&ledger);
        assert!(updated.contains("newVid_0001"));
    }
}
