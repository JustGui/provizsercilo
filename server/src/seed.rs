/// Auto-register providers and keys from environment variables at startup.
///
/// Convention:
///   API-key providers:  {SLUG}_KEY_1, {SLUG}_KEY_2, …   (e.g. BRAVE_KEY_1)
///   URL providers:      {SLUG}_INSTANCE_1, …            (e.g. SEARXNG_INSTANCE_1)
///                       DDG_BRIDGE_1, DDG_BRIDGE_2, …
///
/// This runs before the HTTP server starts and is fully idempotent:
/// existing providers/keys are left untouched.
use std::collections::HashMap;

use proviz_core::models::{ApiKey, Provider};
use tracing::{info, warn};
use uuid::Uuid;

struct ProviderDef {
    name: &'static str,
    priority: i64,
    /// Env-var prefix used to find key refs (e.g. "BRAVE_KEY" → BRAVE_KEY_1, BRAVE_KEY_2…)
    key_prefix: &'static str,
    no_cache: bool,
    keys: KeyDefaults,
}

/// What a seeded key starts with, beyond its env var.
struct KeyDefaults {
    /// A conventional single-key env var also accepted (e.g. `DEEPSEEK_API_KEY`).
    single_key_env: Option<&'static str>,
    max_queue_ms: Option<i64>,
    rps_limit: Option<f64>,
    cost_per_mille: Option<f64>,
    currency: Option<&'static str>,
}

impl KeyDefaults {
    const NONE: KeyDefaults = KeyDefaults {
        single_key_env: None,
        max_queue_ms: None,
        rps_limit: None,
        cost_per_mille: None,
        currency: None,
    };
}

