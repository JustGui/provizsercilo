//! ibou (platform.ibou.com): a French search engine with its own index, hosted in
//! France; queries are not used for training and are kept 30 days in technical logs.
//!
//! - `POST /v1/results` (2 units): host, url, title, snippet, language, `published`.
//! - `POST /v1/passage` (3 units): the same plus the best-matching passage of the page,
//!   used when the caller asks for `extra_snippets`.
//!
//! Every 2xx is billed, an empty answer included; 4xx/5xx never are. No language,
//! country or freshness field: freshness goes in the query as ibou's `date:from..to`
//! operator, and domain restriction as `site:` operators added by the executor.

use async_trait::async_trait;
use proviz_core::models::{ExtraSnippet, SearchResult};
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::operators::Freshness;
use crate::{
    build_client, extract_domain, sanitize_results, ProviderError, SearchOutput, SearchProvider,
    SearchQuery,
};

const BASE_URL: &str = "https://platform.ibou.com/api/v1";
/// ibou rejects a longer `query` (400).
const MAX_QUERY_CHARS: usize = 512;
/// `max_results` accepts 1..=20; the price does not depend on it.
const MAX_RESULTS: usize = 20;
/// ibou returns one best passage per page without a score; it is its top choice.
const PASSAGE_SCORE: f64 = 1.0;

pub struct IbouProvider {
    client: reqwest::Client,
    base_url: String,
}

impl Default for IbouProvider {
    fn default() -> Self {
        Self {
            client: build_client(15),
            base_url: BASE_URL.into(),
        }
    }
}

#[derive(Serialize)]
struct IbouRequest<'a> {
    query: &'a str,
    max_results: usize,
}

#[derive(Deserialize)]
struct IbouResponse {
    #[serde(default)]
    results: Vec<IbouResult>,
}

#[derive(Deserialize)]
struct IbouResult {
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    snippet: String,
    language: Option<String>,
    /// ibou's estimate (YYYY-MM-DD); absent when it has none.
    published: Option<String>,
    passage: Option<IbouPassage>,
}

#[derive(Deserialize)]
struct IbouPassage {
    text: String,
}

/// The query ibou receives: the caller's text plus a `date:` operator for freshness.
fn query_text(query: &str, freshness: Option<&Freshness>) -> String {
    let query = query.trim();
    let Some(f) = freshness.filter(|f| !f.is_empty()) else {
        return query.to_string();
    };
    match f.range(crate::operators::today()) {
        (None, None) => query.to_string(),
        (from, to) => format!(
            "{query} date:{}..{}",
            from.map(|d| d.to_string()).unwrap_or_default(),
            to.map(|d| d.to_string()).unwrap_or_default()
        ),
    }
}

#[async_trait]
impl SearchProvider for IbouProvider {
    fn slug(&self) -> &str {
        "ibou"
    }

    fn supports_extra_snippets(&self) -> bool {
        true
    }

    /// `/v1/passage` costs 3 credits, `/v1/results` 2 (full_content is not offered).
    fn credits(&self, extra_snippets: bool, _full_content: bool) -> f64 {
        if extra_snippets {
            3.0
        } else {
            2.0
        }
    }

    fn validate_search(&self, q: &SearchQuery<'_>) -> Result<(), ProviderError> {
        // Refused locally: ibou would answer 400 (unbilled) and park the key.
        if query_text(q.query, q.freshness).chars().count() > MAX_QUERY_CHARS {
            return Err(ProviderError::UnsupportedQuery("query_too_long"));
        }
        Ok(())
    }

