use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryEntry {
    pub date_str: String,
    pub ts: f64,
    pub vid: String,
    pub title: String,
    pub ledger: String,
}

pub fn canonical_vid_key(vid: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"[^a-z0-9]").unwrap());
    re.replace_all(&vid.to_lowercase(), "").into_owned()
}

fn prefers_variant(candidate: &str, existing: &str) -> bool {
    let has_rich = |s: &str| s.chars().any(|c| c.is_ascii_uppercase()) || s.contains('_');
    has_rich(candidate) && !has_rich(existing)
}

fn sanitize_history_field(s: &str) -> String {
    s.chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect::<String>()
        .replace(" | ", " - ")
        .trim()
        .to_string()
}

/// Parses Archive.org date strings (`YYYY-MM-DDTHH:MM:SSZ`, RFC 3339 with offset, `YYYY-MM-DD HH:MM:SS`, `YYYY-MM-DD`) into UTC epoch seconds.
pub fn parse_ia_date(date_str: &str) -> f64 {
    let s = date_str.trim();
    if s.is_empty() {
        return 0.0;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        return dt.timestamp() as f64;
    }
    let slice: String = s.chars().take(19).collect();
    for fmt in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(&slice, fmt) {
            return Utc.from_utc_datetime(&dt).timestamp() as f64;
        }
    }
    if let Ok(d) = NaiveDate::parse_from_str(s.chars().take(10).collect::<String>().as_str(), "%Y-%m-%d")
        && let Some(dt) = d.and_hms_opt(0, 0, 0) {
            return Utc.from_utc_datetime(&dt).timestamp() as f64;
        }
    0.0
}

pub fn format_epoch_local(epoch_secs: f64) -> String {
    let secs = epoch_secs.floor() as i64;
    if let Some(utc) = Utc.timestamp_opt(secs, 0).single() {
        utc.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string()
    } else {
        Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
    }
}

pub fn load_history_lines(path: &Path) -> String {
    let Ok(raw) = fs::read_to_string(path) else {
        return "No archives recorded yet.".to_string();
    };
    let mut out = String::new();
    for line in raw.lines() {
        let clean = line.trim();
        if clean.is_empty() {
            continue;
        }
        let parts: Vec<&str> = clean.split(" | ").collect();
        if parts.len() >= 5 {
            out.push_str(&format!("{} | {} | {} | [Ledger: {}]\n\n", parts[0], parts[2], parts[3], parts[4]));
        } else if parts.len() >= 4 {
            out.push_str(&format!("{} | {} | {}\n\n", parts[0], parts[2], parts[3]));
        } else {
            out.push_str(clean);
            out.push_str("\n\n");
        }
    }
    if out.is_empty() {
        "No archives recorded yet.".to_string()
    } else {
        out
    }
}

pub fn load_history_map_dedup(path: &Path) -> HashMap<String, HistoryEntry> {
    let mut map: HashMap<String, HistoryEntry> = HashMap::new();
    let Ok(raw) = fs::read_to_string(path) else {
        return map;
    };
    for line in raw.lines() {
        let parts: Vec<&str> = line.trim().split(" | ").collect();
        if parts.len() < 4 {
            continue;
        }
        let date_str = parts[0].trim_matches(|c| c == '[' || c == ']').to_string();
        let ts = parts[1]
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let raw_vid = parts[2].trim().to_string();
        let raw_title = parts[3].trim().to_string();
        let raw_ledger = parts.get(4).map(|s| s.trim().to_string()).unwrap_or_default();

        let key = canonical_vid_key(&raw_vid);
        if let Some(curr) = map.get_mut(&key) {
            if prefers_variant(&raw_vid, &curr.vid) {
                curr.vid = raw_vid;
            }
            if !raw_ledger.is_empty() && curr.ledger.is_empty() {
                curr.ledger = raw_ledger;
            }
        } else {
            map.insert(
                key,
                HistoryEntry {
                    date_str,
                    ts,
                    vid: raw_vid,
                    title: raw_title,
                    ledger: raw_ledger,
                },
            );
        }
    }
    map
}

pub fn last_local_upload_time(path: &Path) -> f64 {
    let Ok(raw) = fs::read_to_string(path) else {
        return 0.0;
    };
    raw.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .and_then(|last| {
            let parts: Vec<&str> = last.trim().split(" | ").collect();
            parts.get(1)?.trim().parse::<f64>().ok().filter(|v| v.is_finite())
        })
        .unwrap_or(0.0)
}

pub fn append_history_entry(path: &Path, entry: &HistoryEntry) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    let ledger_label = if entry.ledger.trim().is_empty() {
        String::new()
    } else {
        sanitize_history_field(&entry.ledger)
    };
    let clean_vid = sanitize_history_field(&entry.vid);
    let clean_title = sanitize_history_field(&entry.title);
    let clean_date = sanitize_history_field(&entry.date_str);
    let ts = if entry.ts.is_finite() { entry.ts } else { 0.0 };
    writeln!(
        f,
        "[{clean_date}] | {ts} | {clean_vid} | {clean_title} | {ledger_label}"
    )
}