// Priority convention: lower number = preferred (matches norm_inv scoring and group member p0/p1/…).
// DDG individual backends are ordered to match the bridge's default BACKEND_ORDER:
//   yandex, startpage, yahoo, duckduckgo, brave
// (ddg-google / ddg-mojeek dropped 2026-09-26: they return nothing from a datacenter IP.
//  Existing rows are not deleted by this seed - deactivate them via the admin API.)
// Note: the old "ddg" fan-out provider is intentionally absent — each backend is now its own
// candidate so cooldowns are isolated. Deactivate any existing "ddg" row via the admin API:
//   PATCH /admin/providers/ddg  { "is_active": false }
static PROVIDERS: &[(&str, ProviderDef)] = &[
    (
        "deepseek",
        ProviderDef {
            name: "DeepSeek",
            priority: 18,
            key_prefix: "DEEPSEEK_KEY",
            no_cache: false,
            keys: KeyDefaults {
                single_key_env: Some("DEEPSEEK_API_KEY"),
                max_queue_ms: Some(3000),
                rps_limit: Some(5.0),
                cost_per_mille: Some(0.75),
                currency: Some("USD"),
            },
        },
    ),
    (
        "ddg-yandex",
        ProviderDef {
            name: "DDG Bridge (Yandex backend)",
            priority: 1,
            key_prefix: "DDG_BRIDGE",
            no_cache: true,
            keys: KeyDefaults::NONE,
        },
    ),
    (
        "ddg-startpage",
        ProviderDef {
            name: "DDG Bridge (Startpage backend)",
            priority: 3,
            key_prefix: "DDG_BRIDGE",
            no_cache: true,
            keys: KeyDefaults::NONE,
        },
    ),
    (
        "ddg-yahoo",
        ProviderDef {
            name: "DDG Bridge (Yahoo backend)",
            priority: 4,
            key_prefix: "DDG_BRIDGE",
            no_cache: true,
            keys: KeyDefaults::NONE,
        },
    ),
    (
        "ddg-duckduckgo",
        ProviderDef {
            name: "DDG Bridge (DuckDuckGo backend)",
            priority: 6,
            key_prefix: "DDG_BRIDGE",
            no_cache: true,
            keys: KeyDefaults::NONE,
        },
    ),
    (
        "ddg-brave",
        ProviderDef {
            name: "DDG Bridge (Brave backend)",
            priority: 7,
            key_prefix: "DDG_BRIDGE",
            no_cache: true,
            keys: KeyDefaults::NONE,
        },
    ),
    (
        "searxng",
        ProviderDef {
            name: "SearXNG",
            priority: 8,
            key_prefix: "SEARXNG_INSTANCE",
            no_cache: false,
            keys: KeyDefaults::NONE,
        },
    ),
    (
        "brave",
        ProviderDef {
            name: "Brave Search",
            priority: 9,
            key_prefix: "BRAVE_KEY",
            no_cache: false,
            keys: KeyDefaults::NONE,
        },
    ),
    (
        "tavily",
        ProviderDef {
            name: "Tavily",
            priority: 10,
            key_prefix: "TAVILY_KEY",
            no_cache: false,
            keys: KeyDefaults::NONE,
        },
    ),
    (
        "mojeek",
        ProviderDef {
            name: "Mojeek",
            priority: 11,
            key_prefix: "MOJEEK_KEY",
            no_cache: false,
            keys: KeyDefaults::NONE,
        },
    ),
    (
        "serper",
        ProviderDef {
            name: "Serper (Google)",
            priority: 12,
            key_prefix: "SERPER_KEY",
            no_cache: false,
            keys: KeyDefaults::NONE,
        },
    ),
    (
        "exa",
        ProviderDef {
            name: "Exa",
            priority: 13,
            key_prefix: "EXA_KEY",
            no_cache: false,
            keys: KeyDefaults::NONE,
        },
    ),
    (
        "staan",
        ProviderDef {
            name: "Staan",
            priority: 14,
            key_prefix: "STAAN_KEY",
            no_cache: false,
            // Billed in credits (a plain search 1, a "search for AI" 2); no default
            // price: Staan's rate is per contract, set on the key by the operator.
            keys: KeyDefaults::NONE,
        },
    ),
    (
        // Staan Fetch (page extraction). Its own key row, apart from the search keys
        // (STAAN_KEY_n), so a Fetch failure never parks a search key. The secret may
        // be the same as STAAN_KEY_1 when that key has Fetch access.
        "staan-fetch",
        ProviderDef {
            name: "Staan Fetch",
            priority: 19,
            key_prefix: "STAAN_FETCH_KEY",
            no_cache: false,
            keys: KeyDefaults::NONE,
        },
    ),
    (
        // 3 requests/s for the whole organisation; EUR 1 per 1,000 credits excl. VAT:
        // /v1/passage (extra_snippets) 3 credits, /v1/results 2.
        "ibou",
        ProviderDef {
            name: "ibou",
            priority: 20,
            key_prefix: "IBOU_KEY",
            no_cache: false,
            keys: KeyDefaults {
                single_key_env: Some("IBOU_API_KEY"),
                max_queue_ms: None,
                rps_limit: Some(3.0),
                cost_per_mille: Some(1.0),
                currency: Some("EUR"),
            },
        },
    ),
    (
        "decodo",
        ProviderDef {
            name: "Decodo Fast Search",
            priority: 15,
            key_prefix: "DECODO_KEY",
            no_cache: false,
            keys: KeyDefaults::NONE,
        },
    ),
    (
        "you-com",
        ProviderDef {
            name: "You.com",
            priority: 16,
            key_prefix: "YOU_COM_KEY",
            no_cache: false,
            keys: KeyDefaults::NONE,
        },
    ),
    (
        "parallel",
        ProviderDef {
            name: "Parallel",
            priority: 17,
            key_prefix: "PARALLEL_KEY",
            no_cache: false,
            keys: KeyDefaults::NONE,
        },
    ),
];

