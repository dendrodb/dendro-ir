//! Execution observability contract (H6): per-operator stats for EXPLAIN
//! ANALYZE-style profiles, plus the [`ObservabilityProvider`] interface used
//! by SQL rewriting/adaptation to read runtime observations without coupling
//! to a specific database or wire protocol.

use std::collections::BTreeMap;

use crate::feedback::{FeedbackKey, FeedbackObservation, FeedbackStore, StatsFreshness};
use crate::meta::{MetaProvider, ObjectName};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OperatorStats {
    pub fragment: u32,
    pub operator: u32,
    pub rows: u64,
    pub elapsed_us: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecutionProfile {
    pub operators: Vec<OperatorStats>,
    /// Plan hash the profile belongs to (from `PlanKey`).
    pub plan_hash: Option<u64>,
    /// Correlation id shared with logs/traces.
    pub trace_id: Option<String>,
}

impl ExecutionProfile {
    pub fn push(&mut self, stats: OperatorStats) {
        self.operators.push(stats);
    }

    pub fn total_rows(&self) -> u64 {
        self.operators.iter().map(|stats| stats.rows).sum()
    }

    pub fn total_elapsed_us(&self) -> u64 {
        self.operators.iter().map(|stats| stats.elapsed_us).sum()
    }

    /// Bridge a VM run into one profile row per operator.  Rows are attributed
    /// to the run as a whole; per-operator timing comes from the VM counter, so
    /// EXPLAIN ANALYZE reflects real execution rather than a placeholder.
    pub fn from_vm_stats(stats: &crate::vm::VmStats) -> Self {
        let operators = if stats.operator_elapsed_us.is_empty() {
            vec![OperatorStats {
                fragment: 0,
                operator: 0,
                rows: stats.rows as u64,
                elapsed_us: stats.elapsed_us,
                bytes: 0,
            }]
        } else {
            let last = stats.operator_elapsed_us.len().saturating_sub(1);
            stats
                .operator_elapsed_us
                .iter()
                .enumerate()
                .map(|(index, (operator, elapsed_us))| OperatorStats {
                    fragment: 0,
                    operator: *operator,
                    // The VM counts rows for the run, not per operator; attach
                    // the total to the last (sink-adjacent) operator so the
                    // profile still sums to the real row count.
                    rows: if index == last { stats.rows as u64 } else { 0 },
                    elapsed_us: *elapsed_us,
                    bytes: 0,
                })
                .collect()
        };
        Self {
            operators,
            plan_hash: None,
            trace_id: None,
        }
    }

    /// Export a finished profile to the telemetry contract: one metric per
    /// operator and a span tree rooted at the execution.
    pub fn export(
        &self,
        metrics: &mut crate::telemetry::Metrics,
        trace: &mut crate::telemetry::Trace,
    ) {
        use crate::telemetry::{MetricKind, Span};

        metrics.record(
            "rows",
            MetricKind::Counter,
            self.total_rows() as f64,
            Vec::<(String, String)>::new(),
        );
        metrics.record(
            "elapsed_us",
            MetricKind::Gauge,
            self.total_elapsed_us() as f64,
            Vec::<(String, String)>::new(),
        );
        for stats in &self.operators {
            let labels = [
                ("operator", stats.operator.to_string()),
                ("fragment", stats.fragment.to_string()),
            ];
            metrics.record(
                "operator_elapsed_us",
                MetricKind::Histogram,
                stats.elapsed_us as f64,
                labels.clone(),
            );
            metrics.record(
                "operator_rows",
                MetricKind::Counter,
                stats.rows as f64,
                labels,
            );
        }
        if let Some(trace_id) = &self.trace_id {
            trace.push(Span {
                trace_id: trace_id.clone(),
                span_id: 0,
                parent: None,
                name: "execution".to_string(),
                elapsed_us: self.total_elapsed_us(),
            });
            for stats in &self.operators {
                trace.push(Span {
                    trace_id: trace_id.clone(),
                    span_id: stats.operator as u64 + 1,
                    parent: Some(0),
                    name: format!("operator-{}", stats.operator),
                    elapsed_us: stats.elapsed_us,
                });
            }
        }
    }

    /// EXPLAIN ANALYZE-style rendering: one line per operator.
    pub fn render(&self) -> String {
        let mut out = String::new();
        if let Some(hash) = self.plan_hash {
            out.push_str(&format!("plan {:016x}\n", hash));
        }
        if let Some(trace) = &self.trace_id {
            out.push_str(&format!("trace {trace}\n"));
        }
        for stats in &self.operators {
            out.push_str(&format!(
                "fragment {} operator {}: rows={} bytes={} elapsed_us={}\n",
                stats.fragment, stats.operator, stats.rows, stats.bytes, stats.elapsed_us
            ));
        }
        out
    }
}

// ---------------------------------------------------------------------------
// ObservabilityProvider: runtime observations consumed by SQL rewrite
// ---------------------------------------------------------------------------

/// Which runtime-observation families a provider can actually supply.
/// `false` means "not observable on this backend", not "currently empty".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObservabilityCapabilities {
    pub server_version: Option<String>,
    pub execution_profiles: bool,
    pub query_feedback: bool,
    pub runtime_relation_stats: bool,
    pub runtime_index_stats: bool,
    pub explain_estimates: bool,
    pub explain_analyze: bool,
    pub server_settings: bool,
    pub sessions_activity: bool,
    pub locks: bool,
    pub server_status: bool,
    pub statement_stats: bool,
}

