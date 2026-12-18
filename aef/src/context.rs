//! AEF rewrite context: physical metadata/observability plus optional AEF
//! semantic/search/access/scope/query-governance extensions.

use dendro_ir::meta::{MetaProvider, ObjectName};
use dendro_ir::observe::{
    ObservabilityCapabilities, ObservabilityProvider, DEFAULT_STATS_STALENESS_THRESHOLD,
};

/// Context handed to lowering/rewrite passes: catalog facts plus optional
/// runtime observability and an optional semantic provider.
///
/// Physical metadata is always resolved first through `meta`.  When a table
/// name is not a physical relation and `semantic` is present, lowering may
/// resolve it as a semantic entity/view and expand its physical binding.
/// The semantic provider is intentionally separate from [`MetaProvider`]
/// because semantic metadata can live outside the connected database.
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
