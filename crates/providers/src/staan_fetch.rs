use std::time::{Duration, Instant};

use async_trait::async_trait;
use proviz_core::models::FullContent;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::{
    build_client, ContentDoc, ContentOutput, ContentProvider, ContentQuery, ProviderError,
};

/// Staan Fetch (`POST /v1/fetch`, docs.staan.ai/docs/fetch): URL -> markdown/text,
/// PDF and DOCX included. Content extraction only, so it is a separate provider
/// (`staan-fetch`) with its own key row (it may hold the same secret as `STAAN_KEY_1`):
/// a Fetch failure then never parks a search key, and per-tenant keys, which can only
/// search, are never tried here.
///
/// `max_age` is left unset: Staan serves its cached copy whatever its age, else fetches
/// live. With `max_age`, a site that refuses live fetches (Legifrance: 403) returns
/// nothing instead of the older copy, and this pool only sees pages we failed to read.
///
/// Billed per URL returned in `results` (EUR 0.50 / 1k); URLs in `errors` are free.
/// Pages that need JavaScript or a login come back as `unsupported`/`blocked` and fall
/// through to the next extractor.
pub struct StaanFetchProvider {
    client: reqwest::Client,
    base: String,
    /// Staan rate-limits Fetch per account (2 req/s by default), not per key, so calls
    /// from this process are spaced here; the executor sends a batch's chunks in turn.
    spacing: Duration,
    next_slot: Mutex<Instant>,
}

pub const DEFAULT_BASE: &str = "https://api.staan.ai";
/// Staan's per-request cap.
const STAAN_FETCH_MAX_BATCH: usize = 10;

impl Default for StaanFetchProvider {
    fn default() -> Self {
        let qps = std::env::var("STAAN_FETCH_QPS")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|q| *q > 0.0)
            .unwrap_or(2.0);
        Self::new(DEFAULT_BASE, qps)
    }
}

impl StaanFetchProvider {
    pub fn new(base: impl Into<String>, qps: f64) -> Self {
        Self {
            // Staan stops a live fetch at 20 s per URL; leave room to read its answer.
            client: build_client(30),
            base: base.into().trim_end_matches('/').to_string(),
            spacing: Duration::from_secs_f64(1.0 / qps),
            next_slot: Mutex::new(Instant::now()),
        }
    }

