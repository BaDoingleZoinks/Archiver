use crate::config::IaCredentials;
use reqwest::{header::HeaderMap, header::HeaderName, header::HeaderValue, Client, StatusCode};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;
use thiserror::Error;

pub const DEFAULT_ARCHIVE_BASE: &str = "https://archive.org";
pub const DEFAULT_S3_BASE: &str = "https://s3.us.archive.org";

#[derive(Debug, Error)]
pub enum IaError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Missing Internet Archive S3 credentials")]
    MissingCredentials,
    #[error("Authentication failed: {0}")]
    Auth(String),
    #[error("Invalid header value: {0}")]
    Header(String),
    #[error("Archive.org API error: {0}")]
    Api(String),
}

#[derive(Debug, Clone)]
pub struct IaClient {
    http: Client,
    archive_base: String,
    s3_base: String,
}

#[derive(Debug, Clone)]
pub struct UploadRequest {
    pub identifier: String,
    pub file_path: std::path::PathBuf,
    pub remote_filename: String,
    pub title: String,
    pub description: String,
    pub creator: String,
    pub date: String,
    pub tags: Vec<String>,
    pub language: Option<String>,
    pub rapid_mode: bool,
}

#[derive(Debug, Clone)]
pub struct UploadOutcome {
    pub status: StatusCode,
    pub body: String,
    pub hit_rate_limit: bool,
}

#[derive(Debug, Clone)]
pub struct ModifyOutcome {
    pub status: StatusCode,
    pub body: String,
}

/// Encodes non-ASCII, multiline, or control-character header values using Archive.org's `uri(...)` convention.
pub fn encode_ia_meta_value(raw: &str) -> String {
    let trimmed = raw.trim();
    let has_ctrl = trimmed.bytes().any(|b| b < 0x20 || b == 0x7f);
    if trimmed.is_ascii() && !has_ctrl {
        trimmed.to_string()
    } else {
        let cleaned: String = trimmed
            .chars()
            .filter(|&c| c == '\n' || c == '\r' || c == '\t' || !c.is_control())
            .collect();
        format!("uri({})", urlencoding::encode(&cleaned))
    }
}

pub fn is_rate_limit_text(text: &str) -> bool {
    let lower = text.to_lowercase();
    ["429", "rate limit", "slowdown", "slow down", "reduce your request rate"]
        .iter()
        .any(|k| lower.contains(k))
}

pub fn calc_upload_backoff_secs(delay_minutes: u64, attempt_idx: usize) -> u64 {
    let base = (delay_minutes.saturating_mul(60)) as f64;
    let mult = 1.5_f64.powi((attempt_idx + 1) as i32);
    let exp_secs = (base * mult) as u64;
    let floor_secs = 120_u64.saturating_mul((attempt_idx + 1) as u64);
    exp_secs.max(floor_secs)
}

pub fn calc_meta_backoff_secs(attempt_1_based: u32) -> u64 {
    2_u64.saturating_pow(attempt_1_based).saturating_mul(5)
}

impl IaClient {
    pub fn new() -> Result<Self, IaError> {
        Self::with_bases(DEFAULT_ARCHIVE_BASE, DEFAULT_S3_BASE)
    }