/// Per-relation runtime observations (stats counters, not catalog definitions).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RelationObservation {
    pub relation: ObjectName,
    pub estimated_rows: Option<u64>,
    pub live_rows: Option<u64>,
    pub dead_rows: Option<u64>,
    pub inserts: Option<u64>,
    pub updates: Option<u64>,
    pub deletes: Option<u64>,
    pub sequential_scans: Option<u64>,
    pub sequential_tuples_read: Option<u64>,
    pub index_scans: Option<u64>,
    pub index_tuples_fetched: Option<u64>,
    pub hot_updates: Option<u64>,
    pub last_analyzed: Option<String>,
    pub last_autoanalyzed: Option<String>,
    pub last_vacuum: Option<String>,
    pub last_autovacuum: Option<String>,
    pub stats_reset: Option<String>,
    pub stats_freshness: Option<StatsFreshness>,
    /// Open namespaced dialect extension (`pg.*`, `mysql.*`, ...).
    pub extra: BTreeMap<String, String>,
}

/// Per-index runtime usage observations.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IndexObservation {
    pub relation: ObjectName,
    pub index: String,
    pub scans: Option<u64>,
    pub tuples_read: Option<u64>,
    pub tuples_fetched: Option<u64>,
    pub entries: Option<u64>,
    pub size_bytes: Option<u64>,
    pub last_used: Option<String>,
    pub extra: BTreeMap<String, String>,
}

/// Observed execution of one query/plan, including estimates vs actuals and
/// optional EXPLAIN / EXPLAIN ANALYZE profile data.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QueryObservation {
    /// Normalized SQL digest/fingerprint (never the raw SQL text).
    pub query_fingerprint: Option<String>,
    pub plan_hash: Option<u64>,
    pub database: Option<String>,
    pub user: Option<String>,
    pub calls: Option<u64>,
    pub estimated_rows: Option<f64>,
    pub actual_rows: Option<u64>,
    pub total_rows: Option<u64>,
    pub estimated_cost: Option<f64>,
    pub actual_elapsed_us: Option<u64>,
    pub mean_elapsed_us: Option<u64>,
    pub actual_bytes: Option<u64>,
    pub profile: Option<ExecutionProfile>,
    pub feedback: Option<FeedbackObservation>,
    pub observed_at: Option<String>,
    pub extra: BTreeMap<String, String>,
}

/// One live session/backend observation (PG `pg_stat_activity`, MySQL
/// processlist/threads, SQLite/DuckDB session-local context).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionObservation {
    pub session_id: String,
    pub user: Option<String>,
    pub database: Option<String>,
    pub state: Option<String>,
    pub query_fingerprint: Option<String>,
    pub elapsed_ms: Option<f64>,
    pub wait_event: Option<String>,
    pub client_addr: Option<String>,
    pub backend_type: Option<String>,
    pub extra: BTreeMap<String, String>,
}

