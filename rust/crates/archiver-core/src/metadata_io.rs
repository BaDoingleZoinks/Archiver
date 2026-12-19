use crate::cache::{value_to_single_string, MetaTableItem, MetadataCache};
use chrono::Local;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use thiserror::Error;

const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

#[derive(Debug, Error)]
pub enum MetadataIoError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("CSV error: {0}")]
    Csv(#[from] csv::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Unsupported file format. Please use CSV or JSON.")]
    UnsupportedFormat,
    #[error("File is not valid UTF-8. In Excel, please re-save as 'CSV UTF-8 (Comma delimited)' before importing.")]
    InvalidUtf8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    Json,
    Txt,
}

impl ExportFormat {
    pub fn from_path(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_lowercase())
            .as_deref()
        {
            Some("json") => Self::Json,
            Some("csv") => Self::Csv,
            _ => Self::Txt,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct ExportRow {
    identifier: String,
    video_id: String,
    title: String,
    date: String,
    language: String,
    tags: Vec<String>,
    status: String,
    source: String,
    creator: String,
}

/// Exports table rows in UTF-8 with BOM (matching Python `encoding="utf-8-sig"`) for Excel compatibility.
pub fn export_metadata(path: &Path, items: &[MetaTableItem], format: ExportFormat) -> Result<(), MetadataIoError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let rows: Vec<ExportRow> = items
        .iter()
        .map(|it| ExportRow {
            identifier: it.identifier.clone(),
            video_id: it.video_id.clone(),
            title: it.title.clone(),
            date: it.date.clone(),
            language: it.language.clone(),
            tags: it.tags.clone(),
            status: it.status.clone(),
            source: it.source.clone(),
            creator: it.creator.clone(),
        })
        .collect();

    let mut out = Vec::with_capacity(4096);
    out.extend_from_slice(UTF8_BOM);

    match format {
        ExportFormat::Json => {
            let json = serde_json::to_string_pretty(&rows)?;
            out.extend_from_slice(json.as_bytes());
        }
        ExportFormat::Csv => {
            let mut wtr = csv::Writer::from_writer(Vec::new());
            wtr.write_record([
                "identifier",
                "video_id",
                "title",
                "date",
                "language",
                "tags",
                "status",
                "source",
                "creator",
            ])?;
            for r in &rows {
                wtr.write_record([
                    r.identifier.as_str(),
                    r.video_id.as_str(),
                    r.title.as_str(),
                    r.date.as_str(),
                    r.language.as_str(),
                    r.tags.join(", ").as_str(),
                    r.status.as_str(),
                    r.source.as_str(),
                    r.creator.as_str(),
                ])?;
            }
            let csv_bytes = wtr.into_inner().map_err(|e| MetadataIoError::Io(e.into_error()))?;
            out.extend_from_slice(&csv_bytes);
        }
        ExportFormat::Txt => {
            for r in &rows {
                let line = format!(
                    "ID: {} | Title: {} | Date: {} | Tags: {}\n\n",
                    r.identifier,
                    r.title,
                    r.date,
                    r.tags.join(", ")
                );
                out.extend_from_slice(line.as_bytes());
            }
        }
    }

    fs::write(path, out)?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct ImportJob {
    pub identifier: String,
    pub update_tags: bool,
    pub new_tags: Vec<String>,
    pub update_lang: bool,
    pub new_lang: String,
    pub update_title: bool,
    pub new_title: String,
}

#[derive(Debug, Clone)]
pub struct ImportPlan {
    pub jobs: Vec<ImportJob>,
    pub scanned: usize,
    pub skipped_missing_local: usize,
    pub missing_from_file: usize,
    pub no_change: usize,
}

/// Parses CSV or JSON (stripping UTF-8 BOM, normalizing keys lowercase, handling null/numeric values safely).
/// Fixes Python bug where `null` JSON fields crashed `.strip()`.
pub fn parse_import_plan(path: &Path, cache: &MetadataCache) -> Result<ImportPlan, MetadataIoError> {
    let raw_bytes = fs::read(path)?;
    let text = std::str::from_utf8(&raw_bytes).map_err(|_| MetadataIoError::InvalidUtf8)?;
    let clean = text.strip_prefix('\u{feff}').unwrap_or(text);

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();

    let rows: Vec<BTreeMap<String, Value>> = if ext == "json" {
        let parsed: Vec<Value> = serde_json::from_str(clean)?;
        parsed
            .into_iter()
            .filter_map(|v| match v {
                Value::Object(map) => Some(
                    map.into_iter()
                        .map(|(k, val)| (k.trim().to_lowercase(), val))
                        .collect(),
                ),
                _ => None,
            })
            .collect()
    } else if ext == "csv" {
        let mut rdr = csv::ReaderBuilder::new().from_reader(clean.as_bytes());
        let headers: Vec<String> = rdr
            .headers()?
            .iter()
            .map(|h| h.trim_start_matches('\u{feff}').trim().to_lowercase())
            .collect();
        let mut list = Vec::new();
        for rec in rdr.records() {
            let record = rec?;
            let mut map = BTreeMap::new();
            for (idx, h) in headers.iter().enumerate() {
                if !h.is_empty() {
                    let v = record.get(idx).unwrap_or("").to_string();
                    map.insert(h.clone(), Value::String(v));
                }
            }
            list.push(map);
        }
        list
    } else {
        return Err(MetadataIoError::UnsupportedFormat);
    };

    let mut jobs = Vec::new();
    let mut matched_ids = HashSet::new();
    let mut scanned = 0usize;
    let mut skipped_missing_local = 0usize;
    let mut no_change = 0usize;

    for row in rows {
        let primary_ident = value_to_single_string(row.get("identifier"));
        let ident = if primary_ident.is_empty() {
            value_to_single_string(row.get("id"))
        } else {
            primary_ident
        };
        if ident.is_empty() {
            continue;
        }
        scanned += 1;
        let Some(current) = cache.get(&ident) else {
            skipped_missing_local += 1;
            continue;
        };
        matched_ids.insert(ident.clone());

        let new_tags = match row.get("tags") {
            Some(Value::Array(arr)) => arr
                .iter()
                .map(|v| value_to_single_string(Some(v)))
                .filter(|s| !s.is_empty())
                .collect(),
            Some(Value::String(s)) => s
                .split(',')
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect(),
            _ => Vec::new(),
        };

        let new_lang = value_to_single_string(row.get("language"));
        let new_title = value_to_single_string(row.get("title"));

        let cur_set: HashSet<&str> = current.tags.iter().map(String::as_str).collect();
        let new_set: HashSet<&str> = new_tags.iter().map(String::as_str).collect();

        let tags_present_valid = matches!(
            row.get("tags"),
            Some(Value::Array(_)) | Some(Value::String(_))
        );
        let update_tags = tags_present_valid && cur_set != new_set;
        let update_lang = !new_lang.is_empty() && new_lang != current.language;
        let update_title = !new_title.is_empty() && new_title != current.title;

        if update_tags || update_lang || update_title {
            jobs.push(ImportJob {
                identifier: ident,
                update_tags,
                new_tags,
                update_lang,
                new_lang,
                update_title,
                new_title,
            });
        } else {
            no_change += 1;
        }
    }

    let missing_from_file = cache.len().saturating_sub(matched_ids.len());

    Ok(ImportPlan {
        jobs,
        scanned,
        skipped_missing_local,
        missing_from_file,
        no_change,
    })
}

pub fn append_metadata_audit_log(path: &Path, line: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let now = Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = write!(f, "[{now}] {line}\n\n");
    }
}

pub fn ensure_metadata_log_exists(path: &Path) {
    if !path.exists() {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, "=== Metadata Edits Log ===\n\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::load_metadata_cache;

    #[test]
    fn import_bom_csv_handles_accents_and_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        fs::write(&cache_path, include_str!("../../../tests/fixtures/archive_tags_cache_sample.json")).unwrap();
        let cache = load_metadata_cache(&cache_path);

        let csv_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/batch_import_bom.csv");
        let plan = parse_import_plan(&csv_path, &cache).unwrap();
        assert_eq!(plan.scanned, 3);
        assert_eq!(plan.skipped_missing_local, 1);
        assert_eq!(plan.jobs.len(), 2);

        let j0 = &plan.jobs[0];
        assert_eq!(j0.identifier, "yt-archive-abcdef-1234");
        assert!(j0.update_tags);
        assert!(j0.update_title);
        assert!(!j0.update_lang);
        assert!(j0.new_title.contains("Línea Roca"));
    }

    #[test]
    fn import_json_with_null_and_number_does_not_crash() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("cache.json");
        fs::write(&cache_path, include_str!("../../../tests/fixtures/archive_tags_cache_sample.json")).unwrap();
        let cache = load_metadata_cache(&cache_path);

        let json_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/batch_import_nulls.json");
        let plan = parse_import_plan(&json_path, &cache).unwrap();
        assert_eq!(plan.scanned, 3);
        assert_eq!(plan.skipped_missing_local, 1);
        assert_eq!(plan.jobs.len(), 2);
        assert!(!plan.jobs[0].update_lang); // null -> ""
        assert!(plan.jobs[1].update_lang); // 123 -> "123"
        assert_eq!(plan.jobs[1].new_lang, "123");

        let null_tags_path = dir.path().join("null_tags.json");
        let first_id = cache.keys().next().unwrap().clone();
        fs::write(
            &null_tags_path,
            format!(r#"[{{"identifier": "{first_id}", "tags": null}}]"#),
        )
        .unwrap();
        let null_plan = parse_import_plan(&null_tags_path, &cache).unwrap();
        assert!(null_plan.jobs.is_empty(), "tags: null must not wipe tags");
    }

    #[test]
    fn export_writes_utf8_bom_for_csv_json_txt() {
        let dir = tempfile::tempdir().unwrap();
        let items = vec![MetaTableItem {
            identifier: "yt-archive-test".into(),
            video_id: "TEST".into(),
            title: "Constitución".into(),
            date: "2026-01-01 00:00:00".into(),
            timestamp: 0.0,
            tags: vec!["España".into(), "Trenes".into()],
            language: "spa".into(),
            status: "Ready".into(),
            source: "app".into(),
            creator: "Autor".into(),
        }];
        for (name, fmt) in [
            ("out.csv", ExportFormat::Csv),
            ("out.json", ExportFormat::Json),
            ("out.txt", ExportFormat::Txt),
        ] {
            let p = dir.path().join(name);
            export_metadata(&p, &items, fmt).unwrap();
            let bytes = fs::read(&p).unwrap();
            assert!(bytes.starts_with(UTF8_BOM), "{name} must start with UTF-8 BOM");
        }
    }
}