pub async fn seed_from_env(storage: &dyn proviz_core::storage::StorageBackend) {
    // Build a map of existing slugs → provider id to avoid duplicate inserts.
    let existing: HashMap<String, String> = storage
        .list_providers()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|p| (p.slug.clone(), p.id.clone()))
        .collect();

    // Build a (provider_id, key_ref) set to avoid duplicate inserts per provider.
    let existing_key_pairs: std::collections::HashSet<(String, String)> = storage
        .list_api_keys()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|k| (k.provider_id, k.key_ref))
        .collect();

    for (slug, def) in PROVIDERS {
        // Collect key refs for this provider (index 1, 2, 3…).
        let mut key_refs: Vec<(String, String)> = (1..=9)
            .filter_map(|i| {
                let env_name = format!("{}_{}", def.key_prefix, i);
                let val = std::env::var(&env_name).unwrap_or_default();
                if val.is_empty() {
                    None
                } else {
                    Some((env_name, val))
                }
            })
            .collect();

        // Also accept the provider's conventional single-key name (DEEPSEEK_API_KEY).
        if let Some(env_name) = def.keys.single_key_env {
            if let Ok(value) = std::env::var(env_name) {
                if !value.is_empty() && !key_refs.iter().any(|(_, v)| v == &value) {
                    key_refs.push((env_name.into(), value));
                }
            }
        }

        if key_refs.is_empty() {
            continue; // No keys configured — skip entirely.
        }

        // Ensure provider row exists; always sync priority in case it changed.
        let provider_id = if let Some(id) = existing.get(*slug) {
            let _ = storage
                .update_provider_fields(slug, Some(def.priority), None, None, None)
                .await;
            id.clone()
        } else {
            let p = Provider {
                id: Uuid::new_v4().to_string(),
                slug: slug.to_string(),
                name: def.name.to_string(),
                base_url: None,
                is_active: true,
                priority: def.priority,
                avg_latency_ms: None,
                coverage_scores: HashMap::new(),
                notes: None,
                no_cache: def.no_cache,
                rate_limit_cooldown_secs: None,
                created_at: String::new(),
            };
            match storage.create_provider(p).await {
                Ok(created) => {
                    info!(slug, "auto-registered provider");
                    created.id
                }
                Err(e) => {
                    warn!(slug, error = %e, "failed to create provider");
                    continue;
                }
            }
        };

        // Add any key refs not already present for this provider.
        for (i, (key_ref, _)) in key_refs.iter().enumerate() {
            if existing_key_pairs.contains(&(provider_id.clone(), key_ref.clone())) {
                continue;
            }
            let key = ApiKey {
                id: Uuid::new_v4().to_string(),
                provider_id: provider_id.clone(),
                label: format!("{}-{}", slug, i + 1),
                key_ref: key_ref.clone(),
                is_active: true,
                max_queue_ms: def.keys.max_queue_ms,
                rps_limit: def.keys.rps_limit,
                rpm_limit: None,
                rpd_limit: None,
                last_used_at: None,
                created_at: String::new(),
                cost_per_mille: def.keys.cost_per_mille,
                currency: def.keys.currency.map(Into::into),
                tenant: None,
                external_id: None,
            };
            match storage.create_api_key(key).await {
                Ok(_) => info!(slug, key_ref, "auto-registered key"),
                Err(e) => warn!(slug, key_ref, error = %e, "failed to add key"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proviz_core::storage::StorageBackend;

    #[tokio::test]
    async fn deepseek_single_key_is_seeded_idempotently_as_a_reference() {
        let original = std::env::var("DEEPSEEK_API_KEY").ok();
        std::env::set_var("DEEPSEEK_API_KEY", "deepseek-seed-test-only");
        let storage = storage_sqlite::Storage::open(std::path::Path::new(":memory:")).unwrap();
        seed_from_env(&storage).await;
        seed_from_env(&storage).await;
        match original {
            Some(value) => std::env::set_var("DEEPSEEK_API_KEY", value),
            None => std::env::remove_var("DEEPSEEK_API_KEY"),
        }
        let provider = storage
            .list_providers()
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.slug == "deepseek")
            .unwrap();
        let keys: Vec<_> = storage
            .list_api_keys()
            .await
            .unwrap()
            .into_iter()
            .filter(|k| k.provider_id == provider.id && k.key_ref == "DEEPSEEK_API_KEY")
            .collect();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].rps_limit, Some(5.0));
        assert_eq!(keys[0].max_queue_ms, Some(3000));
        assert_eq!(keys[0].cost_per_mille, Some(0.75));
        assert_eq!(keys[0].currency.as_deref(), Some("USD"));
    }

    #[tokio::test]
    async fn ibou_single_key_gets_its_rate_and_price() {
        let original = std::env::var("IBOU_API_KEY").ok();
        std::env::set_var("IBOU_API_KEY", "ibou-seed-test-only");
        let storage = storage_sqlite::Storage::open(std::path::Path::new(":memory:")).unwrap();
        seed_from_env(&storage).await;
        match original {
            Some(value) => std::env::set_var("IBOU_API_KEY", value),
            None => std::env::remove_var("IBOU_API_KEY"),
        }
        let provider = storage
            .list_providers()
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.slug == "ibou")
            .unwrap();
        let keys: Vec<_> = storage
            .list_api_keys()
            .await
            .unwrap()
            .into_iter()
            .filter(|k| k.provider_id == provider.id && k.key_ref == "IBOU_API_KEY")
            .collect();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].rps_limit, Some(3.0));
        assert_eq!(keys[0].max_queue_ms, None);
        assert_eq!(keys[0].cost_per_mille, Some(1.0));
        assert_eq!(keys[0].currency.as_deref(), Some("EUR"));
    }
}