/// Merges Archive.org search result dicts into `archive_history.log`, deduplicating case-insensitively
/// while preferring mixed-case/underscore video IDs and enriching missing `ledger` tags.
/// Returns `(added, enriched, total, newest_ts, search_vid_keys)`.
pub fn merge_remote_history(
    path: &Path,
    remote_items: &[Value],
) -> std::io::Result<(usize, usize, usize, f64, std::collections::HashSet<String>)> {
    let mut existing = load_history_map_dedup(path);
    let mut added = 0usize;
    let mut enriched = 0usize;
    let mut search_vid_keys = std::collections::HashSet::new();

    for item in remote_items {
        let ident = item.get("identifier").and_then(Value::as_str).unwrap_or("");
        if !ident.to_lowercase().starts_with("yt-archive-") {
            continue;
        }
        let ia_vid = ident[11..].trim();
        if ia_vid.is_empty() {
            continue;
        }
        let key = canonical_vid_key(ia_vid);
        search_vid_keys.insert(key.clone());
        let raw_ledger = match item.get("ledger") {
            Some(Value::String(s)) => s.trim().to_string(),
            Some(Value::Array(arr)) => arr
                .first()
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            _ => String::new(),
        };
        let ledger_tag = if raw_ledger.is_empty() {
            "Main Archive".to_string()
        } else {
            raw_ledger.clone()
        };

        if let Some(curr) = existing.get_mut(&key) {
            if curr.ledger.is_empty() && !raw_ledger.is_empty() {
                curr.ledger = ledger_tag;
                enriched += 1;
            }
            continue;
        }

        let raw_title = crate::cache::value_to_single_string(item.get("title"));
        let title = if raw_title.is_empty() {
            "Unknown Title".to_string()
        } else {
            sanitize_history_field(&raw_title)
        };
        let date_raw = crate::cache::value_to_single_string(
            item.get("addeddate")
                .or_else(|| item.get("publicdate"))
                .or_else(|| item.get("date")),
        );
        let parsed_ts = parse_ia_date(&date_raw);
        let ts = if parsed_ts > 0.0 { parsed_ts } else { 0.0 };
        let date_str = if ts > 0.0 {
            format_epoch_local(ts)
        } else {
            String::new()
        };

        existing.insert(
            key,
            HistoryEntry {
                date_str,
                ts,
                vid: ia_vid.to_string(),
                title,
                ledger: ledger_tag,
            },
        );
        added += 1;
    }

    let mut sorted: Vec<HistoryEntry> = existing.into_values().collect();
    sorted.sort_by(|a, b| a.ts.total_cmp(&b.ts));

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut buf = String::new();
    for e in &sorted {
        let ledger_str = sanitize_history_field(&e.ledger);
        let clean_vid = sanitize_history_field(&e.vid);
        let clean_title = sanitize_history_field(&e.title);
        let clean_date = sanitize_history_field(&e.date_str);
        let ts = if e.ts.is_finite() { e.ts } else { 0.0 };
        buf.push_str(&format!(
            "[{clean_date}] | {ts} | {clean_vid} | {clean_title} | {ledger_str}\n"
        ));
    }
    crate::config::atomic_write(path, buf.as_bytes())?;
    let newest_ts = sorted.last().map(|e| e.ts).unwrap_or(0.0);
    Ok((added, enriched, sorted.len(), newest_ts, search_vid_keys))
}

pub fn save_history_map(path: &Path, map: &HashMap<String, HistoryEntry>) -> std::io::Result<f64> {
    let mut sorted: Vec<&HistoryEntry> = map.values().collect();
    sorted.sort_by(|a, b| a.ts.total_cmp(&b.ts));
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut buf = String::new();
    for e in &sorted {
        let ledger_str = sanitize_history_field(&e.ledger);
        let clean_vid = sanitize_history_field(&e.vid);
        let clean_title = sanitize_history_field(&e.title);
        let clean_date = sanitize_history_field(&e.date_str);
        let ts = if e.ts.is_finite() { e.ts } else { 0.0 };
        buf.push_str(&format!(
            "[{clean_date}] | {ts} | {clean_vid} | {clean_title} | {ledger_str}\n"
        ));
    }
    crate::config::atomic_write(path, buf.as_bytes())?;
    Ok(sorted.last().map(|e| e.ts).unwrap_or(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_prefers_mixed_case_and_enriches_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let hist = dir.path().join("archive_history.log");
        fs::write(&hist, include_str!("../../../tests/fixtures/archive_history_sample.log")).unwrap();

        let map = load_history_map_dedup(&hist);
        assert_eq!(map.len(), 2);
        let entry = map.get(&canonical_vid_key("abcdef-1234")).unwrap();
        assert_eq!(entry.vid, "AbCdEf_1234");
        assert_eq!(entry.ledger, "Main Archive");
    }

    #[test]
    fn merge_remote_adds_new_and_sorts_chronologically() {
        let dir = tempfile::tempdir().unwrap();
        let hist = dir.path().join("archive_history.log");
        let remote = vec![
            serde_json::json!({
                "identifier": "yt-archive-newvid-1",
                "title": "New Video",
                "addeddate": "2026-02-01T10:00:00Z",
                "ledger": "Trains Archive"
            }),
            serde_json::json!({
                "identifier": "legacy-not-yt",
                "title": "Skip Me"
            }),
        ];
        let (added, _enriched, total, newest, keys) = merge_remote_history(&hist, &remote).unwrap();
        assert_eq!(added, 1);
        assert_eq!(total, 1);
        assert!(keys.contains(&canonical_vid_key("newvid-1")));
        assert_eq!(newest, parse_ia_date("2026-02-01T10:00:00Z"));
        let txt = fs::read_to_string(&hist).unwrap();
        assert!(txt.contains("newvid-1 | New Video | Trains Archive"));
    }

    #[test]
    fn parse_ia_date_formats() {
        let t1 = parse_ia_date("2026-01-15T10:05:00Z");
        let t2 = parse_ia_date("2026-01-15 10:05:00");
        assert!(t1 > 0.0);
        assert_eq!(t1, t2);
        assert!(parse_ia_date("2026-01-15") > 0.0);
        assert_eq!(parse_ia_date("not-a-date"), 0.0);
    }
}
