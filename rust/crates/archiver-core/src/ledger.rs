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
    let lowered = friendly_name.trim().to_lowercase();
    let mut base = re.replace_all(&lowered, "_").into_owned();
    if base.is_empty() {
        base = "ledger".into();
    }
    const RESERVED: &[&str] = &[
        "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
        "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
    ];
    if RESERVED.contains(&base.as_str()) {
        base.push('_');
    }
    format!("{base}.txt")
}

pub fn read_ledger_ids(path: &Path) -> HashSet<String> {
    let mut ids = HashSet::new();
    let Ok(content) = fs::read_to_string(path) else {
        return ids;
    };
    for line in content.lines() {
        let trimmed = line.trim_start_matches('\u{feff}').trim();
        if let Some(rest) = trimmed.strip_prefix("youtube ")
            && let Some(id) = rest.split_whitespace().next() {
                ids.insert(id.to_string());
            }
    }
    ids
}

pub fn ensure_ledger_exists(path: &Path, friendly_name: &str) -> std::io::Result<()> {
    if !path.exists() {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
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
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    let now = Local::now().format("%Y-%m-%d %H:%M:%S");
    let clean_title: String = title
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect();
    let clean_id: String = video_id.split_whitespace().collect();
    let block = if reason_label.is_empty() {
        format!("# {clean_title}\nyoutube {clean_id}\n\n\n")
    } else {
        format!("# {clean_title} ({reason_label}: {now})\nyoutube {clean_id}\n\n\n")
    };
    f.write_all(block.as_bytes())
}

pub fn clone_ledger_to_temp(active_path: &Path, temp_path: &Path) -> std::io::Result<()> {
    if active_path.exists() {
        if let Some(parent) = temp_path.parent()
            && !parent.as_os_str().is_empty()
        {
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

        // Safe filenames, BOM stripping, and newline sanitization
        assert_eq!(safe_ledger_filename(""), "ledger.txt");
        assert_eq!(safe_ledger_filename("CON"), "con_.txt");
        let bom_ledger = dir.path().join("bom.txt");
        fs::write(&bom_ledger, "\u{feff}youtube bomId_123\n").unwrap();
        assert!(read_ledger_ids(&bom_ledger).contains("bomId_123"));
        append_ledger_entry(&bom_ledger, "Line1\nLine2\r\nLine3", "cleanId", "Archived").unwrap();
        let raw = fs::read_to_string(&bom_ledger).unwrap();
        assert!(raw.contains("# Line1 Line2  Line3 (Archived:"));
    }
}