    async fn wait_for_slot(&self) {
        let wait = {
            let mut slot = self.next_slot.lock().await;
            let now = Instant::now();
            let start = (*slot).max(now);
            *slot = start + self.spacing;
            start - now
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

#[derive(Serialize)]
struct FetchRequest<'a> {
    urls: &'a [String],
    format: &'static str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    include_raw_html: bool,
}

#[derive(Deserialize)]
struct FetchResponse {
    #[serde(default)]
    results: Vec<FetchResult>,
    #[serde(default)]
    errors: Vec<FetchError>,
}

#[derive(Deserialize)]
struct FetchResult {
    url: String,
    title: Option<String>,
    content: Option<String>,
    content_error: Option<String>,
    content_format: Option<String>,
    raw_html: Option<String>,
    metadata: Option<FetchMetadata>,
}

#[derive(Deserialize)]
struct FetchMetadata {
    published_at: Option<String>,
}

#[derive(Deserialize)]
struct FetchError {
    url: String,
    status: String,
    http_status: Option<u16>,
}

/// Staan offers markdown or text; html is the raw page (`include_raw_html`).
/// "text" is served as markdown, like you-com: Staan's text puts an HTML page on one
/// line (no paragraphs, tables flattened, "1er" split into "1 er"), while its markdown
/// keeps paragraphs, headings and tables without link noise. PDFs are text either way;
/// `content_format` states what came back.
fn resolve_format(hint: &str) -> (&'static str, bool) {
    match hint {
        "html" => ("markdown", true),
        _ => ("markdown", false),
    }
}

fn parse_fetch_response(
    body: &str,
    requested: &[String],
    want_html: bool,
) -> Result<ContentOutput, ProviderError> {
    let parsed: FetchResponse =
        serde_json::from_str(body).map_err(|e| ProviderError::Parse(e.to_string()))?;

    let mut docs = Vec::new();
    let mut failed: Vec<(String, String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for r in parsed.results {
        seen.insert(r.url.clone());
        let (text, format) = if want_html {
            (r.raw_html, "html".to_string())
        } else {
            (
                r.content,
                r.content_format.unwrap_or_else(|| "markdown".into()),
            )
        };
        match text.filter(|t| !t.trim().is_empty()) {
            Some(text) => {
                let length = text.len();
                docs.push(ContentDoc {
                    url: r.url,
                    title: r.title,
                    published_date: r.metadata.and_then(|m| m.published_at),
                    content: FullContent {
                        text,
                        format,
                        length,
                    },
                });
            }
            None => {
                let reason = r.content_error.unwrap_or_else(|| "empty".into());
                failed.push((r.url, format!("staan: {reason}")));
            }
        }
    }
    for e in parsed.errors {
        seen.insert(e.url.clone());
        let reason = match e.http_status {
            Some(code) => format!("staan: {} (origin {code})", e.status),
            None => format!("staan: {}", e.status),
        };
        failed.push((e.url, reason));
    }
    // Staan adds https:// to a scheme-less URL and may echo it changed; anything we
    // asked for and cannot match is a miss for the next extractor.
    for u in requested {
        if !seen.contains(u) {
            failed.push((u.clone(), "no content returned".into()));
        }
    }
    Ok(ContentOutput { docs, failed })
}

#[async_trait]
impl ContentProvider for StaanFetchProvider {
    fn slug(&self) -> &str {
        "staan-fetch"
    }

    fn max_batch(&self) -> usize {
        STAAN_FETCH_MAX_BATCH
    }

    async fn fetch(&self, q: ContentQuery<'_>) -> Result<ContentOutput, ProviderError> {
        let (format, want_html) = resolve_format(q.format);
        let body = FetchRequest {
            urls: q.urls,
            format,
            include_raw_html: want_html,
        };
        self.wait_for_slot().await;
        let resp = self
            .client
            .post(format!("{}/v1/fetch", self.base))
            .bearer_auth(q.api_key)
            .json(&body)
            .send()
            .await?;
        let status = resp.status().as_u16();
        if status == 429 {
            return Err(ProviderError::RateLimit);
        }
        if !resp.status().is_success() {
            return Err(ProviderError::Http {
                status,
                message: resp.text().await.unwrap_or_default(),
            });
        }
        let text = resp
            .text()
            .await
            .map_err(|e| ProviderError::Parse(e.to_string()))?;
        parse_fetch_response(&text, q.urls, want_html)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn results_become_docs_and_errors_become_misses() {
        let body = r#"{
          "request_id": "r1",
          "results": [
            {"url":"https://a.fr/1","title":"A","content":"Body A","content_format":"text",
             "file_type":"html","source":"live","metadata":{"published_at":"2026-11-01"}},
            {"url":"https://b.fr/doc.pdf","content":"PDF text","content_format":"text",
             "file_type":"pdf","source":"live"},
            {"url":"https://c.fr/x","content":"","content_error":"too_short",
             "content_format":"text","file_type":"html","source":"live"}
          ],
          "errors": [
            {"url":"https://d.fr/y","status":"blocked","message":"origin 403","http_status":403},
            {"url":"https://e.fr/z","status":"timeout","message":"over 20 s"}
          ],
          "usage": {"urls_billed": 3}
        }"#;
        let requested = urls(&[
            "https://a.fr/1",
            "https://b.fr/doc.pdf",
            "https://c.fr/x",
            "https://d.fr/y",
            "https://e.fr/z",
            "https://f.fr/never",
        ]);
        let out = parse_fetch_response(body, &requested, false).unwrap();
        assert_eq!(out.docs.len(), 2);
        assert_eq!(out.docs[0].content.text, "Body A");
        assert_eq!(out.docs[0].content.format, "text");
        assert_eq!(out.docs[0].published_date.as_deref(), Some("2026-11-01"));
        assert_eq!(out.docs[1].url, "https://b.fr/doc.pdf");
        let failed: std::collections::HashMap<_, _> = out.failed.into_iter().collect();
        assert_eq!(failed["https://c.fr/x"], "staan: too_short");
        assert_eq!(failed["https://d.fr/y"], "staan: blocked (origin 403)");
        assert_eq!(failed["https://e.fr/z"], "staan: timeout");
        assert_eq!(failed["https://f.fr/never"], "no content returned");
    }

    #[test]
    fn text_is_asked_as_markdown() {
        assert_eq!(resolve_format("text"), ("markdown", false));
        assert_eq!(resolve_format("markdown"), ("markdown", false));
        assert_eq!(resolve_format("html"), ("markdown", true));
    }

    #[test]
    fn html_reads_raw_html() {
        let body = r#"{"results":[{"url":"u","content":"md","raw_html":"<p>x</p>",
            "content_format":"markdown","file_type":"html","source":"cache"}],"errors":[]}"#;
        let out = parse_fetch_response(body, &urls(&["u"]), true).unwrap();
        assert_eq!(out.docs[0].content.text, "<p>x</p>");
        assert_eq!(out.docs[0].content.format, "html");
    }

    #[test]
    fn request_body_never_sends_unknown_fields() {
        // Staan rejects unknown parameters with 400.
        let u = urls(&["https://a.fr"]);
        let v = serde_json::to_value(FetchRequest {
            urls: &u,
            format: "text",
            include_raw_html: false,
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"urls": ["https://a.fr"], "format": "text"})
        );
    }

    #[tokio::test]
    async fn calls_are_spaced_to_the_account_rate() {
        let p = StaanFetchProvider::new(DEFAULT_BASE, 20.0); // 50 ms apart
        let start = Instant::now();
        for _ in 0..3 {
            p.wait_for_slot().await;
        }
        assert!(start.elapsed() >= Duration::from_millis(100));
    }
}
