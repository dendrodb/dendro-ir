//! ObservabilityProvider contract: runtime observations for rewrite passes.

use std::collections::BTreeMap;

use dendro_ir::channel::Dialect;
use dendro_ir::feedback::FeedbackKey;
use dendro_ir::meta::{InMemoryMetadataCatalog, ObjectName};
use dendro_ir::observe::{
    ExecutionProfile, IndexObservation, InMemoryObservability, ObservabilityCapabilities,
    ObservabilityProvider, OperatorStats, QueryObservation, RelationObservation, RewriteContext,
};

struct EmptyObservability;
impl ObservabilityProvider for EmptyObservability {
    fn epoch(&self) -> u64 {
        3
    }
}

#[test]
fn empty_provider_defaults_are_conservative() {
    let obs = EmptyObservability;
    assert_eq!(obs.epoch(), 3);
    assert_eq!(obs.capabilities(), ObservabilityCapabilities::default());
    assert!(obs.settings().is_empty());
    let name = ObjectName::simple("t");
    assert!(obs.query_observation(1).is_none());
    assert!(obs.query_observation_by_fingerprint("q").is_none());
    assert!(obs.latest_profile(1).is_none());
    assert!(obs.feedback(&FeedbackKey::new(1, 0)).is_none());
    assert!(obs.relation(&name).is_none());
    assert!(obs.index(&name, "idx").is_none());
    assert!(!obs.stats_stale(&name, 1000, 0.1));
}

#[test]
fn in_memory_provider_exposes_runtime_observations_to_rewrite() {
    let mut obs = InMemoryObservability::new().with_capabilities(ObservabilityCapabilities {
        server_version: Some("17.8".into()),
        execution_profiles: true,
        query_feedback: true,
        runtime_relation_stats: true,
        runtime_index_stats: true,
        explain_estimates: true,
        explain_analyze: true,
        server_settings: true,
        ..Default::default()
    });
    obs.set_setting("pg.search_path", "public");
    let relation = ObjectName::qualified("public", "orders");
    obs.record_relation(RelationObservation {
        relation: relation.clone(),
        estimated_rows: Some(100),
        live_rows: Some(200),
        sequential_scans: Some(5),
        index_scans: Some(10),
        ..Default::default()
    });
    obs.record_index(IndexObservation {
        relation: relation.clone(),
        index: "orders_pkey".into(),
        scans: Some(4),
        tuples_read: Some(40),
        ..Default::default()
    });
    let profile = ExecutionProfile {
        operators: vec![OperatorStats {
            fragment: 0,
            operator: 1,
            rows: 400,
            elapsed_us: 50,
            bytes: 1024,
        }],
        plan_hash: Some(7),
        trace_id: Some("trace-1".into()),
    };
    obs.record_profile(profile.clone());
    obs.record_query(QueryObservation {
        query_fingerprint: Some("fp-orders".into()),
        plan_hash: Some(7),
        estimated_rows: Some(100.0),
        actual_rows: Some(400),
        estimated_cost: Some(25.0),
        actual_elapsed_us: Some(50),
        profile: Some(profile.clone()),
        observed_at: Some("2026-12-17T00:00:00Z".into()),
        ..Default::default()
    });
    let key = FeedbackKey::new(7, 1);
    obs.record_feedback(key, 100.0, 400.0, 1.0);

    let provider: &dyn ObservabilityProvider = &obs;
    assert_eq!(provider.epoch(), obs.epoch());
    assert!(provider.capabilities().query_feedback);
    assert_eq!(
        provider
            .settings()
            .get("pg.search_path")
            .map(String::as_str),
        Some("public")
    );
    let query = provider.query_observation(7).unwrap();
    assert_eq!(query.actual_rows, Some(400));
    assert_eq!(query.query_fingerprint.as_deref(), Some("fp-orders"));
    assert_eq!(
        provider
            .query_observation_by_fingerprint("fp-orders")
            .unwrap()
            .plan_hash,
        Some(7)
    );
    assert_eq!(provider.latest_profile(7).unwrap(), profile);
    let feedback = provider.feedback(&key).unwrap();
    assert_eq!(feedback.ratio, 4.0);
    assert_eq!(feedback.samples, 1);
    assert!(feedback.should_reopt(0.5, 1));
    assert_eq!(
        provider.relation(&relation).unwrap().live_rows,
        Some(200)
    );
    assert_eq!(
        provider.index(&relation, "ORDERS_PKEY").unwrap().scans,
        Some(4)
    );
    assert!(provider.stats_stale(&relation, 200, 0.1));

    let meta = InMemoryMetadataCatalog::new(Dialect::Pg);
    let ctx = RewriteContext::with_observability(&meta, &obs);
    assert!(ctx.capabilities().execution_profiles);
    assert!(ctx.stats_stale(&relation, 200, 0.1));
    let plain = RewriteContext::new(&meta);
    assert_eq!(plain.capabilities(), ObservabilityCapabilities::default());
    assert!(!plain.stats_stale(&relation, 200, 0.1));

    let settings: BTreeMap<String, String> = provider.settings();
    assert_eq!(settings.len(), 1);

    // Settings/feedback are snapshot-versioned for plan-cache invalidation.
    let before = obs.epoch();
    obs.bump_epoch();
    assert!(obs.epoch() > before);

    // FeedbackStore export stays aligned with the provider view.
    let all = obs.feedback_store().observations();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0], feedback);
}
