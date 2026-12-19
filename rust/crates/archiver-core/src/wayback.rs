use crate::config::IaCredentials;
use crate::{AppEvent, StatusColor, WaybackPillEvent};
use reqwest::Client;
use scraper::{Html, Selector};
use serde_json::Value;
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const CHROME_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

#[derive(Debug, Clone)]
pub struct SpnJobRequest {
    pub url: String,
    pub capture_screenshot: bool,
    pub capture_outlinks: bool,
    pub personal_archive: bool,
    pub cooldown_secs: u64,
    pub creds: IaCredentials,
}

#[derive(Debug, Clone)]
pub struct WaybackClient {
    http: Client,
    availability_url: String,
    spn_save_url: String,
    spn_status_base: String,
}

impl WaybackClient {
    pub fn new() -> Result<Self, reqwest::Error> {
        Self::with_bases(
            "https://archive.org/wayback/available",
            "https://web.archive.org/save/",
            "https://web.archive.org/save/status",
        )
    }

    pub fn with_bases(
        availability_url: impl Into<String>,
        spn_save_url: impl Into<String>,
        spn_status_base: impl Into<String>,
    ) -> Result<Self, reqwest::Error> {
        let http = Client::builder().user_agent(CHROME_UA).build()?;
        Ok(Self {
            http,
            availability_url: availability_url.into(),
            spn_save_url: spn_save_url.into(),
            spn_status_base: spn_status_base.into().trim_end_matches('/').to_string(),
        })
    }

    pub async fn fetch_wikipedia_links(&self, url: &str) -> Result<Vec<String>, reqwest::Error> {
        let resp = self
            .http
            .get(url)
            .timeout(Duration::from_secs(15))
            .send()
            .await?
            .error_for_status()?;
        let html = resp.text().await?;
        Ok(extract_wikipedia_links(&html))
    }

    pub async fn check_link_live(&self, url: &str) -> bool {
        match self.http.get(url).timeout(Duration::from_secs(5)).send().await {
            Ok(resp) => resp.status().as_u16() < 400,
            Err(_) => false,
        }
    }

    /// Checks Wayback Machine availability with PROPER percent-encoding of `?url=...`
    /// and v2.2.1 retry backoff on HTTP 429 / transient network errors (3 attempts: 1s, 2s).
    pub async fn check_availability(&self, url: &str) -> (String, StatusColor) {
        self.check_availability_with_cancel(url, &CancellationToken::new())
            .await
    }