    pub fn with_bases(archive_base: impl Into<String>, s3_base: impl Into<String>) -> Result<Self, IaError> {
        let http = Client::builder()
            .user_agent(format!("TheArchiver/{}", crate::APP_VERSION))
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(120))
            .build()?;
        Ok(Self {
            http,
            archive_base: archive_base.into().trim_end_matches('/').to_string(),
            s3_base: s3_base.into().trim_end_matches('/').to_string(),
        })
    }

    /// Mirrors `internetarchive.config.get_auth_config(email, password)`.
    pub async fn login_xauthn(&self, email: &str, password: &str) -> Result<IaCredentials, IaError> {
        let url = format!("{}/services/xauthn/?op=login", self.archive_base);
        let resp = self
            .http
            .post(&url)
            .form(&[("email", email), ("password", password)])
            .timeout(Duration::from_secs(15))
            .send()
            .await?;
        let j: Value = resp.json().await?;
        if !j.get("success").and_then(Value::as_bool).unwrap_or(false) {
            let reason = j
                .pointer("/values/reason")
                .or_else(|| j.get("error"))
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let msg = match reason {
                "account_not_found" => "Account not found, check your email and try again.".to_string(),
                "account_bad_password" => "Incorrect password, try again.".to_string(),
                other => format!("Authentication failed: {other}"),
            };
            return Err(IaError::Auth(msg));
        }

        let s = |ptr: &str| {
            j.pointer(ptr)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        Ok(IaCredentials {
            access: s("/values/s3/access"),
            secret: s("/values/s3/secret"),
            logged_in_user: s("/values/cookies/logged-in-user"),
            logged_in_sig: s("/values/cookies/logged-in-sig"),
            screenname: s("/values/screenname"),
        })
    }

    /// Mirrors `internetarchive.api.get_username(access, secret)`.
    pub async fn get_username(&self, creds: &IaCredentials) -> Result<String, IaError> {
        let auth = creds.auth_header().ok_or(IaError::MissingCredentials)?;
        let resp = self
            .http
            .get(&self.s3_base)
            .query(&[("check_auth", "1")])
            .header("Authorization", auth)
            .timeout(Duration::from_secs(15))
            .send()
            .await?
            .error_for_status()?;
        let j: Value = resp.json().await?;
        if let Some(err) = j.get("error").and_then(Value::as_str) {
            return Err(IaError::Auth(err.to_string()));
        }
        Ok(j.get("username").and_then(Value::as_str).unwrap_or("").to_string())
    }

    /// Mirrors `ia.search_items(query, fields, sorts)` using the Scrape API cursor loop.
    pub async fn search_items_scrape(
        &self,
        query: &str,
        fields: &[&str],
        sorts: &[&str],
        max_items: Option<usize>,
        creds: Option<&IaCredentials>,
        mut on_progress: impl FnMut(usize, usize),
    ) -> Result<(usize, Vec<Value>), IaError> {
        let url = format!("{}/services/search/v1/scrape", self.archive_base);
        let mut cursor: Option<String> = None;
        let mut seen_cursors = std::collections::HashSet::new();
        let mut total = 0usize;
        let mut items = Vec::new();

        loop {
            let mut params: Vec<(&str, String)> = vec![("q", query.to_string())];
            if !fields.is_empty() {
                params.push(("fields", fields.join(",")));
            }
            if !sorts.is_empty() {
                params.push(("sorts", sorts.join(",")));
            }
            if let Some(ref c) = cursor {
                params.push(("cursor", c.clone()));
            }
            if let Some(limit) = max_items {
                params.push(("count", limit.clamp(100, 10_000).to_string()));
            }

            let mut last_err = None;
            let mut parsed: Option<Value> = None;
            for attempt in 0..3u32 {
                let mut req = self.http.post(&url).query(&params).timeout(Duration::from_secs(45));
                if let Some(auth) = creds.and_then(|c| c.auth_header()) {
                    req = req.header("Authorization", auth);
                }
                match req.send().await {
                    Ok(resp) => {
                        let status = resp.status();
                        if status.is_success() {
                            parsed = Some(resp.json::<Value>().await?);
                            break;
                        }
                        if (status.as_u16() == 429 || status.is_server_error()) && attempt < 2 {
                            tokio::time::sleep(Duration::from_secs(2_u64.pow(attempt + 1))).await;
                            continue;
                        }
                        let body = resp.text().await.unwrap_or_default();
                        let snippet: String = body.chars().take(160).collect();
                        return Err(IaError::Api(format!(
                            "Scrape API failed (HTTP {}): {snippet}",
                            status.as_u16()
                        )));
                    }
                    Err(e) => {
                        last_err = Some(e);
                        if attempt < 2 {
                            tokio::time::sleep(Duration::from_secs(2_u64.pow(attempt + 1))).await;
                        }
                    }
                }
            }
            let j = match parsed {
                Some(v) => v,
                None => return Err(IaError::Http(last_err.unwrap())),
            };
            if let Some(err) = j.get("error").and_then(Value::as_str) {
                return Err(IaError::Api(err.to_string()));
            }
            if total == 0 {
                total = j
                    .get("total")
                    .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
                    .unwrap_or(0) as usize;
            }
            let mut page_count = 0usize;
            if let Some(arr) = j.get("items").and_then(Value::as_array) {
                page_count = arr.len();
                for item in arr {
                    items.push(item.clone());
                    if let Some(limit) = max_items
                        && items.len() >= limit
                    {
                        on_progress(items.len(), total.max(items.len()));
                        return Ok((total, items));
                    }
                }
            }
            on_progress(items.len(), total.max(items.len()));

            if page_count == 0 {
                break;
            }
            match j.get("cursor").and_then(Value::as_str) {
                Some(c) if !c.is_empty() && seen_cursors.insert(c.to_string()) => {
                    cursor = Some(c.to_string());
                }
                _ => break,
            }
        }
        Ok((total, items))
    }

    /// Streams a file directly to Archive.org IAS3 (`PUT https://s3.us.archive.org/{ident}/{filename}`).
    pub async fn upload_file_s3(
        &self,
        creds: &IaCredentials,
        req: &UploadRequest,
    ) -> Result<UploadOutcome, IaError> {
        let auth = creds.auth_header().ok_or(IaError::MissingCredentials)?;
        let file_meta = tokio::fs::metadata(&req.file_path).await?;
        let file_len = file_meta.len();
        let file = tokio::fs::File::open(&req.file_path).await?;

        let mut headers = HeaderMap::new();
        let mut set_hdr = |name: &str, val: &str| -> Result<(), IaError> {
            let hn = HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| IaError::Header(format!("{name}: {e}")))?;
            let hv = HeaderValue::from_str(val)
                .map_err(|e| IaError::Header(format!("{name}: {e}")))?;
            headers.insert(hn, hv);
            Ok(())
        };

        set_hdr("Authorization", &auth)?;
        set_hdr("x-archive-auto-make-bucket", "1")?;
        set_hdr("x-archive-size-hint", &file_len.to_string())?;
        set_hdr("x-archive-meta-title", &encode_ia_meta_value(&req.title))?;
        if !req.description.trim().is_empty() {
            set_hdr("x-archive-meta-description", &encode_ia_meta_value(&req.description))?;
        }
        set_hdr("x-archive-meta-creator", &encode_ia_meta_value(&req.creator))?;
        set_hdr("x-archive-meta-date", &encode_ia_meta_value(&req.date))?;
        set_hdr("x-archive-meta-collection", "opensource_movies")?;
        set_hdr("x-archive-meta-mediatype", "movies")?;
        if req.rapid_mode {
            set_hdr("x-archive-queue-derive", "0")?;
        }
        if let Some(ref lang) = req.language
            && !lang.trim().is_empty() {
                set_hdr("x-archive-meta-language", &encode_ia_meta_value(lang))?;
            }
        for (idx, tag) in req.tags.iter().enumerate() {
            let clean = tag.trim();
            if !clean.is_empty() {
                let hdr_name = format!("x-archive-meta{:02}-subject", idx + 1);
                set_hdr(&hdr_name, &encode_ia_meta_value(clean))?;
            }
        }

        let encoded_file = urlencoding::encode(&req.remote_filename);
        let url = format!("{}/{}/{}", self.s3_base, req.identifier, encoded_file);
        let body = reqwest::Body::from(file);

        let resp = self
            .http
            .put(&url)
            .headers(headers)
            .header("Content-Length", file_len)
            .body(body)
            .send()
            .await?;

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let hit_rate_limit = status == StatusCode::TOO_MANY_REQUESTS
            || status == StatusCode::SERVICE_UNAVAILABLE
            || is_rate_limit_text(&text);

        Ok(UploadOutcome {
            status,
            body: text,
            hit_rate_limit,
        })
    }

    /// Mirrors `ia.get_item(ident).modify_metadata(patch_dict, priority=-5)`.
    /// Uses draft-02 JSON-Patch (`add`/`replace`/`remove` with `REMOVE_TAG` sentinel).
    pub async fn modify_metadata(
        &self,
        creds: &IaCredentials,
        ident: &str,
        patch_fields: &BTreeMap<String, Value>,
        priority: i32,
    ) -> Result<ModifyOutcome, IaError> {
        let auth = creds.auth_header().ok_or(IaError::MissingCredentials)?;
        let url = format!("{}/metadata/{}", self.archive_base, ident);

        // Fetch existing metadata so we emit `replace` vs `add` vs `remove` accurately.
        // Never treat a failed GET (429/5xx/invalid JSON) as empty metadata, or tag removals vanish.
        let current_resp = self
            .http
            .get(&url)
            .timeout(Duration::from_secs(20))
            .send()
            .await?;
        let get_status = current_resp.status();
        if !get_status.is_success() {
            let err_body = current_resp.text().await.unwrap_or_default();
            let snippet: String = err_body.chars().take(160).collect();
            return Err(IaError::Api(format!(
                "Failed to read existing metadata for {ident} (HTTP {}): {snippet}",
                get_status.as_u16()
            )));
        }
        let current_json: Value = current_resp.json().await?;
        let current_meta = current_json
            .get("metadata")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        let mut ops: Vec<Value> = Vec::new();
        for (field, val) in patch_fields {
            let path = format!("/{field}");
            let is_remove = matches!(val, Value::String(s) if s == "REMOVE_TAG");
            if is_remove {
                if current_meta.contains_key(field) {
                    ops.push(json!({ "op": "remove", "path": path }));
                }
            } else if current_meta.contains_key(field) {
                ops.push(json!({ "op": "replace", "path": path, "value": val }));
            } else {
                ops.push(json!({ "op": "add", "path": path, "value": val }));
            }
        }

        if ops.is_empty() {
            return Ok(ModifyOutcome {
                status: StatusCode::OK,
                body: r#"{"success":true,"skipped":true}"#.into(),
            });
        }

        let patch_str = serde_json::to_string(&ops)?;
        let prio_str = priority.to_string();
        let resp = self
            .http
            .post(&url)
            .header("Authorization", auth)
            .form(&[
                ("-patch", patch_str.as_str()),
                ("-target", "metadata"),
                ("priority", prio_str.as_str()),
            ])
            .timeout(Duration::from_secs(60))
            .send()
            .await?;

        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        Ok(ModifyOutcome { status, body })
    }

    /// Checks whether archive.org is reachable (v2.2.1 header status indicator).
    pub async fn check_site_status(&self) -> String {
        let url = format!("{}/", self.archive_base);
        match self.http.get(&url).timeout(Duration::from_secs(5)).send().await {
            Ok(resp) if resp.status().as_u16() == 200 => "IA Status: Online".to_string(),
            Ok(resp) => format!("IA Status: {}", resp.status().as_u16()),
            Err(_) => "IA Status: Offline".to_string(),
        }
    }

    /// Checks whether an item still exists on Archive.org (`GET /metadata/{ident}`).
    /// Returns `Ok(false)` when Archive.org returns `{}` (deleted/non-existent).
    pub async fn item_exists(&self, ident: &str) -> Result<bool, IaError> {
        let url = format!("{}/metadata/{ident}", self.archive_base);
        let resp = self.http.get(&url).timeout(Duration::from_secs(15)).send().await?;
        if !resp.status().is_success() {
            return Ok(true);
        }
        let j: Value = resp.json().await?;
        Ok(j.as_object().is_some_and(|m| !m.is_empty()))
    }

    /// Checks whether an item has any derived files (`files[].source == "derivative"`).
    pub async fn item_has_derivative(&self, ident: &str) -> Result<bool, IaError> {
        let url = format!("{}/metadata/{ident}", self.archive_base);
        let resp = self
            .http
            .get(&url)
            .timeout(Duration::from_secs(20))
            .send()
            .await?
            .error_for_status()?;
        let j: Value = resp.json().await?;
        let has_deriv = j
            .get("files")
            .and_then(Value::as_array)
            .is_some_and(|files| {
                files
                    .iter()
                    .any(|f| f.get("source").and_then(Value::as_str) == Some("derivative"))
            });
        Ok(has_deriv)
    }

    /// Submits a `derive.php` catalog task via the pure-Rust Archive.org Tasks API
    /// (`POST /services/tasks.php`), replacing `ia tasks <ident> --cmd derive.php`.
    pub async fn submit_derive_task(
        &self,
        creds: &IaCredentials,
        ident: &str,
    ) -> Result<ModifyOutcome, IaError> {
        let auth = creds.auth_header().ok_or(IaError::MissingCredentials)?;
        let url = format!("{}/services/tasks.php", self.archive_base);
        let payload = json!({
            "cmd": "derive.php",
            "identifier": ident,
        });
        let resp = self
            .http
            .post(&url)
            .header("Authorization", auth)
            .json(&payload)
            .timeout(Duration::from_secs(30))
            .send()
            .await?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        Ok(ModifyOutcome { status, body })
    }
}

