use std::collections::HashMap;

use crate::{
    language_profile::{LanguageProfile, ProfileMatcher},
    models::{ApiKey, Candidate, Provider},
    rate_limit::{ErrorType, RateLimitState, UsageTracker},
    selector::{SelectRequest, Selector},
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_provider(slug: &str, priority: i64, active: bool) -> Provider {
    Provider {
        id: slug.to_string(),
        slug: slug.to_string(),
        name: slug.to_string(),
        base_url: None,
        is_active: active,
        priority,
        avg_latency_ms: None,
        coverage_scores: HashMap::new(),
        notes: None,
        no_cache: false,
        rate_limit_cooldown_secs: None,
        created_at: String::new(),
    }
}

fn make_key(id: &str, provider_id: &str, active: bool) -> ApiKey {
    ApiKey {
        id: id.to_string(),
        provider_id: provider_id.to_string(),
        label: id.to_string(),
        key_ref: format!("{id}_REF"),
        is_active: active,
        max_queue_ms: None,
        rps_limit: None,
        rpm_limit: None,
        rpd_limit: None,
        last_used_at: None,
        created_at: String::new(),
        cost_per_mille: None,
        currency: None,
        tenant: None,
        external_id: None,
    }
}

fn make_candidate(slug: &str, key_id: &str, priority: i64, active: bool) -> Candidate {
    Candidate {
        provider: make_provider(slug, priority, active),
        api_key: make_key(key_id, slug, active),
        member_priority: None,
    }
}

fn make_selector() -> Selector {
    Selector::new(
        RateLimitState::default(),
        UsageTracker::default(),
        ProfileMatcher::new(vec![]),
    )
}

// ---------------------------------------------------------------------------
// Rate limit tests
// ---------------------------------------------------------------------------

#[test]
fn test_rate_limit_cooldown() {
    let rl = RateLimitState::default();
    assert!(!rl.is_limited("key1"));
    rl.report_error("key1", ErrorType::Rps); // 5s cooldown
    assert!(rl.is_limited("key1"));
    assert!(rl.cooldown_remaining_ms("key1") > 0);
    assert!(rl.cooldown_remaining_ms("key1") <= 5000);
}

#[test]
fn test_rate_limit_different_keys() {
    let rl = RateLimitState::default();
    rl.report_error("key1", ErrorType::Rpm);
    assert!(rl.is_limited("key1"));
    assert!(!rl.is_limited("key2"));
}

#[test]
fn test_error_type_cooldown_ordering() {
    assert!(ErrorType::Rps.cooldown_secs() < ErrorType::Rpm.cooldown_secs());
    assert!(ErrorType::Rpm.cooldown_secs() < ErrorType::Rpd.cooldown_secs());
    assert!(ErrorType::Auth.cooldown_secs() > ErrorType::Empty.cooldown_secs());
}

// ---------------------------------------------------------------------------
// Usage tracker tests
// ---------------------------------------------------------------------------

#[test]
fn test_usage_tracker_headroom_no_limit() {
    let ut = UsageTracker::default();
    // No limit configured → always full headroom
    assert_eq!(ut.rpm_headroom("key1", None), 1.0);
    assert_eq!(ut.rpd_headroom("key1", None), 1.0);
    assert_eq!(ut.rps_headroom("key1", None), 1.0);
}

#[test]
fn test_usage_tracker_decrements_on_reserve() {
    let ut = UsageTracker::default();
    assert_eq!(ut.rpm_headroom("key1", Some(10)), 1.0);
    ut.reserve("key1");
    let headroom = ut.rpm_headroom("key1", Some(10));
    assert!(headroom < 1.0);
    assert!(headroom >= 0.9);
}

#[test]
fn test_usage_tracker_five_min_count() {
    let ut = UsageTracker::default();
    assert_eq!(ut.five_min_count("key1"), 0);
    ut.reserve("key1");
    ut.reserve("key1");
    assert_eq!(ut.five_min_count("key1"), 2);
}

// ---------------------------------------------------------------------------
// Selector tests
// ---------------------------------------------------------------------------

#[test]
fn test_selector_picks_lowest_priority() {
    let sel = make_selector();
    let pool = vec![
        make_candidate("brave", "k1", 5, true),
        make_candidate("tavily", "k2", 0, true), // lower priority = preferred
    ];
    let req = SelectRequest::default();
    let winner = sel.select(&pool, &req, &[], false).candidate.unwrap();
    assert_eq!(winner.provider.slug, "tavily");
}

#[test]
fn test_selector_skips_inactive_provider() {
    let sel = make_selector();
    let pool = vec![
        make_candidate("brave", "k1", 0, false), // inactive
        make_candidate("tavily", "k2", 5, true),
    ];
    let req = SelectRequest::default();
    let winner = sel.select(&pool, &req, &[], false).candidate.unwrap();
    assert_eq!(winner.provider.slug, "tavily");
}

#[test]
fn test_selector_skips_rate_limited_key() {
    let rl = RateLimitState::default();
    rl.report_error("k1", ErrorType::Rpm);
    let sel = Selector::new(rl, UsageTracker::default(), ProfileMatcher::new(vec![]));

    let pool = vec![
        make_candidate("brave", "k1", 0, true), // rate limited
        make_candidate("tavily", "k2", 5, true),
    ];
    let req = SelectRequest::default();
    let winner = sel.select(&pool, &req, &[], false).candidate.unwrap();
    assert_eq!(winner.provider.slug, "tavily");
}

#[test]
fn test_selector_skips_excluded_key() {
    let sel = make_selector();
    let pool = vec![
        make_candidate("brave", "k1", 0, true),
        make_candidate("tavily", "k2", 5, true),
    ];
    let req = SelectRequest::default();
    let winner = sel
        .select(&pool, &req, &["k1".to_string()], false)
        .candidate
        .unwrap();
    assert_eq!(winner.provider.slug, "tavily");
}

#[test]
fn test_selector_returns_none_when_all_excluded() {
    let sel = make_selector();
    let pool = vec![make_candidate("brave", "k1", 0, true)];
    let req = SelectRequest::default();
    let outcome = sel.select(&pool, &req, &["k1".to_string()], false);
    assert!(outcome.candidate.is_none());
    // Skip reasons must survive even with debug=false — this is what lets
    // the executor explain a total-exhaustion 503 instead of returning empty.
    assert!(!outcome.decisions.is_empty());
}

#[test]
fn test_selector_debug_output() {
    let sel = make_selector();
    let pool = vec![
        make_candidate("brave", "k1", 0, true),
        make_candidate("tavily", "k2", 5, true),
    ];
    let req = SelectRequest::default();
    let outcome = sel.select(&pool, &req, &[], true);
    assert!(outcome.candidate.is_some());
    assert!(!outcome.decisions.is_empty());
    // Winner should have outcome "selected"
    let selected = outcome.decisions.iter().find(|d| d.outcome == "selected");
    assert!(selected.is_some());
}

#[test]
fn test_selector_respects_request_exclude_provider_slugs() {
    let sel = make_selector();
    let pool = vec![
        make_candidate("brave", "k1", 0, true),
        make_candidate("tavily", "k2", 5, true),
    ];
    let req = SelectRequest {
        exclude_provider_slugs: vec!["brave".to_string()],
        ..Default::default()
    };
    let winner = sel.select(&pool, &req, &[], false).candidate.unwrap();
    assert_eq!(winner.provider.slug, "tavily");
}

// ---------------------------------------------------------------------------
// Language profile tests
// ---------------------------------------------------------------------------

#[test]
fn test_profile_specificity_exact_match() {
    let matcher = ProfileMatcher::new(vec![
        LanguageProfile {
            language: "*".into(),
            country: "*".into(),
            priority: vec!["fallback".into()],
            exclude: vec![],
        },
        LanguageProfile {
            language: "fr".into(),
            country: "*".into(),
            priority: vec!["lang_match".into()],
            exclude: vec![],
        },
        LanguageProfile {
            language: "fr".into(),
            country: "fr".into(),
            priority: vec!["exact".into()],
            exclude: vec![],
        },
    ]);
    let p = matcher.find(Some("fr"), Some("fr")).unwrap();
    assert_eq!(p.priority[0], "exact");
}

#[test]
fn test_profile_language_wildcard_fallback() {
    let matcher = ProfileMatcher::new(vec![
        LanguageProfile {
            language: "*".into(),
            country: "*".into(),
            priority: vec!["catchall".into()],
            exclude: vec![],
        },
        LanguageProfile {
            language: "fr".into(),
            country: "*".into(),
            priority: vec!["french".into()],
            exclude: vec![],
        },
    ]);
    let p = matcher.find(Some("fr"), Some("ca")).unwrap();
    assert_eq!(p.priority[0], "french");
}

#[test]
fn test_profile_global_fallback() {
    let matcher = ProfileMatcher::new(vec![LanguageProfile {
        language: "*".into(),
        country: "*".into(),
        priority: vec!["global".into()],
        exclude: vec![],
    }]);
    let p = matcher.find(Some("ja"), Some("jp")).unwrap();
    assert_eq!(p.priority[0], "global");
}

#[test]
fn test_profile_coverage_boost() {
    let profile = LanguageProfile {
        language: "en".into(),
        country: "*".into(),
        priority: vec!["mojeek".into(), "brave".into(), "tavily".into()],
        exclude: vec![],
    };
    let boost_mojeek = ProfileMatcher::coverage_boost(&profile, "mojeek");
    let boost_brave = ProfileMatcher::coverage_boost(&profile, "brave");
    let boost_tavily = ProfileMatcher::coverage_boost(&profile, "tavily");
    let boost_unknown = ProfileMatcher::coverage_boost(&profile, "serper");

    assert!(boost_mojeek > boost_brave);
    assert!(boost_brave > boost_tavily);
    assert_eq!(boost_unknown, 0.0);
}

#[test]
fn test_profile_exclude_removes_from_pool() {
    let sel = Selector::new(
        RateLimitState::default(),
        UsageTracker::default(),
        ProfileMatcher::new(vec![LanguageProfile {
            language: "fr".into(),
            country: "*".into(),
            priority: vec![],
            exclude: vec!["mojeek".into()],
        }]),
    );

    let pool = vec![
        make_candidate("mojeek", "k1", 0, true),
        make_candidate("brave", "k2", 5, true),
    ];
    let req = SelectRequest {
        language: Some("fr".to_string()),
        ..Default::default()
    };
    let winner = sel.select(&pool, &req, &[], false).candidate.unwrap();
    assert_eq!(winner.provider.slug, "brave");
}

// ---------------------------------------------------------------------------
// Key resolver tests
// ---------------------------------------------------------------------------

#[test]
fn test_resolve_key_from_env() {
    use crate::key_resolver::resolve_key;
    let dir = std::path::PathBuf::from("/tmp/nonexistent_secrets_dir_proviz");
    std::env::set_var("PROVIZ_TEST_KEY_XYZ", "test-secret-value");
    let result = resolve_key("PROVIZ_TEST_KEY_XYZ", &dir).unwrap();
    assert_eq!(result, "test-secret-value");
    std::env::remove_var("PROVIZ_TEST_KEY_XYZ");
}

#[test]
fn test_resolve_key_not_found() {
    use crate::key_resolver::resolve_key;
    let dir = std::path::PathBuf::from("/tmp/nonexistent_secrets_dir_proviz");
    let result = resolve_key("PROVIZ_NONEXISTENT_KEY_12345", &dir);
    assert!(result.is_err());
}

#[test]
fn test_resolve_key_from_file() {
    use crate::key_resolver::resolve_key;
    let dir = tempdir::TempDir::new("proviz_test").expect("tempdir");
    let key_file = dir.path().join("MY_KEY");
    std::fs::write(&key_file, "  file-secret-value  \n").unwrap();
    let result = resolve_key("MY_KEY", dir.path()).unwrap();
    assert_eq!(result, "file-secret-value");
}

// ---------------------------------------------------------------------------
// Transient failures only cool a key down after a run of them
// ---------------------------------------------------------------------------

#[test]
fn test_single_transient_failure_does_not_cool_down() {
    let rl = RateLimitState::default(); // threshold 3
    for et in [ErrorType::Timeout, ErrorType::Error] {
        assert!(!rl.report_error("staan", et));
        assert!(!rl.is_limited("staan"));
    }
    assert!(rl.report_error("staan", ErrorType::Error)); // 3rd failure in a row
    assert!(rl.is_limited("staan"));
}

#[test]
fn test_success_resets_transient_run() {
    let rl = RateLimitState::default();
    rl.report_error("staan", ErrorType::Error);
    rl.report_error("staan", ErrorType::Error);
    rl.report_success("staan");
    assert!(!rl.report_error("staan", ErrorType::Error));
    assert!(!rl.report_error("staan", ErrorType::Error));
    assert!(!rl.is_limited("staan"));
}

#[test]
fn test_explicit_signals_still_cool_down_at_once() {
    let rl = RateLimitState::default();
    assert!(rl.report_error("k1", ErrorType::Rpm));
    assert!(rl.is_limited("k1"));
    assert!(rl.report_error("k2", ErrorType::Auth));
    assert!(rl.is_limited("k2"));
}

#[test]
fn test_threshold_one_keeps_old_behaviour() {
    let rl = RateLimitState::with_transient_threshold(1);
    assert!(rl.report_error("k", ErrorType::Timeout));
    assert!(rl.is_limited("k"));
}

#[test]
fn test_budget_exhausted_only_with_configured_limit() {
    let ut = UsageTracker::default();
    assert!(!ut.budget_exhausted("exa", None, None, None));
    ut.reserve("exa");
    ut.reserve("exa");
    assert!(!ut.budget_exhausted("exa", None, None, Some(3)));
    ut.reserve("exa");
    assert!(ut.budget_exhausted("exa", None, None, Some(3))); // daily cap reached
    assert!(ut.budget_exhausted("exa", Some(2.0), None, None)); // 3 this second > 2 rps
}

#[test]
fn test_selector_skips_key_whose_daily_cap_is_used() {
    let usage = UsageTracker::default();
    let sel = Selector::new(
        RateLimitState::default(),
        usage.clone(),
        ProfileMatcher::new(vec![]),
    );
    let mut exa = make_candidate("exa", "exa-key", 0, true);
    exa.api_key.rpd_limit = Some(1);
    let pool = vec![exa];
    let req = SelectRequest::default();
    assert!(sel.select(&pool, &req, &[], false).candidate.is_some());
    usage.reserve("exa-key");
    let out = sel.select(&pool, &req, &[], false);
    assert!(out.candidate.is_none());
    assert_eq!(out.decisions[0].reason.as_deref(), Some("budget_exhausted"));
}

#[test]
fn pacing_bypasses_short_windows_but_keeps_daily_caps_and_cooldowns() {
    let sel = make_selector();
    let mut candidate = make_candidate("staan", "paced-key", 1, true);
    candidate.api_key.max_queue_ms = Some(3000);
    candidate.api_key.rps_limit = Some(1.0);
    candidate.api_key.rpm_limit = Some(1);
    sel.usage.reserve("paced-key");
    sel.usage.complete("paced-key");
    let request = SelectRequest {
        allow_pacing: true,
        ..Default::default()
    };
    assert!(sel
        .select(&[candidate.clone()], &SelectRequest::default(), &[], false)
        .candidate
        .is_none());
    assert!(sel
        .select(&[candidate.clone()], &request, &[], false)
        .candidate
        .is_some());
    candidate.api_key.rpd_limit = Some(1);
    let outcome = sel.select(&[candidate.clone()], &request, &[], false);
    assert!(outcome.candidate.is_none());
    assert_eq!(
        outcome.decisions[0].reason.as_deref(),
        Some("budget_exhausted")
    );
    candidate.api_key.rpd_limit = None;
    sel.rate_limit.report_error("paced-key", ErrorType::Rpm);
    let outcome = sel.select(&[candidate], &request, &[], false);
    assert!(outcome.candidate.is_none());
    assert_eq!(outcome.decisions[0].reason.as_deref(), Some("rpm_cooldown"));
}