/// One lock/wait observation (PG `pg_locks`, MySQL `data_locks` etc.).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LockObservation {
    pub lock_type: Option<String>,
    pub database: Option<String>,
    pub relation: Option<ObjectName>,
    pub mode: Option<String>,
    pub granted: Option<bool>,
    pub holder: Option<String>,
    pub waiter: Option<String>,
    pub extra: BTreeMap<String, String>,
}

/// Runtime observability provider consumed by rewrite/adaptive optimizer
/// passes.  Every method has a conservative default (`None`/empty/false) so a
/// backend advertises only what it can actually observe.
pub trait ObservabilityProvider: Send + Sync {
    /// Observation snapshot epoch; rewrite decisions must see one snapshot.
    fn epoch(&self) -> u64;

    fn capabilities(&self) -> ObservabilityCapabilities {
        ObservabilityCapabilities::default()
    }

    /// Server/session settings relevant to rewrite legality/emission.
    /// Dialect-specific setting keys are namespace-prefixed (`pg.search_path`,
    /// `mysql.sql_mode`, ...).
    fn settings(&self) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    /// Latest observation for a plan hash.
    fn query_observation(&self, plan_hash: u64) -> Option<QueryObservation> {
        let _ = plan_hash;
        None
    }

    /// Latest observation for a normalized query fingerprint.
    fn query_observation_by_fingerprint(&self, fingerprint: &str) -> Option<QueryObservation> {
        let _ = fingerprint;
        None
    }

    /// Latest EXPLAIN ANALYZE-style execution profile for a plan hash.
    fn latest_profile(&self, plan_hash: u64) -> Option<ExecutionProfile> {
        self.query_observation(plan_hash).and_then(|obs| obs.profile)
    }

    /// Latest cardinality feedback sample for a plan/operator key.
    fn feedback(&self, key: &FeedbackKey) -> Option<FeedbackObservation> {
        self.query_observation(key.plan_hash)
            .and_then(|obs| obs.feedback)
    }

    fn relation(&self, name: &ObjectName) -> Option<RelationObservation> {
        let _ = name;
        None
    }

    fn index(&self, relation: &ObjectName, index: &str) -> Option<IndexObservation> {
        let _ = (relation, index);
        None
    }

    fn relations(&self) -> Vec<RelationObservation> {
        Vec::new()
    }

    fn indexes(&self) -> Vec<IndexObservation> {
        Vec::new()
    }

    fn query_observations(&self) -> Vec<QueryObservation> {
        Vec::new()
    }

    fn sessions(&self) -> Vec<SessionObservation> {
        Vec::new()
    }

    fn locks(&self) -> Vec<LockObservation> {
        Vec::new()
    }

    /// Namespaced server status/counter snapshot (`pg.*`, `mysql.*`, ...).
    fn server_status(&self) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    /// Whether stored/observed catalog statistics for `name` are stale given
    /// a current row count and relative threshold.
    fn stats_stale(&self, name: &ObjectName, current_rows: u64, threshold: f64) -> bool {
        if let Some(obs) = self.relation(name) {
            if let Some(estimated) = obs.estimated_rows {
                return StatsFreshness::new(estimated, current_rows, threshold).stale();
            }
            if let Some(freshness) = obs.stats_freshness {
                return freshness.stale();
            }
        }
        false
    }
}

/// In-memory reference implementation used by tests, embedded runtimes and
/// rewrite callers that assemble observations from elsewhere.
#[derive(Clone, Debug, Default)]
pub struct InMemoryObservability {
    epoch: u64,
    capabilities: ObservabilityCapabilities,
    settings: BTreeMap<String, String>,
    server_status: BTreeMap<String, String>,
    relations: BTreeMap<String, RelationObservation>,
    indexes: BTreeMap<String, IndexObservation>,
    queries: BTreeMap<u64, QueryObservation>,
    fingerprints: BTreeMap<String, QueryObservation>,
    query_list: Vec<QueryObservation>,
    profiles: BTreeMap<u64, ExecutionProfile>,
    feedback: FeedbackStore,
    sessions: Vec<SessionObservation>,
    locks: Vec<LockObservation>,
}