pub fn build_ia_upload_request_filename(video_path: &Path) -> String {
    video_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "video.mp4".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn fake_creds() -> IaCredentials {
        IaCredentials {
            access: "AK1234".into(),
            secret: "SK5678".into(),
            ..Default::default()
        }
    }

    #[test]
    fn encode_meta_value_handles_unicode_and_newlines() {
        assert_eq!(encode_ia_meta_value("Plain ASCII"), "Plain ASCII");
        let encoded = encode_ia_meta_value("Línea Roca — Constitución");
        assert!(encoded.starts_with("uri(") && encoded.ends_with(')'));
        assert!(encoded.is_ascii());
        let multiline = encode_ia_meta_value("line1\nline2");
        assert!(multiline.starts_with("uri("));
    }

    #[test]
    fn backoff_math_matches_python() {
        assert_eq!(calc_upload_backoff_secs(20, 0), 1800);
        assert_eq!(calc_upload_backoff_secs(1, 0), 120);
        assert_eq!(calc_upload_backoff_secs(1, 1), 240);
        assert_eq!(calc_meta_backoff_secs(1), 10);
        assert_eq!(calc_meta_backoff_secs(2), 20);
        assert_eq!(calc_meta_backoff_secs(3), 40);
    }

    #[tokio::test]
    async fn xauthn_and_check_auth_and_scrape_pagination() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/services/xauthn/"))
            .and(query_param("op", "login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "success": true,
                "values": {
                    "s3": { "access": "ACC1", "secret": "SEC1" },
                    "cookies": { "logged-in-user": "u@example.com", "logged-in-sig": "sig" },
                    "screenname": "u"
                }
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/"))
            .and(query_param("check_auth", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "username": "u@example.com" })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/services/search/v1/scrape"))
            .and(query_param("cursor", "page2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "total": 2,
                "items": [{ "identifier": "yt-archive-2", "title": "Two" }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/services/search/v1/scrape"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "total": 2,
                "cursor": "page2",
                "items": [{ "identifier": "yt-archive-1", "title": "One" }]
            })))
            .mount(&server)
            .await;

        let client = IaClient::with_bases(server.uri(), server.uri()).unwrap();
        let creds = client.login_xauthn("u@example.com", "pw").await.unwrap();
        assert_eq!(creds.access, "ACC1");
        let user = client.get_username(&creds).await.unwrap();
        assert_eq!(user, "u@example.com");

        let (total, items) = client
            .search_items_scrape("uploader:u@example.com", &["identifier", "title"], &[], None, Some(&creds), |_, _| {})
            .await
            .unwrap();
        assert_eq!(total, 2);
        assert_eq!(items.len(), 2);
    }

    #[tokio::test]
    async fn s3_upload_sends_unicode_headers_and_detects_429() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/yt-archive-abc/test.mp4"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let fpath = dir.path().join("test.mp4");
        tokio::fs::write(&fpath, b"fake video bytes").await.unwrap();

        let client = IaClient::with_bases(server.uri(), server.uri()).unwrap();
        let outcome = client
            .upload_file_s3(
                &fake_creds(),
                &UploadRequest {
                    identifier: "yt-archive-abc".into(),
                    file_path: fpath,
                    remote_filename: "test.mp4".into(),
                    title: "Línea Roca".into(),
                    description: "Desc\nLine2".into(),
                    creator: "Estación Sur".into(),
                    date: "2026-01-15".into(),
                    tags: vec!["Argentina".into(), "España".into()],
                    language: Some("spa".into()),
                    rapid_mode: true,
                },
            )
            .await
            .unwrap();
        assert_eq!(outcome.status, StatusCode::OK);
        assert!(!outcome.hit_rate_limit);

        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 1);
        let h = &reqs[0].headers;
        assert_eq!(h.get("authorization").unwrap(), "LOW AK1234:SK5678");
        assert_eq!(h.get("x-archive-auto-make-bucket").unwrap(), "1");
        assert_eq!(h.get("x-archive-queue-derive").unwrap(), "0");
        assert!(h.get("x-archive-meta-ledger").is_none());
        assert!(h.get("x-archive-meta-title").unwrap().to_str().unwrap().starts_with("uri("));
        assert_eq!(h.get("x-archive-meta01-subject").unwrap(), "Argentina");
        assert!(h.get("x-archive-meta02-subject").unwrap().to_str().unwrap().starts_with("uri("));
    }

    #[tokio::test]
    async fn tasks_api_and_derivative_check_and_site_status() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/services/tasks.php"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "success": true, "value": { "task_id": 42 } })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/metadata/derived-item"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "files": [{ "name": "v.mp4", "source": "original" }, { "name": "v.thumbs", "source": "derivative" }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/metadata/deleted-item"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&server)
            .await;

        let client = IaClient::with_bases(server.uri(), server.uri()).unwrap();
        assert_eq!(client.check_site_status().await, "IA Status: Online");
        assert!(client.item_has_derivative("derived-item").await.unwrap());
        assert!(!client.item_exists("deleted-item").await.unwrap());
        assert!(client.item_exists("derived-item").await.unwrap());

        let task_res = client.submit_derive_task(&fake_creds(), "derived-item").await.unwrap();
        assert!(task_res.status.is_success());
        let reqs = server.received_requests().await.unwrap();
        let task_req = reqs.iter().find(|r| r.url.path() == "/services/tasks.php").unwrap();
        let body = String::from_utf8_lossy(&task_req.body);
        assert!(body.contains("derive.php"));
        assert!(body.contains("derived-item"));
    }

    #[tokio::test]
    async fn modify_metadata_emits_draft02_patch() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/metadata/yt-archive-abc"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "metadata": { "subject": ["old"], "title": "Old Title" }
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/metadata/yt-archive-abc"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "success": true })))
            .mount(&server)
            .await;

        let client = IaClient::with_bases(server.uri(), server.uri()).unwrap();
        let mut patch = BTreeMap::new();
        patch.insert("subject".into(), json!(["new1", "new2"]));
        patch.insert("language".into(), json!("spa"));
        patch.insert("title".into(), json!("REMOVE_TAG"));
        let res = client.modify_metadata(&fake_creds(), "yt-archive-abc", &patch, -5).await.unwrap();
        assert_eq!(res.status, StatusCode::OK);

        let reqs = server.received_requests().await.unwrap();
        let post_body = String::from_utf8_lossy(&reqs[1].body);
        assert!(post_body.contains("-target=metadata"));
        assert!(post_body.contains("priority=-5"));
        assert!(post_body.contains("replace"));
        assert!(post_body.contains("remove"));
        assert!(post_body.contains("add"));
    }

    #[test]
    fn encode_meta_value_strips_control_chars() {
        let out = encode_ia_meta_value("hello\x00world\x07!");
        assert_eq!(out, "uri(helloworld%21)");
    }

    #[tokio::test]
    async fn modify_metadata_aborts_when_get_fails() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/metadata/yt-archive-fail"))
            .respond_with(ResponseTemplate::new(503).set_body_string("service unavailable"))
            .mount(&server)
            .await;

        let client = IaClient::with_bases(server.uri(), server.uri()).unwrap();
        let mut patch = BTreeMap::new();
        patch.insert("subject".into(), json!("REMOVE_TAG"));
        let err = client
            .modify_metadata(&fake_creds(), "yt-archive-fail", &patch, -5)
            .await
            .unwrap_err();
        assert!(matches!(err, IaError::Api(_)));
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 1, "must not POST after failed GET");
    }
}