    pub async fn check_availability_with_cancel(
        &self,
        url: &str,
        cancel: &CancellationToken,
    ) -> (String, StatusColor) {
        let max_retries = 3u32;
        for attempt in 0..max_retries {
            if cancel.is_cancelled() {
                return ("Cancelled".to_string(), StatusColor::Gray);
            }
            let res = self
                .http
                .get(&self.availability_url)
                .query(&[("url", url)])
                .timeout(Duration::from_secs(10))
                .send()
                .await;

            match res {
                Ok(resp) => {
                    let status = resp.status();
                    if status.as_u16() == 200 {
                        let Ok(data) = resp.json::<Value>().await else {
                            return (
                                "Availability check failed (invalid JSON)".to_string(),
                                StatusColor::Orange,
                            );
                        };
                        let closest = data.pointer("/archived_snapshots/closest");
                        let available = closest
                            .and_then(|c| c.get("available"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        return if available {
                            let ts = closest
                                .and_then(|c| c.get("timestamp"))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if ts.len() >= 8 && ts.bytes().take(8).all(|b| b.is_ascii_digit()) {
                                let formatted = format!("{}-{}-{}", &ts[0..4], &ts[4..6], &ts[6..8]);
                                (format!("Last archived: {formatted}"), StatusColor::Green)
                            } else {
                                ("Archived (Date Unknown)".to_string(), StatusColor::Green)
                            }
                        } else {
                            ("Not found in archive".to_string(), StatusColor::Red)
                        };
                    } else if status.as_u16() == 429 {
                        if attempt < max_retries - 1 {
                            let wait = 2_u64.pow(attempt);
                            tokio::select! {
                                _ = cancel.cancelled() => return ("Cancelled".to_string(), StatusColor::Gray),
                                _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                            }
                            continue;
                        }
                        return (
                            "Rate limited by archive.org (HTTP 429)".to_string(),
                            StatusColor::Orange,
                        );
                    } else {
                        return (
                            format!("Availability check failed (HTTP {})", status.as_u16()),
                            StatusColor::Orange,
                        );
                    }
                }
                Err(e) => {
                    if attempt < max_retries - 1 {
                        let wait = 2_u64.pow(attempt);
                        tokio::select! {
                            _ = cancel.cancelled() => return ("Cancelled".to_string(), StatusColor::Gray),
                            _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                        }
                        continue;
                    }
                    let s = e.to_string();
                    let short: String = s.chars().take(40).collect();
                    return (format!("Check error: {short}"), StatusColor::Orange);
                }
            }
        }
        ("Availability check failed".to_string(), StatusColor::Orange)
    }

    pub async fn process_spn_job(
        &self,
        job: &SpnJobRequest,
        tx: &mpsc::UnboundedSender<AppEvent>,
        cancel: &CancellationToken,
    ) {
        let _ = tx.send(AppEvent::Wayback(WaybackPillEvent::JobState {
            url: job.url.clone(),
            button_text: "Saving...".into(),
            button_enabled: false,
            avail_text: None,
            avail_color: None,
            archive_url: None,
        }));
        let _ = tx.send(AppEvent::Wayback(WaybackPillEvent::Status(format!(
            "Archiving: {}",
            job.url
        ))));

        let mut req = self
            .http
            .post(&self.spn_save_url)
            .header("Accept", "application/json")
            .form(&[
                ("url", job.url.as_str()),
                ("capture_screenshot", if job.capture_screenshot { "1" } else { "0" }),
                ("capture_outlinks", if job.capture_outlinks { "1" } else { "0" }),
                ("force_get", "1"),
            ])
            .timeout(Duration::from_secs(20));

        let mut auth_header = None;
        if job.personal_archive {
            if let Some(auth) = job.creds.auth_header() {
                req = req.header("Authorization", &auth);
                auth_header = Some(auth);
            } else {
                let _ = tx.send(AppEvent::Wayback(WaybackPillEvent::JobState {
                    url: job.url.clone(),
                    button_text: "Retry".into(),
                    button_enabled: true,
                    avail_text: Some("Error: Could not read ia credentials".into()),
                    avail_color: Some(StatusColor::Red),
                    archive_url: None,
                }));
                return;
            }
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                let short: String = e.to_string().chars().take(40).collect();
                let _ = tx.send(AppEvent::Wayback(WaybackPillEvent::JobState {
                    url: job.url.clone(),
                    button_text: "Retry".into(),
                    button_enabled: true,
                    avail_text: Some(format!("Error: {short}")),
                    avail_color: Some(StatusColor::Red),
                    archive_url: None,
                }));
                return;
            }
        };

        let status = resp.status();
        if status.as_u16() == 429 {
            let _ = tx.send(AppEvent::Wayback(WaybackPillEvent::JobState {
                url: job.url.clone(),
                button_text: "Retry".into(),
                button_enabled: true,
                avail_text: Some("Rate Limit Hit (429)".into()),
                avail_color: Some(StatusColor::Red),
                archive_url: None,
            }));
            let _ = tx.send(AppEvent::AlertFlash);
            return;
        }
        let body = resp.text().await.unwrap_or_default();
        if status.as_u16() != 200 && !body.contains("job_id") {
            let _ = tx.send(AppEvent::Wayback(WaybackPillEvent::JobState {
                url: job.url.clone(),
                button_text: "Retry".into(),
                button_enabled: true,
                avail_text: Some(format!("HTTP {}", status.as_u16())),
                avail_color: Some(StatusColor::Red),
                archive_url: None,
            }));
            return;
        }

        let job_id = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v.get("job_id").and_then(Value::as_str).map(String::from));
        let Some(job_id) = job_id else {
            let _ = tx.send(AppEvent::Wayback(WaybackPillEvent::JobState {
                url: job.url.clone(),
                button_text: "Retry".into(),
                button_enabled: true,
                avail_text: Some("No job_id returned".into()),
                avail_color: Some(StatusColor::Red),
                archive_url: None,
            }));
            return;
        };

        // Poll up to 15 * 5s = 75s
        let mut archive_url = None;
        let mut err_detail: Option<String> = None;
        for attempt in 0..15u32 {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
            }
            let mut st_req = self
                .http
                .get(format!("{}/{}", self.spn_status_base, job_id))
                .header("Accept", "application/json")
                .timeout(Duration::from_secs(10));
            if let Some(ref auth) = auth_header {
                st_req = st_req.header("Authorization", auth);
            }
            let sr = tokio::select! {
                _ = cancel.cancelled() => return,
                res = st_req.send() => res,
            };
            if let Ok(sr) = sr {
                let code = sr.status().as_u16();
                if code == 429 {
                    err_detail = Some("Wayback rate-limited status check (HTTP 429)".into());
                    let wait = 2_u64.saturating_pow((attempt % 3) + 1);
                    tokio::select! {
                        _ = cancel.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                    }
                    continue;
                }
                if code == 200
                    && let Ok(s_data) = sr.json::<Value>().await
                {
                    match s_data.get("status").and_then(Value::as_str) {
                        Some("success") => {
                            let ts = s_data.get("timestamp").and_then(Value::as_str).unwrap_or("");
                            archive_url = Some(format!("https://web.archive.org/web/{ts}/{}", job.url));
                            break;
                        }
                        Some("error") => {
                            let msg = s_data
                                .get("message")
                                .or_else(|| s_data.get("status_ext"))
                                .and_then(Value::as_str)
                                .unwrap_or("Archive failed");
                            err_detail = Some(msg.to_string());
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }

        if let Some(arch) = archive_url {
            let _ = tx.send(AppEvent::Wayback(WaybackPillEvent::JobState {
                url: job.url.clone(),
                button_text: "Saved!".into(),
                button_enabled: false,
                avail_text: Some("Successfully archived just now".into()),
                avail_color: Some(StatusColor::Green),
                archive_url: Some(arch),
            }));
        } else {
            let _ = tx.send(AppEvent::Wayback(WaybackPillEvent::JobState {
                url: job.url.clone(),
                button_text: "Retry".into(),
                button_enabled: true,
                avail_text: Some(
                    err_detail.unwrap_or_else(|| "Status check timed out or failed".into()),
                ),
                avail_color: Some(StatusColor::Red),
                archive_url: None,
            }));
        }
    }
}

/// Extracts unique external HTTP(S) links from a Wikipedia article HTML, excluding archive.org hosts.
pub fn extract_wikipedia_links(html: &str) -> Vec<String> {
    let doc = Html::parse_document(html);
    let ref_sel = Selector::parse("ol.references a.external").unwrap();
    let body_sel = Selector::parse("#bodyContent a.external").unwrap();
    let mut links = BTreeSet::new();
    for el in doc.select(&ref_sel).chain(doc.select(&body_sel)) {
        if let Some(href) = el.value().attr("href")
            && (href.starts_with("http://") || href.starts_with("https://"))
            && let Ok(parsed) = reqwest::Url::parse(href)
        {
            let host = parsed.host_str().unwrap_or("").to_lowercase();
            if host != "archive.org" && !host.ends_with(".archive.org") {
                links.insert(href.to_string());
            }
        }
    }
    links.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn extracts_wikipedia_links_and_excludes_archive_org() {
        let html = include_str!("../../../tests/fixtures/wiki_sample.html");
        let links = extract_wikipedia_links(html);
        assert_eq!(
            links,
            vec![
                "https://example.com/ref1".to_string(),
                "https://example.org/body-link?a=1&b=2#top".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn availability_properly_url_encodes_query_and_fragment() {
        let server = MockServer::start().await;
        let tricky_url = "https://example.org/page?a=1&b=2#section";

        Mock::given(method("GET"))
            .and(path("/available"))
            .and(query_param("url", tricky_url))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "archived_snapshots": {
                    "closest": { "available": true, "timestamp": "20260304120000" }
                }
            })))
            .mount(&server)
            .await;

        let client = WaybackClient::with_bases(
            format!("{}/available", server.uri()),
            format!("{}/save/", server.uri()),
            format!("{}/save/status", server.uri()),
        )
        .unwrap();

        let (text, color) = client.check_availability(tricky_url).await;
        assert_eq!(text, "Last archived: 2026-03-04");
        assert_eq!(color, StatusColor::Green);
    }

    #[tokio::test]
    async fn availability_retries_on_429_and_reports_rate_limit() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/available"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;

        let client = WaybackClient::with_bases(
            format!("{}/available", server.uri()),
            format!("{}/save/", server.uri()),
            format!("{}/save/status", server.uri()),
        )
        .unwrap();

        let (text, color) = client.check_availability("https://example.org/rl").await;
        assert_eq!(text, "Rate limited by archive.org (HTTP 429)");
        assert_eq!(color, StatusColor::Orange);
        assert_eq!(server.received_requests().await.unwrap().len(), 3);
    }
}