impl InMemoryObservability {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capabilities(mut self, capabilities: ObservabilityCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    pub fn bump_epoch(&mut self) -> u64 {
        self.epoch = self.epoch.saturating_add(1);
        self.epoch
    }

    pub fn set_capabilities(&mut self, capabilities: ObservabilityCapabilities) {
        self.capabilities = capabilities;
        self.bump_epoch();
    }

    pub fn set_setting(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let key = key.into();
        let key = if key.contains('.') {
            key
        } else {
            format!("default.{key}")
        };
        self.settings.insert(key, value.into());
        self.bump_epoch();
    }

    pub fn set_server_status(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let key = key.into();
        let key = if key.contains('.') {
            key
        } else {
            format!("default.{key}")
        };
        self.server_status.insert(key, value.into());
        self.bump_epoch();
    }

    pub fn record_session(&mut self, observation: SessionObservation) {
        self.sessions.push(observation);
        self.bump_epoch();
    }

    pub fn record_lock(&mut self, observation: LockObservation) {
        self.locks.push(observation);
        self.bump_epoch();
    }

    pub fn clear_sessions_and_locks(&mut self) {
        self.sessions.clear();
        self.locks.clear();
        self.bump_epoch();
    }

    pub fn record_relation(&mut self, observation: RelationObservation) {
        let key = observation.relation.fold_key(true);
        self.relations.insert(key, observation);
        self.bump_epoch();
    }

    pub fn record_index(&mut self, observation: IndexObservation) {
        let key = index_key(&observation.relation, &observation.index);
        self.indexes.insert(key, observation);
        self.bump_epoch();
    }

    pub fn record_query(&mut self, observation: QueryObservation) {
        if let Some(hash) = observation.plan_hash {
            if let Some(profile) = &observation.profile {
                self.profiles.insert(hash, profile.clone());
            }
            self.queries.insert(hash, observation.clone());
        }
        if let Some(fingerprint) = &observation.query_fingerprint {
            self.fingerprints.insert(fingerprint.clone(), observation.clone());
        }
        self.query_list.push(observation);
        self.bump_epoch();
    }

    pub fn record_profile(&mut self, profile: ExecutionProfile) {
        if let Some(hash) = profile.plan_hash {
            self.profiles.insert(hash, profile.clone());
            let entry = self.queries.entry(hash).or_insert_with(|| QueryObservation {
                plan_hash: Some(hash),
                ..Default::default()
            });
            entry.profile = Some(profile);
        }
        self.bump_epoch();
    }

    pub fn record_feedback(
        &mut self,
        key: FeedbackKey,
        estimated_rows: f64,
        actual_rows: f64,
        alpha: f64,
    ) {
        self.feedback
            .record(key, estimated_rows, actual_rows, alpha);
        if let Some(obs) = self.queries.get_mut(&key.plan_hash) {
            obs.feedback = self.feedback.observation(&key);
        }
        self.bump_epoch();
    }

    pub fn feedback_store(&self) -> &FeedbackStore {
        &self.feedback
    }
}

fn index_key(relation: &ObjectName, index: &str) -> String {
    format!("{}|{}", relation.fold_key(true), index.to_ascii_lowercase())
}

impl ObservabilityProvider for InMemoryObservability {
    fn epoch(&self) -> u64 {
        self.epoch
    }

    fn capabilities(&self) -> ObservabilityCapabilities {
        self.capabilities.clone()
    }

    fn settings(&self) -> BTreeMap<String, String> {
        self.settings.clone()
    }

    fn server_status(&self) -> BTreeMap<String, String> {
        self.server_status.clone()
    }

    fn query_observation(&self, plan_hash: u64) -> Option<QueryObservation> {
        self.queries.get(&plan_hash).cloned().or_else(|| {
            self.profiles.get(&plan_hash).map(|profile| QueryObservation {
                plan_hash: Some(plan_hash),
                profile: Some(profile.clone()),
                ..Default::default()
            })
        })
    }

