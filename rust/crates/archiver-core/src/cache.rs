use crate::config::atomic_write;
use crate::ledger::sanitize_identifier;
use chrono::{Local, NaiveDateTime, TimeZone};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

fn deserialize_string_or_list_first<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(value_to_single_string(val.as_ref()))
}

fn deserialize_string_or_vec<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(match val {
        Some(Value::Array(arr)) => arr
            .into_iter()
            .map(|v| value_to_single_string(Some(&v)))
            .filter(|s| !s.is_empty())
            .collect(),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                Vec::new()
            } else {
                vec![t.to_string()]
            }
        }
        _ => Vec::new(),
    })
}

pub fn value_to_single_string(val: Option<&Value>) -> String {
    match val {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Array(arr)) => arr
            .first()
            .map(|v| value_to_single_string(Some(v)))
            .unwrap_or_default(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Object(_)) => String::new(),
    }
}

pub fn value_to_joined_string(val: Option<&Value>) -> String {
    match val {
        Some(Value::Array(arr)) => arr
            .iter()
            .map(|v| value_to_single_string(Some(v)))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        other => value_to_single_string(other),
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CachedItem {
    #[serde(default)]
    pub identifier: String,
    #[serde(default, deserialize_with = "deserialize_string_or_list_first")]
    pub video_id: String,
    #[serde(default, deserialize_with = "deserialize_string_or_list_first")]
    pub title: String,
    #[serde(default, deserialize_with = "deserialize_string_or_vec")]
    pub tags: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_string_or_list_first")]
    pub language: String,
    #[serde(default, deserialize_with = "deserialize_string_or_list_first")]
    pub date: String,
    #[serde(default, deserialize_with = "deserialize_string_or_list_first")]
    pub source: String,
    #[serde(default, deserialize_with = "deserialize_string_or_list_first")]
    pub ledger: String,
    #[serde(default, deserialize_with = "deserialize_string_or_list_first")]
    pub creator: String,
    #[serde(default)]
    pub derivation_pending: bool,
    #[serde(default)]
    pub derivation_state: Option<String>,
    #[serde(default, deserialize_with = "deserialize_string_or_list_first")]
    pub last_updated: String,
}

impl CachedItem {
    pub fn effective_derivation_state(&self) -> Option<&str> {
        if let Some(ref s) = self.derivation_state
            && !s.trim().is_empty()
        {
            return Some(s.trim());
        }
        if self.derivation_pending {
            Some("needs_derivation")
        } else {
            None
        }
    }
}

pub type MetadataCache = BTreeMap<String, CachedItem>;

pub fn load_metadata_cache(path: &Path) -> MetadataCache {
    let Ok(raw) = fs::read_to_string(path) else {
        return MetadataCache::new();
    };
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    match serde_json::from_str::<MetadataCache>(trimmed) {
        Ok(parsed) => parsed,
        Err(_) => {
            let _ = fs::copy(path, path.with_extension("json.corrupt.bak"));
            MetadataCache::new()
        }
    }
}

pub fn save_metadata_cache(path: &Path, cache: &MetadataCache) -> std::io::Result<()> {
    let json = serde_json::to_string_pretty(cache)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    atomic_write(path, json.as_bytes())
}

#[derive(Debug, Clone, PartialEq)]
pub struct MetaTableItem {
    pub identifier: String,
    pub video_id: String,
    pub title: String,
    pub date: String,
    pub timestamp: f64,
    pub tags: Vec<String>,
    pub language: String,
    pub status: String,
    pub source: String,
    pub creator: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFilter {
    All,
    AppUploads,
    Legacy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortColumn {
    Sel,
    Date,
    Id,
    Title,
    Lang,
    Tags,
    Status,
    Creator,
}

pub fn build_table_items(cache: &MetadataCache, history_path: &Path) -> Vec<MetaTableItem> {
    let mut history_map: BTreeMap<String, (String, f64, String)> = BTreeMap::new();
    if let Ok(raw) = fs::read_to_string(history_path) {
        for line in raw.lines() {
            let parts: Vec<&str> = line.trim().split(" | ").collect();
            if parts.len() >= 4 {
                let date_str = parts[0].trim_matches(|c| c == '[' || c == ']').to_string();
                let epoch = parts[1]
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .unwrap_or(0.0);
                let vid = parts[2].trim().to_string();
                let hist_ident = sanitize_identifier(&vid);
                history_map.insert(hist_ident, (date_str, epoch, vid));
            }
        }
    }

    let mut items = Vec::with_capacity(cache.len());
    for (ident, cached) in cache {
        let hist = history_map.get(&ident.to_lowercase());
        let video_id = hist
            .map(|h| h.2.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| cached.video_id.clone());
        let date = hist
            .map(|h| h.0.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| cached.date.clone());
        let mut timestamp = hist.map(|h| h.1).unwrap_or(0.0);
        if timestamp == 0.0 && !date.is_empty() {
            let s = date.trim().replace('T', " ").replace('Z', "");
            let slice: String = s.chars().take(19).collect();
            if let Ok(dt) = NaiveDateTime::parse_from_str(&slice, "%Y-%m-%d %H:%M:%S")
                && let Some(loc) = Local.from_local_datetime(&dt).earliest()
            {
                timestamp = loc.timestamp() as f64;
            } else if let Ok(d) = chrono::NaiveDate::parse_from_str(
                s.chars().take(10).collect::<String>().as_str(),
                "%Y-%m-%d",
            ) && let Some(dt) = d.and_hms_opt(0, 0, 0)
                && let Some(loc) = Local.from_local_datetime(&dt).earliest()
            {
                timestamp = loc.timestamp() as f64;
            }
        }
        let source = if !cached.source.is_empty() {
            cached.source.clone()
        } else if ident.to_lowercase().starts_with("yt-archive-") {
            "app".to_string()
        } else {
            "legacy".to_string()
        };
        let mut status = if source == "app" { "Ready" } else { "Legacy" }.to_string();
        match cached.effective_derivation_state() {
            Some("needs_derivation") => status = "⚠ Needs Derivation".to_string(),
            Some("queued") => status = "⏳ Deriv Queued".to_string(),
            Some("error") => status = "✗ Error (Deriv)".to_string(),
            Some("derived") => {}
            _ => {}
        }
        items.push(MetaTableItem {
            identifier: ident.clone(),
            video_id,
            title: if cached.title.is_empty() {
                "Unknown Title".to_string()
            } else {
                cached.title.clone()
            },
            date,
            timestamp,
            tags: cached.tags.clone(),
            language: cached.language.clone(),
            status,
            source,
            creator: cached.creator.clone(),
        });
    }
    items
}

pub fn filter_table_items(
    items: &[MetaTableItem],
    query: &str,
    source_filter: SourceFilter,
) -> Vec<MetaTableItem> {
    let q = query.trim().to_lowercase();
    items
        .iter()
        .filter(|item| match source_filter {
            SourceFilter::All => true,
            SourceFilter::AppUploads => item.source == "app",
            SourceFilter::Legacy => item.source == "legacy",
        })
        .filter(|item| {
            if q.is_empty() {
                return true;
            }
            item.title.to_lowercase().contains(&q)
                || item.identifier.to_lowercase().contains(&q)
                || item.video_id.to_lowercase().contains(&q)
                || item.tags.iter().any(|t| t.to_lowercase().contains(&q))
                || item.language.to_lowercase().contains(&q)
                || item.creator.to_lowercase().contains(&q)
        })
        .cloned()
        .collect()
}

/// Sorts table items by column.
/// Fixes Python bug where `SortColumn::Creator` silently fell back to timestamp.
pub fn sort_table_items(
    items: &mut [MetaTableItem],
    col: SortColumn,
    reverse: bool,
    selected_ids: &HashSet<String>,
) {
    items.sort_by(|a, b| {
        let ord = match col {
            SortColumn::Sel => selected_ids
                .contains(&a.identifier)
                .cmp(&selected_ids.contains(&b.identifier)),
            SortColumn::Date => a.timestamp.total_cmp(&b.timestamp),
            SortColumn::Id => {
                let ak = if a.video_id.is_empty() { &a.identifier } else { &a.video_id };
                let bk = if b.video_id.is_empty() { &b.identifier } else { &b.video_id };
                ak.to_lowercase().cmp(&bk.to_lowercase())
            }
            SortColumn::Title => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
            SortColumn::Lang => a.language.to_lowercase().cmp(&b.language.to_lowercase()),
            SortColumn::Tags => a.tags.join(", ").to_lowercase().cmp(&b.tags.join(", ").to_lowercase()),
            SortColumn::Status => a.status.to_lowercase().cmp(&b.status.to_lowercase()),
            SortColumn::Creator => a.creator.to_lowercase().cmp(&b.creator.to_lowercase()),
        };
        if reverse { ord.reverse() } else { ord }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_cache_and_sorts_by_creator_fix() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("archive_tags_cache.json");
        let hist_path = dir.path().join("archive_history.log");
        fs::write(&cache_path, include_str!("../../../tests/fixtures/archive_tags_cache_sample.json")).unwrap();
        fs::write(&hist_path, include_str!("../../../tests/fixtures/archive_history_sample.log")).unwrap();

        let cache = load_metadata_cache(&cache_path);
        assert_eq!(cache.len(), 2);
        // Language list ["spa"] flattened cleanly to "spa"
        assert_eq!(cache["legacy-item-001"].language, "spa");

        let mut items = build_table_items(&cache, &hist_path);
        let sel = HashSet::new();
        sort_table_items(&mut items, SortColumn::Creator, false, &sel);
        assert_eq!(items[0].creator, "Archivo Ibérico");
        assert_eq!(items[1].creator, "Estación Sur");

        sort_table_items(&mut items, SortColumn::Creator, true, &sel);
        assert_eq!(items[0].creator, "Estación Sur");

        let filtered = filter_table_items(&items, "ibérico", SourceFilter::All);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].identifier, "legacy-item-001");
    }
}
