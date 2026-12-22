use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Provider {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub base_url: Option<String>,
    pub is_active: bool,
    pub priority: i64,
    pub avg_latency_ms: Option<i64>,
    pub coverage_scores: HashMap<String, f64>,
    pub notes: Option<String>,
    pub created_at: String,
    #[serde(default)]
    pub no_cache: bool,
    /// Seconds a key of this provider stays blocked after the provider answers
    /// "too many requests" (HTTP 429). `None` keeps the default of 60 s.
    #[serde(default)]
    pub rate_limit_cooldown_secs: Option<i64>,
}

impl Provider {
    /// The block after a "too many requests" answer, when set on the provider.
    pub fn rate_limit_cooldown(&self) -> Option<u64> {
        self.rate_limit_cooldown_secs
            .filter(|s| *s >= 0)
            .map(|s| s as u64)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKey {
    pub id: String,
    pub provider_id: String,
    pub label: String,
    pub key_ref: String,
    pub is_active: bool,
    pub rps_limit: Option<f64>,
    pub rpm_limit: Option<i64>,
    pub rpd_limit: Option<i64>,
    /// NULL/zero disables pacing and preserves immediate budget skips.
    #[serde(default)]
    pub max_queue_ms: Option<i64>,
    pub last_used_at: Option<String>,
    pub created_at: String,
    /// Subscription cost per 1000 requests, in `currency`. `None` = cost unknown/free.
    pub cost_per_mille: Option<f64>,
    /// ISO 4217 currency code (e.g. "USD", "EUR") for `cost_per_mille`.
    pub currency: Option<String>,
    /// Caller tenant this key belongs to (e.g. `team:<uuid>`). A tenant key is used
    /// only by requests naming that tenant, never by the shared pool.
    #[serde(default)]
    pub tenant: Option<String>,
    /// The vendor's own id for a key sercilo created through the vendor API
    /// (needed to delete it there).
    #[serde(default)]
    pub external_id: Option<String>,
}

impl ApiKey {
    /// Tightest positive per-second rate; daily caps are enforced separately.
    pub fn pacing_rate(&self) -> Option<f64> {
        if self.max_queue_ms.unwrap_or(0) <= 0 {
            return None;
        }
        self.rps_limit
            .filter(|r| r.is_finite() && *r > 0.0)
            .into_iter()
            .chain(self.rpm_limit.filter(|r| *r > 0).map(|r| r as f64 / 60.0))
            .reduce(f64::min)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Group {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupMember {
    pub id: String,
    pub group_id: String,
    pub api_key_id: String,
    pub priority: i64,
    pub is_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub url: String,
    pub title: String,
    pub snippet: String,
    pub domain: String,
    pub rank: usize,
    pub published_date: Option<String>,
    pub language: Option<String>,
    /// Full page body, when `full_content` was requested and the provider supports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_content: Option<FullContent>,
    /// Semantically scored passages, when `extra_snippets` was requested and the
    /// provider supports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_snippets: Option<Vec<ExtraSnippet>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FullContent {
    pub text: String,
    /// What `text` actually is ("markdown" | "html" | "text") - the provider's
    /// best-effort match to the requested format, stamped truthfully.
    pub format: String,
    pub length: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtraSnippet {
    pub chunk: String,
    pub score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RateEvent {
    pub id: String,
    pub api_key_id: String,
    pub event_type: String,
    pub occurred_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchLog {
    pub id: String,
    pub query_hash: String,
    pub group_slug: Option<String>,
    pub language: Option<String>,
    pub country: Option<String>,
    pub provider_slug: Option<String>,
    pub api_key_id: Option<String>,
    pub n_requested: Option<i64>,
    pub n_returned: Option<i64>,
    pub duration_ms: Option<i64>,
    pub cache_hit: bool,
    pub success: Option<bool>,
    pub error_type: Option<String>,
    pub fallback_chain: Option<String>,
    pub requested_at: String,
    /// Cost snapshot at request time (`api_key.cost_per_mille / 1000`), so later
    /// CPM changes don't retroactively distort historical totals.
    pub cost: Option<f64>,
    pub currency: Option<String>,
}

/// A (provider, api_key) pair with optional group membership context.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub provider: Provider,
    pub api_key: ApiKey,
    /// Priority override from group_member; None when not using a group.
    pub member_priority: Option<i64>,
}

impl Candidate {
    pub fn effective_priority(&self) -> i64 {
        self.member_priority.unwrap_or(self.provider.priority)
    }
}