    fn query_observation_by_fingerprint(&self, fingerprint: &str) -> Option<QueryObservation> {
        self.fingerprints.get(fingerprint).cloned()
    }

    fn latest_profile(&self, plan_hash: u64) -> Option<ExecutionProfile> {
        self.profiles.get(&plan_hash).cloned().or_else(|| {
            self.queries
                .get(&plan_hash)
                .and_then(|obs| obs.profile.clone())
        })
    }

    fn feedback(&self, key: &FeedbackKey) -> Option<FeedbackObservation> {
        self.feedback.observation(key).or_else(|| {
            self.queries
                .get(&key.plan_hash)
                .and_then(|obs| obs.feedback)
        })
    }

    fn relation(&self, name: &ObjectName) -> Option<RelationObservation> {
        self.relations.get(&name.fold_key(true)).cloned()
    }

    fn index(&self, relation: &ObjectName, index: &str) -> Option<IndexObservation> {
        self.indexes.get(&index_key(relation, index)).cloned()
    }

    fn relations(&self) -> Vec<RelationObservation> {
        self.relations.values().cloned().collect()
    }

    fn indexes(&self) -> Vec<IndexObservation> {
        self.indexes.values().cloned().collect()
    }

    fn query_observations(&self) -> Vec<QueryObservation> {
        self.query_list.clone()
    }

    fn sessions(&self) -> Vec<SessionObservation> {
        self.sessions.clone()
    }

    fn locks(&self) -> Vec<LockObservation> {
        self.locks.clone()
    }
}

/// Context handed to lowering/rewrite passes: catalog facts plus optional
/// runtime observability and an optional semantic provider.
///
/// Physical metadata is always resolved first through `meta`.  When a table
/// name is not a physical relation and `semantic` is present, lowering may
/// resolve it as a semantic entity/view and expand its physical binding.
/// The semantic provider is intentionally separate from [`MetaProvider`]
/// because semantic metadata can live outside the connected database.
/// Relative row-estimate drift tolerated before observability statistics are
/// treated as stale and forbidden from driving cost-aware rewrites.
pub const DEFAULT_STATS_STALENESS_THRESHOLD: f64 = 0.25;

#[derive(Clone, Copy)]
pub struct RewriteContext<'a> {
    pub meta: &'a dyn MetaProvider,
    pub observability: Option<&'a dyn ObservabilityProvider>,
    pub semantic: Option<&'a dyn crate::semantic::SemanticProvider>,
    /// Optional external full-text search provider used by search-index
    /// lowering when a declared index selects the `external` lane.
    pub search_provider: Option<&'a dyn crate::search::SearchProvider>,
    /// Optional query safety limits (timeout/max_rows/max_bytes/max_page_size).
    pub query_limits: Option<&'a crate::query_governance::QueryLimits>,
    /// Optional cooperative cancellation token for lowering/streaming.
    pub cancel_token: Option<&'a crate::query_governance::QueryCancelToken>,
    /// Optional runtime binding scope (dialect/deployment/tenant) for
    /// selecting scoped semantic bindings.
    pub scope: Option<&'a crate::semantic::SemanticScopeContext>,
    /// Optional runtime caller roles for semantic policy field/row decisions.
    pub access: Option<&'a crate::semantic::SemanticAccessContext>,
    /// Explicit database-native RLS attestation supplied by the runtime /
    /// deployment.  Required for semantic policies using the `native_rls`
    /// lane; never inferred from policy declarations.
    pub native_rls_attestation: Option<&'a crate::semantic::NativeRlsAttestation>,
    /// Relative drift threshold used when evaluating relation statistics
    /// freshness for cost-aware rewrites.
    pub stats_staleness_threshold: f64,
}

impl<'a> RewriteContext<'a> {
    pub fn new(meta: &'a dyn MetaProvider) -> Self {
        Self {
            meta,
            observability: None,
            semantic: None,
            search_provider: None,
            query_limits: None,
            cancel_token: None,
            scope: None,
            access: None,
            native_rls_attestation: None,
            stats_staleness_threshold: DEFAULT_STATS_STALENESS_THRESHOLD,
        }
    }

