//! Full-text search contracts: declared semantic search indexes, per-dialect
//! native capability matrix, and the provider abstraction used by native SQL
//! lowering or external search backends.

use std::collections::{BTreeMap, BTreeSet};

use dendro_ir::channel::Dialect;
use dendro_ir::crypto::sha256;
use dendro_ir::meta::{MetaError, MetaResult};
use serde::{Deserialize, Serialize};

/// Search execution lane chosen by a declared [`SearchIndexDef`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchLane {
    /// Database-native full-text operators rendered by `dendro-parse` emitters.
    DbNative,
    /// External search provider (for example Elasticsearch/in-memory reference).
    External,
}

impl Default for SearchLane {
    fn default() -> Self {
        Self::DbNative
    }
}

impl SearchLane {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DbNative => "db_native",
            Self::External => "external",
        }
    }
}

/// Per-dialect full-text capability row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SearchCapability {
    pub dialect: Dialect,
    pub native_fulltext: bool,
    pub external_provider: bool,
}

/// Capability matrix for full-text search lanes.  Native SQL lowering is
/// supported only where the emitter has a canonical full-text form; external
/// providers are available on every dialect.
pub fn search_capability_matrix() -> Vec<SearchCapability> {
    vec![
        SearchCapability {
            dialect: Dialect::Pg,
            native_fulltext: true,
            external_provider: true,
        },
        SearchCapability {
            dialect: Dialect::Mysql,
            native_fulltext: true,
            external_provider: true,
        },
        SearchCapability {
            dialect: Dialect::Sqlite,
            native_fulltext: false,
            external_provider: true,
        },
        SearchCapability {
            dialect: Dialect::Duckdb,
            native_fulltext: false,
            external_provider: true,
        },
    ]
}

pub fn search_capability_for_dialect(dialect: Dialect) -> SearchCapability {
    search_capability_matrix()
        .into_iter()
        .find(|capability| capability.dialect == dialect)
        .unwrap_or(SearchCapability {
            dialect,
            native_fulltext: false,
            external_provider: false,
        })
}

/// Resolution of a requested search lane against dialect capabilities and
/// provider availability; unsupported combinations fail closed.
pub fn resolve_search_lane(
    dialect: Dialect,
    requested: Option<SearchLane>,
    external_provider_available: bool,
) -> MetaResult<SearchLane> {
    let capability = search_capability_for_dialect(dialect);
    let lane = requested.unwrap_or_else(|| {
        if capability.native_fulltext {
            SearchLane::DbNative
        } else {
            SearchLane::External
        }
    });
    match lane {
        SearchLane::DbNative if !capability.native_fulltext => Err(MetaError::new(format!(
            "native full-text search is not supported for dialect {}; use an external SearchProvider",
            dialect.name()
        ))),
        SearchLane::External if !capability.external_provider => Err(MetaError::new(format!(
            "external search providers are not available for dialect {}",
            dialect.name()
        ))),
        SearchLane::External if !external_provider_available => Err(MetaError::new(format!(
            "search lane external for dialect {} requires an injected SearchProvider",
            dialect.name()
        ))),
        _ => Ok(lane),
    }
}

fn default_search_language() -> String {
    "simple".to_string()
}

/// Declared semantic search index over an Entity or View.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchIndexDef {
    pub id: String,
    /// `entity:<id>` or `view:<id>`.
    pub target: String,
    /// Canonical searchable field paths/ids on the target.
    #[serde(default)]
    pub fields: Vec<String>,
    #[serde(default)]
    pub lane: SearchLane,
    /// External provider name required for `lane: external`.
    #[serde(default)]
    pub provider: Option<String>,
    /// Full-text language/configuration token (for example `simple`).
    #[serde(default = "default_search_language")]
    pub language: String,
    #[serde(default)]
    pub provenance: Vec<String>,
}

/// Structured search request passed to an external provider or native planner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchRequest {
    pub index_id: String,
    pub target: String,
    pub query: String,
    #[serde(default)]
    pub fields: Vec<String>,
    #[serde(default = "default_search_language")]
    pub language: String,
    #[serde(default)]
    pub limit: Option<u64>,
    #[serde(default)]
    pub offset: u64,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub tenant: Option<String>,
    #[serde(default)]
    pub deployment: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
}

