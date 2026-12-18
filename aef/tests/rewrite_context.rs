//! AEF rewrite context contract: physical metadata/observability plus optional
//! AEF semantic/search/query-governance/scope/access extensions.

use dendro_ir::channel::Dialect;
use dendro_ir::meta::{InMemoryMetadataCatalog, ObjectName};
use dendro_ir::observe::{
    InMemoryObservability, ObservabilityCapabilities, ObservabilityProvider, RelationObservation,
};
use dendro_aef::RewriteContext;

#[test]
fn rewrite_context_bridges_physical_observability_and_aef_extensions() {
    let mut obs = InMemoryObservability::new().with_capabilities(ObservabilityCapabilities {
        runtime_relation_stats: true,
        ..Default::default()
    });
    let relation = ObjectName::qualified("public", "orders");
    obs.record_relation(RelationObservation {
        relation: relation.clone(),
        estimated_rows: Some(100),
        live_rows: Some(200),
        ..Default::default()
    });
    let meta = InMemoryMetadataCatalog::new(Dialect::Pg);
    let ctx = RewriteContext::with_observability(&meta, &obs);
    assert!(ctx.capabilities().runtime_relation_stats);
    assert!(ctx.stats_stale(&relation, 200, 0.1));
    let plain = RewriteContext::new(&meta);
    assert_eq!(plain.capabilities(), ObservabilityCapabilities::default());
    assert!(!plain.stats_stale(&relation, 200, 0.1));
    let provider: &dyn ObservabilityProvider = &obs;
    assert!(provider.relation(&relation).is_some());
}