    pub fn with_observability(
        meta: &'a dyn MetaProvider,
        observability: &'a dyn ObservabilityProvider,
    ) -> Self {
        Self {
            meta,
            observability: Some(observability),
            semantic: None,
            search_provider: None,
            query_limits: None,
            cancel_token: None,
            scope: None,
            access: None,
            native_rls_attestation: None,
            stats_staleness_threshold: DEFAULT_STATS_STALENESS_THRESHOLD,
        }
    }

    pub fn with_semantic(
        meta: &'a dyn MetaProvider,
        semantic: &'a dyn crate::semantic::SemanticProvider,
    ) -> Self {
        Self {
            meta,
            observability: None,
            semantic: Some(semantic),
            search_provider: None,
            query_limits: None,
            cancel_token: None,
            scope: None,
            access: None,
            native_rls_attestation: None,
            stats_staleness_threshold: DEFAULT_STATS_STALENESS_THRESHOLD,
        }
    }

    pub fn with_observability_and_semantic(
        meta: &'a dyn MetaProvider,
        observability: &'a dyn ObservabilityProvider,
        semantic: &'a dyn crate::semantic::SemanticProvider,
    ) -> Self {
        Self {
            meta,
            observability: Some(observability),
            semantic: Some(semantic),
            search_provider: None,
            query_limits: None,
            cancel_token: None,
            scope: None,
            access: None,
            native_rls_attestation: None,
            stats_staleness_threshold: DEFAULT_STATS_STALENESS_THRESHOLD,
        }
    }

    pub fn with_semantic_provider(
        mut self,
        semantic: &'a dyn crate::semantic::SemanticProvider,
    ) -> Self {
        self.semantic = Some(semantic);
        self
    }

    /// Supply an injected external full-text search provider for
    /// `lane: external` search indexes.  No provider means fail-closed.
    pub fn with_search_provider(
        mut self,
        provider: &'a dyn crate::search::SearchProvider,
    ) -> Self {
        self.search_provider = Some(provider);
        self
    }

    /// Supply query safety limits (timeout/max rows/max bytes/page size).
    pub fn with_query_limits(
        mut self,
        limits: &'a crate::query_governance::QueryLimits,
    ) -> Self {
        self.query_limits = Some(limits);
        self
    }

    /// Supply a cooperative cancellation token checked by lowering callers.
    pub fn with_cancel_token(
        mut self,
        token: &'a crate::query_governance::QueryCancelToken,
    ) -> Self {
        self.cancel_token = Some(token);
        self
    }

    pub fn with_scope(
        mut self,
        scope: &'a crate::semantic::SemanticScopeContext,
    ) -> Self {
        self.scope = Some(scope);
        self
    }

    pub fn with_access_context(
        mut self,
        access: &'a crate::semantic::SemanticAccessContext,
    ) -> Self {
        self.access = Some(access);
        self
    }

    /// Supply an explicit database-native RLS attestation for this lowering
    /// context.  Only policies named by the attestation and covered by its
    /// dialect/relation scope may use the `native_rls` lane.
    pub fn with_native_rls_attestation(
        mut self,
        attestation: &'a crate::semantic::NativeRlsAttestation,
    ) -> Self {
        self.native_rls_attestation = Some(attestation);
        self
    }

    pub fn with_stats_staleness_threshold(mut self, threshold: f64) -> Self {
        if threshold.is_finite() && threshold >= 0.0 {
            self.stats_staleness_threshold = threshold;
        }
        self
    }

    pub fn capabilities(&self) -> ObservabilityCapabilities {
        self.observability
            .map(ObservabilityProvider::capabilities)
            .unwrap_or_default()
    }

    pub fn stats_stale(&self, name: &ObjectName, current_rows: u64, threshold: f64) -> bool {
        self.observability
            .is_some_and(|obs| obs.stats_stale(name, current_rows, threshold))
    }
}