/// One ranked search hit; only the record key and relevance score cross the
/// provider boundary so current semantic policies/tenant filters are always
/// applied by the caller's semantic query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub record_key: String,
    #[serde(default)]
    pub score: f64,
}

/// Search provider response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResponse {
    #[serde(default)]
    pub hits: Vec<SearchHit>,
    #[serde(default)]
    pub total: Option<u64>,
    pub provider: String,
}

/// Capabilities advertised by an injected external search provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchProviderCapabilities {
    pub name: String,
    pub supports_tenant_isolation: bool,
    pub supports_deployment_isolation: bool,
    pub supports_ranking: bool,
    pub supports_limit_offset: bool,
}

/// External/full-text provider contract.
pub trait SearchProvider: Send + Sync {
    fn provider_name(&self) -> &str;

    fn capabilities(&self) -> SearchProviderCapabilities {
        SearchProviderCapabilities {
            name: self.provider_name().to_string(),
            supports_tenant_isolation: true,
            supports_deployment_isolation: true,
            supports_ranking: true,
            supports_limit_offset: true,
        }
    }

    fn search(&self, request: &SearchRequest) -> MetaResult<SearchResponse>;
}

/// One document supplied to an external search index during explicit sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchSyncDocument {
    pub record_key: String,
    #[serde(default)]
    pub fields: BTreeMap<String, String>,
    #[serde(default)]
    pub tenant: Option<String>,
    #[serde(default)]
    pub deployment: Option<String>,
}

/// Explicit search-index synchronization batch: upserts and deletes keyed by
/// stable record keys and a caller-visible idempotency batch id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchSyncBatch {
    pub index_id: String,
    pub batch_id: String,
    #[serde(default)]
    pub documents: Vec<SearchSyncDocument>,
    #[serde(default)]
    pub deleted_keys: Vec<String>,
}

impl SearchSyncBatch {
    pub fn validate(&self) -> MetaResult<()> {
        if self.index_id.trim().is_empty() {
            return Err(MetaError::new("search sync batch index_id must be non-empty"));
        }
        if self.batch_id.trim().is_empty() {
            return Err(MetaError::new("search sync batch batch_id must be non-empty"));
        }
        if self.documents.is_empty() && self.deleted_keys.is_empty() {
            return Err(MetaError::new(
                "search sync batch must contain at least one document or delete",
            ));
        }
        let mut keys = BTreeSet::new();
        for document in &self.documents {
            if document.record_key.trim().is_empty() {
                return Err(MetaError::new(
                    "search sync document record_key must be non-empty",
                ));
            }
            if !keys.insert(document.record_key.clone()) {
                return Err(MetaError::new(format!(
                    "search sync batch repeats record key `{}`",
                    document.record_key
                )));
            }
            if document.tenant.as_deref().is_some_and(|value| value.trim().is_empty()) {
                return Err(MetaError::new(
                    "search sync document tenant must be non-empty when present",
                ));
            }
            if document
                .deployment
                .as_deref()
                .is_some_and(|value| value.trim().is_empty())
            {
                return Err(MetaError::new(
                    "search sync document deployment must be non-empty when present",
                ));
            }
        }
        for key in &self.deleted_keys {
            if key.trim().is_empty() {
                return Err(MetaError::new(
                    "search sync deleted key must be non-empty",
                ));
            }
            if !keys.insert(key.clone()) {
                return Err(MetaError::new(format!(
                    "search sync batch repeats record key `{key}` across documents/deletes"
                )));
            }
        }
        Ok(())
    }
}

/// Canonical SHA-256 hash binding a sync batch to its index, batch id,
/// documents and deletes (dry-run plans and idempotent replay).
pub fn search_sync_batch_hash(batch: &SearchSyncBatch) -> String {
    let json = serde_json::to_vec(batch).unwrap_or_default();
    sha256(&json)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchSyncReceipt {
    pub index_id: String,
    pub provider: String,
    pub batch_id: String,
    pub plan_hash: String,
    #[serde(default)]
    pub indexed: u64,
    #[serde(default)]
    pub deleted: u64,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub replayed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchIndexEnsureReceipt {
    pub index_id: String,
    pub provider: String,
    pub created: bool,
    pub existing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchIndexHealth {
    pub index_id: String,
    pub provider: String,
    pub reachable: bool,
    pub status: String,
    #[serde(default)]
    pub document_count: Option<u64>,
}