    async fn search(&self, q: SearchQuery<'_>) -> Result<SearchOutput, ProviderError> {
        let query = query_text(q.query, q.freshness);
        let endpoint = if q.extra_snippets {
            "passage"
        } else {
            "results"
        };
        let resp = self
            .client
            .post(format!("{}/{endpoint}", self.base_url))
            .header("X-API-Key", q.api_key)
            .json(&IbouRequest {
                query: &query,
                max_results: q.n.clamp(1, MAX_RESULTS),
            })
            .send()
            .await?;
        let status = resp.status().as_u16();
        if !resp.status().is_success() {
            return Err(ProviderError::Http {
                status,
                message: resp.text().await.unwrap_or_default(),
            });
        }
        let body: IbouResponse = resp
            .json()
            .await
            .map_err(|e| ProviderError::Parse(e.to_string()))?;

        let results: Vec<SearchResult> = body
            .results
            .into_iter()
            .enumerate()
            .map(|(i, r)| SearchResult {
                domain: extract_domain(&r.url),
                url: r.url,
                title: r.title,
                snippet: r.snippet,
                rank: i,
                published_date: r.published,
                language: r.language,
                full_content: None,
                extra_snippets: r.passage.filter(|p| !p.text.trim().is_empty()).map(|p| {
                    vec![ExtraSnippet {
                        chunk: p.text,
                        score: PASSAGE_SCORE,
                    }]
                }),
            })
            .collect();
        let results = sanitize_results(results);
        debug!(
            provider = "ibou",
            endpoint,
            n = results.len(),
            "search complete"
        );
        if results.is_empty() {
            return Err(ProviderError::Empty);
        }
        Ok(SearchOutput::new(results))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn freshness_becomes_a_date_operator() {
        assert_eq!(query_text(" inflation ", None), "inflation");
        let range = Freshness::from_request(None, Some("2026-10-01"), Some("2026-11-30"));
        assert_eq!(
            query_text("inflation", Some(&range)),
            "inflation date:2026-10-01..2026-11-30"
        );
        let open = Freshness {
            from: NaiveDate::from_ymd_opt(2025, 1, 1),
            ..Default::default()
        };
        assert_eq!(
            query_text("inflation", Some(&open)),
            "inflation date:2025-01-01.."
        );
        assert_eq!(
            query_text("inflation", Some(&Freshness::default())),
            "inflation"
        );
    }

    #[test]
    fn overlong_query_is_refused_locally() {
        let long = "a".repeat(MAX_QUERY_CHARS + 1);
        let q = SearchQuery {
            query: &long,
            n: 10,
            language: None,
            country: None,
            api_key: "k",
            extra_snippets: false,
            full_content: None,
            max_snippets: None,
            min_score: None,
            include_domains: &[],
            exclude_domains: &[],
            freshness: None,
        };
        assert!(matches!(
            IbouProvider::default().validate_search(&q),
            Err(ProviderError::UnsupportedQuery("query_too_long"))
        ));
    }

    /// One canned HTTP answer; returns the base URL and the raw request it received.
    async fn serve(
        status: &'static str,
        body: &'static str,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = vec![0; 8192];
            let n = stream.read(&mut buf).await.unwrap();
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        (format!("http://{address}"), handle)
    }

    fn query<'a>(extra_snippets: bool) -> SearchQuery<'a> {
        SearchQuery {
            query: "pourquoi le ciel est bleu",
            n: 30,
            language: Some("fr"),
            country: Some("fr"),
            api_key: "test-key",
            extra_snippets,
            full_content: None,
            max_snippets: None,
            min_score: None,
            include_domains: &[],
            exclude_domains: &[],
            freshness: None,
        }
    }

    #[tokio::test]
    async fn passage_endpoint_maps_results_and_passage() {
        let (base_url, request) = serve(
            "200 OK",
            r#"{"query":"q","max_results":20,"results":[{"host":"meteofrance.com","url":"https://meteofrance.com/ciel","title":"Ciel","snippet":"Bleu.","language":"fr","published":"2025-06-01","passage":{"chunk_id":1,"text":"Diffusion Rayleigh."}},{"host":"x.fr","url":"https://x.fr/a","title":"A","snippet":"s","language":"fr"}]}"#,
        )
        .await;
        let provider = IbouProvider {
            client: build_client(5),
            base_url,
        };
        let out = provider.search(query(true)).await.unwrap();
        let raw = request.await.unwrap();
        assert!(raw.starts_with("POST /passage "));
        assert!(raw.to_ascii_lowercase().contains("x-api-key: test-key"));
        assert!(raw.contains(r#""max_results":20"#));
        assert_eq!(out.results.len(), 2);
        let first = &out.results[0];
        assert_eq!(first.domain, "meteofrance.com");
        assert_eq!(first.published_date.as_deref(), Some("2025-06-01"));
        assert_eq!(first.language.as_deref(), Some("fr"));
        assert_eq!(
            first.extra_snippets.as_ref().unwrap()[0].chunk,
            "Diffusion Rayleigh."
        );
        assert!(out.results[1].published_date.is_none());
        assert!(out.results[1].extra_snippets.is_none());
    }

    #[tokio::test]
    async fn plain_search_uses_results_and_empty_is_empty() {
        let (base_url, request) =
            serve("200 OK", r#"{"query":"q","max_results":10,"results":[]}"#).await;
        let provider = IbouProvider {
            client: build_client(5),
            base_url,
        };
        let err = provider.search(query(false)).await.err().unwrap();
        assert!(matches!(err, ProviderError::Empty));
        assert!(request.await.unwrap().starts_with("POST /results "));
    }

    #[tokio::test]
    async fn no_units_left_is_a_billing_error() {
        let (base_url, _) = serve("402 Payment Required", r#"{"error":"no units"}"#).await;
        let provider = IbouProvider {
            client: build_client(5),
            base_url,
        };
        let err = provider.search(query(false)).await.err().unwrap();
        assert_eq!(
            err.error_type(),
            proviz_core::rate_limit::ErrorType::Billing
        );
    }
}
