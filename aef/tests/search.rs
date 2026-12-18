//! Full-text search IR contracts: capability matrix, lane resolution,
//! search index declarations, provider boundary and snapshot lookups.

use dendro_ir::caps::{lookup_target, Support};
use dendro_aef::search::{
    resolve_search_lane, search_capability_for_dialect, search_capability_matrix,
    search_sync_batch_hash, SearchHit, SearchIndexDef, SearchLane, SearchProvider,
    SearchProviderCapabilities, SearchRequest, SearchResponse, SearchSyncBatch,
    SearchSyncDocument,
};
use dendro_aef::semantic::SemanticCatalogSnapshot;
use dendro_ir::{AttrKind, Constraint, Dialect};
use std::collections::BTreeMap;
use std::sync::Arc;

struct StubProvider;

impl SearchProvider for StubProvider {
    fn provider_name(&self) -> &str {
        "stub"
    }

    fn search(&self, _request: &SearchRequest) -> dendro_ir::meta::MetaResult<SearchResponse> {
        Ok(SearchResponse {
            hits: vec![SearchHit {
                record_key: "1".to_string(),
                score: 0.5,
            }],
            total: Some(1),
            provider: self.provider_name().to_string(),
        })
    }
}

#[test]
fn capability_matrix_is_explicit_for_every_dialect() {
    let matrix = search_capability_matrix();
    assert_eq!(matrix.len(), 4);
    for capability in &matrix {
        assert!(capability.external_provider);
    }
    assert!(search_capability_for_dialect(Dialect::Pg).native_fulltext);
    assert!(search_capability_for_dialect(Dialect::Mysql).native_fulltext);
    assert!(!search_capability_for_dialect(Dialect::Sqlite).native_fulltext);
    assert!(!search_capability_for_dialect(Dialect::Duckdb).native_fulltext);
}

#[test]
fn lane_resolution_fails_closed_for_unsupported_native_or_missing_provider() {
    assert_eq!(
        resolve_search_lane(Dialect::Pg, None, false).unwrap(),
        SearchLane::DbNative
    );
    assert_eq!(
        resolve_search_lane(Dialect::Sqlite, None, true).unwrap(),
        SearchLane::External
    );
    let error = resolve_search_lane(Dialect::Sqlite, Some(SearchLane::DbNative), true)
        .expect_err("sqlite has no native full-text lane");
    assert!(error.to_string().contains("external SearchProvider"), "{error}");
    let error = resolve_search_lane(Dialect::Pg, Some(SearchLane::External), false)
        .expect_err("external lane requires a provider");
    assert!(error.to_string().contains("requires an injected SearchProvider"), "{error}");
    assert_eq!(
        resolve_search_lane(Dialect::Duckdb, Some(SearchLane::External), true).unwrap(),
        SearchLane::External
    );
}

#[test]
fn search_index_serde_defaults_and_snapshot_lookup() {
    let index: SearchIndexDef = serde_json::from_value(serde_json::json!({
        "id": "orders_search",
        "target": "view:orders_view",
        "fields": ["order_no"]
    }))
    .expect("deserialize");
    assert_eq!(index.lane, SearchLane::DbNative);
    assert_eq!(index.language, "simple");
    assert_eq!(index.provider, None);
    assert_eq!(serde_json::to_value(SearchLane::External).unwrap(), "external");

    let mut snapshot = SemanticCatalogSnapshot::default();
    snapshot.search_indexes.insert(index.id.clone(), index);
    assert_eq!(
        snapshot.search_index("search_index:orders_search").unwrap().target,
        "view:orders_view"
    );
    assert_eq!(
        snapshot.search_index("orders_search").unwrap().id,
        "orders_search"
    );
    assert_eq!(
        snapshot
            .search_indexes_for_target("VIEW:ORDERS_VIEW")
            .iter()
            .map(|index| index.id.as_str())
            .collect::<Vec<_>>(),
        vec!["orders_search"]
    );
    assert!(snapshot.search_indexes_for_target("entity:orders").is_empty());
}

#[test]
fn provider_trait_returns_only_keys_and_scores() {
    let provider: Arc<dyn SearchProvider> = Arc::new(StubProvider);
    assert_eq!(provider.provider_name(), "stub");
    let capabilities: SearchProviderCapabilities = provider.capabilities();
    assert_eq!(capabilities.name, "stub");
    assert!(capabilities.supports_tenant_isolation);
    let request = SearchRequest {
        index_id: "orders_search".to_string(),
        target: "entity:orders".to_string(),
        query: "urgent".to_string(),
        fields: vec!["note".to_string()],
        language: "simple".to_string(),
        limit: Some(10),
        offset: 0,
        roles: vec!["clerk".to_string()],
        tenant: Some("t1".to_string()),
        deployment: Some("prod".to_string()),
        provider: Some("stub".to_string()),
    };
    let response = provider.search(&request).expect("stub search");
    assert_eq!(response.provider, "stub");
    assert_eq!(response.hits.len(), 1);
    assert_eq!(response.hits[0].record_key, "1");
    assert_eq!(response.hits[0].score, 0.5);
}

#[test]
fn std_search_op_and_capabilities_are_registered() {
    let op = dendro_ir::lookup_op("std.search").expect("std.search registered");
    assert_eq!(op.operands[0].name, "fields");
    assert!(op.operands[0].variadic);
    assert_eq!(op.operands[0].constraint, Constraint::Scalar);
    assert_eq!(op.results[0].constraint, Constraint::Bool);
    assert_eq!(op.attrs[0].name, "query");
    assert_eq!(op.attrs[0].kind, AttrKind::Atom("str"));
    assert_eq!(op.attrs[1].name, "language");
    assert_eq!(lookup_target("pg-16").unwrap().capability("std.search"), Some(Support::Native));
    assert_eq!(lookup_target("mysql-8.0").unwrap().capability("std.search"), Some(Support::Native));
    assert_eq!(lookup_target("sqlite-3.50").unwrap().capability("std.search"), Some(Support::Unsupported));
    assert_eq!(lookup_target("duckdb-2.0.1").unwrap().capability("std.search"), Some(Support::Unsupported));
}


#[test]
fn search_sync_batch_validation_and_canonical_hash() {
    let batch = SearchSyncBatch {
        index_id: "orders_search".to_string(),
        batch_id: "batch-1".to_string(),
        documents: vec![SearchSyncDocument {
            record_key: "1".to_string(),
            fields: BTreeMap::from([("note".to_string(), "urgent".to_string())]),
            tenant: Some("t1".to_string()),
            deployment: None,
        }],
        deleted_keys: vec!["2".to_string()],
    };
    batch.validate().expect("valid batch");
    let hash = search_sync_batch_hash(&batch);
    assert_eq!(hash.len(), 64);
    assert_eq!(hash, search_sync_batch_hash(&batch));
    let mut changed = batch.clone();
    changed.documents[0].fields.insert("note".to_string(), "other".to_string());
    assert_ne!(hash, search_sync_batch_hash(&changed));

    let mut duplicate = batch.clone();
    duplicate.deleted_keys.push("1".to_string());
    assert!(duplicate.validate().unwrap_err().to_string().contains("repeats record key"));
    let mut empty = batch.clone();
    empty.documents.clear();
    empty.deleted_keys.clear();
    assert!(empty.validate().unwrap_err().to_string().contains("at least one"));
    let mut missing_batch = batch.clone();
    missing_batch.batch_id.clear();
    assert!(missing_batch.validate().is_err());
    let mut missing_key = batch.clone();
    missing_key.documents[0].record_key.clear();
    assert!(missing_key.validate().is_err());
}
