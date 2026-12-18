//! Semantic layer contract: entities, aggregates, views, extensions, bindings,
//! policies, logical types and record versioning.
//!
//! This module is the **compiled semantic IR** shared by text-declaration
//! loaders, providers and the SQL frontend.  Declaration text is the
//! authoritative source; these Rust types are the resolved representation.
//! Semantic objects are distinct from the physical catalog in [`dendro_ir::meta`]:
//! an entity is not a `RelationMetadata`, and a binding is the only place that
//! references physical relations.
//!
//! See `aef/docs/DESIGN-semantic-layer.md` for the full contract.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use dendro_ir::channel::Dialect;
use dendro_ir::feedback::StatsFreshness;
use dendro_ir::meta::{MetaError, MetaResult, ObjectName, TableName};
use dendro_ir::observe::{ObservabilityProvider, RelationObservation};
pub use crate::semantic_index::{
    resolve_entity_index_hints_from_provider, resolve_entity_index_hints_in_scope_from_provider,
    resolve_index_hints, resolve_index_hints_from_provider, rewrite_safe_indexes,
    IndexHintProvenance, PhysicalIndexProvenance,
};

pub const SEMANTIC_API_VERSION: &str = "dendro.semantic/v1";

fn default_true() -> bool {
    true
}

/// Record-level metadata version interpretation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordVersioning {
    /// Resolve against the current active catalog snapshot for the scope.
    #[default]
    Latest,
    /// Pin the logical record / aggregate instance to its write-time snapshot.
    Pinned,
    /// Owned aggregate member: inherit the aggregate root instance's version.
    Inherit,
}

/// Immutable snapshot binding carried for a pinned logical record or
/// aggregate instance.
///
/// The carrier is a provider/binding concern (sidecar version table, envelope
/// or system field); it is never part of the entity's physical table schema.
/// `object_id` is `entity:<id>` for a pinned independent/root entity or
/// `aggregate:<id>` for a pinned aggregate instance.  `record_key` is the
/// canonical serialized key of that logical record/root instance; owned
/// `inherit` members resolve the aggregate root's version carrier instead of
/// carrying an independent pin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedRecordVersion {
    pub object_id: String,
    pub record_key: String,
    pub snapshot_id: String,
    #[serde(default)]
    pub content_hash: String,
    #[serde(default)]
    pub pinned_at: Option<String>,
}

impl PinnedRecordVersion {
    pub fn new(
        object_id: impl Into<String>,
        record_key: impl Into<String>,
        snapshot_id: impl Into<String>,
        content_hash: impl Into<String>,
    ) -> Self {
        Self {
            object_id: object_id.into(),
            record_key: record_key.into(),
            snapshot_id: snapshot_id.into(),
            content_hash: content_hash.into(),
            pinned_at: None,
        }
    }

    pub fn with_pinned_at(mut self, pinned_at: impl Into<String>) -> Self {
        self.pinned_at = Some(pinned_at.into());
        self
    }

    /// Resolution metadata for a pinned object read: structure comes from
    /// the pinned snapshot while policies always come from the current active
    /// snapshot.
    pub fn resolution(&self) -> PinnedResolution {
        PinnedResolution {
            object_id: self.object_id.clone(),
            snapshot_id: self.snapshot_id.clone(),
            current_policies_only: true,
        }
    }

    /// Validate structural identity and typed object reference.  A record pin
    /// without complete identity is rejected instead of being interpreted as
    /// an active/latest record.
    pub fn validate(&self) -> MetaResult<()> {
        if self.object_id.trim().is_empty()
            || (self.object_id != self.object_id.trim())
            || !(self.object_id.starts_with("entity:")
                || self.object_id.starts_with("aggregate:"))
        {
            return Err(MetaError::new(format!(
                "pinned record object_id `{}` must be a non-empty entity:<id> or aggregate:<id> reference",
                self.object_id
            )));
        }
        if self.record_key.trim().is_empty() {
            return Err(MetaError::new(
                "pinned record_key must be non-empty",
            ));
        }
        if self.snapshot_id.trim().is_empty() || self.content_hash.trim().is_empty() {
            return Err(MetaError::new(format!(
                "pinned record for `{}` requires snapshot_id and content_hash",
                self.object_id
            )));
        }
        Ok(())
    }
}

/// Resolution mode attached to every pinned read: only current policies apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedResolution {
    pub object_id: String,
    pub snapshot_id: String,
    pub current_policies_only: bool,
}

/// Storage contract for pinned record/aggregate version carriers.  The
/// carrier is injected independently from the physical table schema and the
/// semantic provider; `SemanticProvider::snapshot` resolves the immutable
/// snapshot referenced by a stored version.
pub trait RecordVersionCarrier: Send + Sync {
    fn pin_record(&self, version: &PinnedRecordVersion) -> MetaResult<()>;

    fn record_version(
        &self,
        object_id: &str,
        record_key: &str,
    ) -> MetaResult<Option<PinnedRecordVersion>>;

    /// List all pinned versions for one object id, sorted by record key.
    fn record_versions(&self, object_id: &str) -> MetaResult<Vec<PinnedRecordVersion>>;

    /// Remove one pin; returns whether a record was removed.
    fn unpin_record(&self, object_id: &str, record_key: &str) -> MetaResult<bool>;
}

/// Capabilities a semantic target exposes to extensions (default closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtensibleCapabilities {
    pub fields: bool,
    pub field_policies: bool,
    pub index_hints: bool,
    pub members: bool,
}

/// A structured semantic expression.  The inner JSON value must be an object
/// carrying an `op` field at the top level; raw SQL strings are not allowed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SemanticExpr(pub serde_json::Value);

impl SemanticExpr {
    pub fn value(&self) -> &serde_json::Value {
        &self.0
    }
}

/// Logical index hint attached to an extension field (never physical DDL and
/// never a correctness-enforced uniqueness claim).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticIndexHint {
    pub id: String,
    #[serde(default)]
    pub fields: Vec<String>,
    #[serde(default)]
    pub unique: bool,
}

/// One logical field of an entity, view or extension.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticFieldDef {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    /// Multilingual field labels keyed by locale.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(rename = "type")]
    pub type_name: String,
    #[serde(default = "default_true")]
    pub nullable: bool,
    #[serde(default)]
    pub writable: bool,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default)]
    pub unique: bool,
    #[serde(default)]
    pub default: Option<SemanticExpr>,
    #[serde(default)]
    pub derived: Option<SemanticExpr>,
    /// Structured value constraints validated at compile/runtime.
    #[serde(default)]
    pub constraints: Vec<FieldConstraint>,
    #[serde(default)]
    pub binding: Option<String>,
    #[serde(default)]
    pub index_hints: Vec<SemanticIndexHint>,
    #[serde(default)]
    pub annotations: BTreeMap<String, String>,
    /// Owning extension id for extension-added fields; `None` for base/view fields.
    #[serde(default)]
    pub extension_id: Option<String>,
}

impl SemanticFieldDef {
    pub fn localized_label(&self, locale: &str) -> Option<String> {
        resolve_localized_label(&self.labels, self.name.as_deref(), locale)
    }

    pub fn exposed_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.id.as_str())
            .chain(std::iter::once(self.exposed_name()))
            .chain(self.aliases.iter().map(String::as_str))
    }
}

/// A key declaration (primary or secondary logical key).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticKeyDef {
    #[serde(default)]
    pub fields: Vec<String>,
    #[serde(default)]
    pub primary: bool,
}

/// Logical entity definition (concept table).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityDef {
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
    /// Multilingual labels keyed by locale (`en`, `zh-CN`, ...).
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub versioning: RecordVersioning,
    #[serde(default)]
    pub extensible: ExtensibleCapabilities,
    #[serde(default)]
    pub keys: Vec<SemanticKeyDef>,
    #[serde(default)]
    pub fields: Vec<SemanticFieldDef>,
    /// Cross-field value constraints evaluated over a complete record.
    #[serde(default)]
    pub constraints: Vec<CrossFieldConstraint>,
    #[serde(default)]
    pub provenance: Vec<String>,
}

impl EntityDef {
    pub fn localized_label(&self, locale: &str) -> Option<String> {
        resolve_localized_label(&self.labels, self.label.as_deref(), locale)
    }

    pub fn entity_ref(&self) -> String {
        format!("entity:{}", self.id)
    }

    pub fn field(&self, name_or_id: &str) -> Option<&SemanticFieldDef> {
        self.fields
            .iter()
            .find(|field| field.names().any(|n| n.eq_ignore_ascii_case(name_or_id)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberRole {
    Child,
    Extension,
    Detail,
}

impl Default for MemberRole {
    fn default() -> Self {
        MemberRole::Child
    }
}

/// Aggregate/member deletion strategy when the aggregate root is deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AggregateDeletePolicy {
    /// Physically delete the aggregate root and cascade/apply member policies.
    #[default]
    Cascade,
    /// Reject deletion when owned member rows exist; otherwise delete root.
    Restrict,
    /// Retain the aggregate record and mark the root/member soft-delete field.
    SoftDelete,
}

impl AggregateDeletePolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cascade => "cascade",
            Self::Restrict => "restrict",
            Self::SoftDelete => "soft_delete",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cardinality {
    One,
    #[default]
    Many,
}

/// Explicit join mapping between an owned member and its parent.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AggregateJoin {
    #[serde(default)]
    pub member_fields: Vec<String>,
    #[serde(default)]
    pub parent_fields: Vec<String>,
}

/// One owned member of an aggregate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AggregateMemberDef {
    pub entity: String,
    #[serde(default)]
    pub role: MemberRole,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub ownership: Option<String>,
    #[serde(default)]
    pub collection: Option<String>,
    #[serde(default)]
    pub cardinality: Cardinality,
    #[serde(default)]
    pub versioning: RecordVersioning,
    #[serde(default)]
    pub join: AggregateJoin,
    /// What happens to this member's rows when the aggregate root is deleted.
    #[serde(default)]
    pub delete_policy: AggregateDeletePolicy,
    /// Member field marked on soft delete (required when `delete_policy` is
    /// `soft_delete`).
    #[serde(default)]
    pub soft_delete_field: Option<String>,
    /// Marker value written on soft delete; defaults to boolean `true`.
    #[serde(default)]
    pub soft_delete_value: Option<serde_json::Value>,
}

/// Aggregate / business-object container.  `root` points to the entity that
/// plays the root role; there is no separate AggregateRoot object or id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AggregateDef {
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
    pub root: String,
    #[serde(default)]
    pub extensible: ExtensibleCapabilities,
    #[serde(default)]
    pub delete_policy: AggregateDeletePolicy,
    /// Root field marked on aggregate soft delete (required for `soft_delete`).
    #[serde(default)]
    pub soft_delete_field: Option<String>,
    /// Root marker value on soft delete; defaults to boolean `true`.
    #[serde(default)]
    pub soft_delete_value: Option<serde_json::Value>,
    #[serde(default)]
    pub members: Vec<AggregateMemberDef>,
    #[serde(default)]
    pub provenance: Vec<String>,
}

impl AggregateDef {
    pub fn aggregate_ref(&self) -> String {
        format!("aggregate:{}", self.id)
    }
}

/// One item in a view selection list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewSelectItem {
    /// `*`, `<collection>.*`, `<collection>.<field>`, or a field reference.
    pub path: String,
    #[serde(default)]
    pub alias: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewPersistence {
    /// Query-expanded inline; no physical object is created.
    #[default]
    Inline,
    /// Query-expanded runtime CTE; no physical object is created.
    RuntimeCte,
}

/// Logical view / BO View definition.  Never an implicit SQL VIEW.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewDef {
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
    pub target: String,
    #[serde(default)]
    pub select: Vec<ViewSelectItem>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub fields: Vec<SemanticFieldDef>,
    #[serde(default)]
    pub persistence: ViewPersistence,
    #[serde(default)]
    pub extensible: ExtensibleCapabilities,
    #[serde(default)]
    pub provenance: Vec<String>,
}

impl ViewDef {
    pub fn view_ref(&self) -> String {
        format!("view:{}", self.id)
    }
}

/// A view-extension exposure entry (expose an existing field under a name).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewExposeDef {
    pub field: String,
    #[serde(default)]
    pub alias: Option<String>,
}

/// Lifecycle state of an extension or extension-added field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionLifecycle {
    #[default]
    Active,
    Deprecated,
    Tombstoned,
}

impl ExtensionLifecycle {
    pub const fn as_str(self) -> &'static str {
        match self {
            ExtensionLifecycle::Active => "active",
            ExtensionLifecycle::Deprecated => "deprecated",
            ExtensionLifecycle::Tombstoned => "tombstoned",
        }
    }
}

/// Lifecycle declaration for one extension-added field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionFieldLifecycle {
    pub field_id: String,
    #[serde(default)]
    pub lifecycle: ExtensionLifecycle,
    #[serde(default)]
    pub replaced_by: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Logical group of fields owned by one extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionFieldGroup {
    pub id: String,
    #[serde(default)]
    pub fields: Vec<String>,
}

/// Resolved extension field group attached to a semantic relation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedFieldGroup {
    pub extension_id: String,
    pub id: String,
    #[serde(default)]
    pub fields: Vec<String>,
    /// Binding that maps this field group, when one is declared.
    #[serde(default)]
    pub binding_id: Option<String>,
    /// Shared physical column for a group-level extmap/JSON mapping.
    #[serde(default)]
    pub column: Option<String>,
    /// Group-level base JSON path.
    #[serde(default)]
    pub json_path: Option<String>,
    /// Shared joined relation id for extension-table column mappings.
    #[serde(default)]
    pub join: Option<String>,
}

/// Extension: additive layer targeting an extensible entity, view or aggregate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionDef {
    pub id: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub namespace: Option<String>,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub lifecycle: ExtensionLifecycle,
    pub target: String,
    #[serde(default)]
    pub fields: Vec<SemanticFieldDef>,
    #[serde(default)]
    pub field_lifecycle: Vec<ExtensionFieldLifecycle>,
    #[serde(default)]
    pub field_groups: Vec<ExtensionFieldGroup>,
    #[serde(default)]
    pub expose: Vec<ViewExposeDef>,
    #[serde(default)]
    pub members: Vec<AggregateMemberDef>,
    #[serde(default)]
    pub provenance: Vec<String>,
}

impl ExtensionDef {
    pub fn extension_ref(&self) -> String {
        format!("extension:{}", self.id)
    }

    pub fn is_tombstoned(&self) -> bool {
        self.lifecycle == ExtensionLifecycle::Tombstoned
    }

    pub fn field_lifecycle_state(&self, field_id: &str) -> ExtensionLifecycle {
        if let Some(entry) = self
            .field_lifecycle
            .iter()
            .find(|entry| entry.field_id.eq_ignore_ascii_case(field_id))
        {
            if entry.lifecycle == ExtensionLifecycle::Tombstoned {
                return ExtensionLifecycle::Tombstoned;
            }
            if entry.lifecycle == ExtensionLifecycle::Deprecated {
                return ExtensionLifecycle::Deprecated;
            }
        }
        self.lifecycle
    }

    pub fn is_field_deprecated(&self, field_id: &str) -> bool {
        self.field_lifecycle_state(field_id) == ExtensionLifecycle::Deprecated
    }

    pub fn tombstone_for(&self, field_id: &str) -> Option<&ExtensionFieldLifecycle> {
        self.field_lifecycle
            .iter()
            .find(|entry| entry.field_id.eq_ignore_ascii_case(field_id))
    }
}

/// Scope selector for a physical binding.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BindingScope {
    #[serde(default)]
    pub dialect: Option<Dialect>,
    #[serde(default)]
    pub deployment: Option<String>,
    #[serde(default)]
    pub tenant: Option<String>,
}

impl BindingScope {
    /// True when this binding scope applies to the runtime query scope.
    /// Runtime constraints must satisfy every declared binding constraint;
    /// a deployment/tenant-specific binding never matches a runtime scope that
    /// did not supply the corresponding dimension.
    pub fn matches_scope(&self, scope: &SemanticScopeContext) -> bool {
        let dialect_ok = self
            .dialect
            .is_none_or(|binding_dialect| binding_dialect == scope.dialect);
        let deployment_ok = match (&self.deployment, &scope.deployment) {
            (None, _) => true,
            (Some(expected), Some(actual)) => expected == actual,
            (Some(_), None) => false,
        };
        let tenant_ok = match (&self.tenant, &scope.tenant) {
            (None, _) => true,
            (Some(expected), Some(actual)) => expected == actual,
            (Some(_), None) => false,
        };
        dialect_ok && deployment_ok && tenant_ok
    }

    /// Number of declared scope constraints (dialect/deployment/tenant).
    pub fn specificity(&self) -> u8 {
        u8::from(self.dialect.is_some())
            + u8::from(self.deployment.is_some())
            + u8::from(self.tenant.is_some())
    }
}

/// Immutable snapshot pin captured when a transaction/session begins.
/// Queries, writes and pinned-record policy overlays inside the transaction
/// resolve against this snapshot regardless of later active-snapshot switches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionSnapshotPin {
    pub snapshot_id: String,
    pub content_hash: String,
    pub epoch: u64,
}

/// Runtime resolution scope used to choose scoped bindings and providers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticScopeContext {
    #[serde(default = "default_scope_dialect")]
    pub dialect: Dialect,
    #[serde(default)]
    pub deployment: Option<String>,
    #[serde(default)]
    pub tenant: Option<String>,
}

fn default_scope_dialect() -> Dialect {
    Dialect::Pg
}

impl SemanticScopeContext {
    pub fn new(dialect: Dialect) -> Self {
        Self {
            dialect,
            deployment: None,
            tenant: None,
        }
    }

    pub fn with_deployment(mut self, deployment: impl Into<String>) -> Self {
        self.deployment = Some(deployment.into());
        self
    }

    pub fn with_tenant(mut self, tenant: impl Into<String>) -> Self {
        self.tenant = Some(tenant.into());
        self
    }

    pub fn missing_binding_label(&self) -> String {
        if self.deployment.is_none() && self.tenant.is_none() {
            format!("dialect {}", self.dialect.name())
        } else {
            format!("scope {}", self.describe())
        }
    }

    pub fn describe(&self) -> String {
        let mut text = self.dialect.name().to_string();
        if let Some(deployment) = &self.deployment {
            text.push_str(&format!("/deployment={deployment}"));
        }
        if let Some(tenant) = &self.tenant {
            text.push_str(&format!("/tenant={tenant}"));
        }
        text
    }
}

/// Join kind used by a Binding extension-table join plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingJoinKind {
    #[default]
    Left,
    Inner,
}

impl BindingJoinKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BindingJoinKind::Left => "left",
            BindingJoinKind::Inner => "inner",
        }
    }
}

/// One physical column equality in a Binding join condition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingJoinColumnPair {
    /// Column on the Binding's base physical relation.
    pub left: String,
    /// Column on the joined physical relation.
    pub right: String,
}

/// Reusable physical join plan defined by a Binding.  Extension fields point
/// at this plan by `BindingFieldDef.join` and use a column on the joined side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingJoinDef {
    pub id: String,
    /// Optional parent join id whose joined relation supplies the `on.left`
    /// columns.  `None` joins from the Binding's base relation.  This enables
    /// deterministic multi-hop Binding join chains.
    #[serde(default)]
    pub parent: Option<String>,
    pub relation: String,
    #[serde(default)]
    pub kind: BindingJoinKind,
    #[serde(default)]
    pub on: Vec<BindingJoinColumnPair>,
}

impl BindingJoinDef {
    pub fn relation_table_name(&self) -> TableName {
        match self.relation.rsplit_once('.') {
            Some((schema, name)) if !schema.is_empty() && !name.is_empty() => {
                TableName::qualified(schema, name)
            }
            _ => TableName::simple(self.relation.clone()),
        }
    }
}

/// One field value mapping in a binding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BindingFieldDef {
    #[serde(default)]
    pub column: Option<String>,
    #[serde(default)]
    pub expr: Option<SemanticExpr>,
    /// Optional structured JSON path inside the physical column
    /// (requires `column`; scalar extraction uses `std.json_get`).
    #[serde(default)]
    pub json_path: Option<String>,
    /// Optional Binding join id; when present, `column` is a column on the
    /// joined relation.
    #[serde(default)]
    pub join: Option<String>,
    /// Recursive member bindings for a composite/struct logical field
    /// (multi-column or nested struct physical expansion).  Mutually
    /// exclusive with column/expr/jsonPath/join at the same node.
    #[serde(default)]
    pub members: BTreeMap<String, BindingFieldDef>,
}

/// One segment of a structured JSON path.  Keys and array indices are kept
/// distinct so dotted/space/hyphen/bracket key names are not guessed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JsonPathSegment {
    Key { key: String },
    Index { index: u64 },
}

/// Parse the canonical semantic JSON path grammar into typed segments.
///
/// Accepted forms combine simple identifiers (`account.tier`), legacy numeric
/// dots (`items.0.code` => array index), bracket indices (`items[0]`), and
/// quoted bracket keys (`meta["display name"]`, `meta['a.b']`, with JSON-style
/// escapes) with an optional leading `$`.
pub fn parse_json_path(path: &str) -> MetaResult<Vec<JsonPathSegment>> {
    if path.is_empty() || path.len() > 512 {
        return Err(MetaError::new("JSON path must be 1..=512 characters"));
    }
    let chars: Vec<char> = path.chars().collect();
    let mut index = 0usize;
    let had_root = chars.first() == Some(&'$');
    if had_root {
        index += 1;
        if index < chars.len() && chars[index] != '.' && chars[index] != '[' {
            return Err(MetaError::new(format!(
                "JSON path `{path}` must use `.` or `[` after `$`"
            )));
        }
    }
    let mut segments = Vec::new();
    let mut first = true;
    while index < chars.len() {
        if segments.len() >= 32 {
            return Err(MetaError::new(format!(
                "JSON path `{path}` exceeds 32 segments"
            )));
        }
        match chars[index] {
            '.' => {
                if first && !had_root {
                    return Err(MetaError::new(format!(
                        "JSON path `{path}` cannot start with `.`"
                    )));
                }
                first = false;
                index += 1;
                if index >= chars.len() || chars[index] == '.' {
                    return Err(MetaError::new(format!(
                        "JSON path `{path}` contains an empty segment"
                    )));
                }
                if chars[index].is_ascii_alphabetic() || chars[index] == '_' {
                    let start = index;
                    index += 1;
                    while index < chars.len()
                        && (chars[index].is_ascii_alphanumeric() || chars[index] == '_')
                    {
                        index += 1;
                    }
                    let key: String = chars[start..index].iter().collect();
                    segments.push(JsonPathSegment::Key { key });
                } else if chars[index].is_ascii_digit() {
                    let start = index;
                    while index < chars.len() && chars[index].is_ascii_digit() {
                        index += 1;
                    }
                    if index < chars.len()
                        && (chars[index].is_ascii_alphanumeric() || chars[index] == '_')
                    {
                        return Err(MetaError::new(format!(
                            "JSON path `{path}` segment must be an identifier or array index"
                        )));
                    }
                    let text: String = chars[start..index].iter().collect();
                    let value = text.parse::<u64>().map_err(|_| {
                        MetaError::new(format!(
                            "JSON path `{path}` array index `{text}` is out of range"
                        ))
                    })?;
                    segments.push(JsonPathSegment::Index { index: value });
                } else {
                    return Err(MetaError::new(format!(
                        "JSON path `{path}` segment must be an identifier or array index"
                    )));
                }
            }
            '[' => {
                first = false;
                index += 1;
                if index >= chars.len() {
                    return Err(MetaError::new(format!(
                        "JSON path `{path}` has an unterminated `[` segment"
                    )));
                }
                if chars[index] == '"' || chars[index] == '\'' {
                    let quote = chars[index];
                    index += 1;
                    let (key, next) = parse_json_path_quoted(&chars, index, quote, path)?;
                    index = next;
                    if index >= chars.len() || chars[index] != ']' {
                        return Err(MetaError::new(format!(
                            "JSON path `{path}` quoted key requires closing `]`"
                        )));
                    }
                    index += 1;
                    segments.push(JsonPathSegment::Key { key });
                } else if chars[index].is_ascii_digit() {
                    let start = index;
                    while index < chars.len() && chars[index].is_ascii_digit() {
                        index += 1;
                    }
                    if index >= chars.len() || chars[index] != ']' {
                        return Err(MetaError::new(format!(
                            "JSON path `{path}` array index requires closing `]`"
                        )));
                    }
                    let text: String = chars[start..index].iter().collect();
                    let value = text.parse::<u64>().map_err(|_| {
                        MetaError::new(format!(
                            "JSON path `{path}` array index `{text}` is out of range"
                        ))
                    })?;
                    index += 1;
                    segments.push(JsonPathSegment::Index { index: value });
                } else {
                    return Err(MetaError::new(format!(
                        "JSON path `{path}` bracket segment must be a quoted key or array index"
                    )));
                }
            }
            _ if first => {
                if chars[index].is_ascii_alphabetic() || chars[index] == '_' {
                    let start = index;
                    index += 1;
                    while index < chars.len()
                        && (chars[index].is_ascii_alphanumeric() || chars[index] == '_')
                    {
                        index += 1;
                    }
                    let key: String = chars[start..index].iter().collect();
                    segments.push(JsonPathSegment::Key { key });
                } else if chars[index].is_ascii_digit() {
                    let start = index;
                    while index < chars.len() && chars[index].is_ascii_digit() {
                        index += 1;
                    }
                    let text: String = chars[start..index].iter().collect();
                    let value = text.parse::<u64>().map_err(|_| {
                        MetaError::new(format!(
                            "JSON path `{path}` array index `{text}` is out of range"
                        ))
                    })?;
                    segments.push(JsonPathSegment::Index { index: value });
                } else {
                    return Err(MetaError::new(format!(
                        "JSON path `{path}` segment must be an identifier or array index"
                    )));
                }
                first = false;
            }
            other => {
                return Err(MetaError::new(format!(
                    "JSON path `{path}` has unexpected character `{other}`"
                )))
            }
        }
    }
    if segments.is_empty() {
        return Err(MetaError::new("JSON path must contain at least one segment"));
    }
    Ok(segments)
}

fn parse_json_path_quoted(
    chars: &[char],
    mut index: usize,
    quote: char,
    path: &str,
) -> MetaResult<(String, usize)> {
    let mut out = String::new();
    while index < chars.len() {
        let ch = chars[index];
        if ch == quote {
            return Ok((out, index + 1));
        }
        if ch == '\\' {
            index += 1;
            if index >= chars.len() {
                return Err(MetaError::new(format!(
                    "JSON path `{path}` has an incomplete escape sequence"
                )));
            }
            match chars[index] {
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                '\'' => out.push('\''),
                '/' => out.push('/'),
                'b' => out.push('\u{8}'),
                'f' => out.push('\u{c}'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    if index + 4 >= chars.len() {
                        return Err(MetaError::new(format!(
                            "JSON path `{path}` has an incomplete unicode escape"
                        )));
                    }
                    let hex: String = chars[index + 1..index + 5].iter().collect();
                    let code = u32::from_str_radix(&hex, 16).map_err(|_| {
                        MetaError::new(format!(
                            "JSON path `{path}` has invalid unicode escape `\\u{hex}`"
                        ))
                    })?;
                    index += 4;
                    if (0xD800..=0xDBFF).contains(&code) {
                        if index + 6 >= chars.len()
                            || chars[index + 1] != '\\'
                            || chars[index + 2] != 'u'
                        {
                            return Err(MetaError::new(format!(
                                "JSON path `{path}` has an unpaired high surrogate"
                            )));
                        }
                        let low_hex: String = chars[index + 3..index + 7].iter().collect();
                        let low = u32::from_str_radix(&low_hex, 16).map_err(|_| {
                            MetaError::new(format!(
                                "JSON path `{path}` has invalid unicode escape `\\u{low_hex}`"
                            ))
                        })?;
                        if !(0xDC00..=0xDFFF).contains(&low) {
                            return Err(MetaError::new(format!(
                                "JSON path `{path}` has an invalid low surrogate"
                            )));
                        }
                        let scalar = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                        let ch = char::from_u32(scalar).ok_or_else(|| {
                            MetaError::new(format!(
                                "JSON path `{path}` has an invalid unicode scalar"
                            ))
                        })?;
                        out.push(ch);
                        index += 6;
                    } else {
                        let ch = char::from_u32(code).ok_or_else(|| {
                            MetaError::new(format!(
                                "JSON path `{path}` has an invalid unicode scalar"
                            ))
                        })?;
                        out.push(ch);
                    }
                }
                other => {
                    return Err(MetaError::new(format!(
                        "JSON path `{path}` has unsupported escape `\\{other}`"
                    )))
                }
            }
            index += 1;
        } else {
            if ch.is_control() {
                return Err(MetaError::new(format!(
                    "JSON path `{path}` quoted key contains a control character"
                )));
            }
            out.push(ch);
            index += 1;
        }
    }
    Err(MetaError::new(format!(
        "JSON path `{path}` has an unterminated quoted key"
    )))
}

fn json_path_key_is_simple(key: &str) -> bool {
    key.chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        && key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// Render structured JSON path segments into the canonical grammar accepted by
/// [`parse_json_path`].
pub fn render_json_path(segments: &[JsonPathSegment]) -> MetaResult<String> {
    if segments.is_empty() {
        return Err(MetaError::new("JSON path must contain at least one segment"));
    }
    if segments.len() > 32 {
        return Err(MetaError::new("JSON path exceeds 32 segments"));
    }
    let mut out = String::new();
    for segment in segments {
        match segment {
            JsonPathSegment::Key { key } => {
                if json_path_key_is_simple(key) {
                    if !out.is_empty() {
                        out.push('.');
                    }
                    out.push_str(key);
                } else {
                    let quoted = serde_json::to_string(key)
                        .map_err(|error| MetaError::new(format!("JSON path key: {error}")))?;
                    out.push('[');
                    out.push_str(&quoted);
                    out.push(']');
                }
            }
            JsonPathSegment::Index { index } => {
                out.push('[');
                out.push_str(&index.to_string());
                out.push(']');
            }
        }
    }
    parse_json_path(&out)?;
    Ok(out)
}

/// Combine an optional group base JSON path with a relative member JSON path
/// and return the canonical full path.  Relative paths must not carry their
/// own root marker (`$`) so the combination direction is unambiguous.
pub fn combine_json_paths(base: Option<&str>, relative: &str) -> MetaResult<String> {
    let relative = relative.trim();
    if relative.is_empty() {
        return Err(MetaError::new("relative JSON path must be non-empty"));
    }
    if relative.starts_with('$') {
        return Err(MetaError::new(
            "relative JSON path must not start with `$`",
        ));
    }
    let mut segments = match base.map(str::trim).filter(|base| !base.is_empty()) {
        Some(base) => parse_json_path(base)?,
        None => Vec::new(),
    };
    segments.extend(parse_json_path(relative)?);
    if segments.len() > 32 {
        return Err(MetaError::new("combined JSON path exceeds 32 segments"));
    }
    render_json_path(&segments)
}

impl BindingFieldDef {
    pub fn physical_column(&self) -> Option<&str> {
        self.column.as_deref()
    }
}

/// Physical write operation declared by a Binding write-plan step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingWriteOp {
    Insert,
    Update,
    Delete,
    Upsert,
    Merge,
}

impl BindingWriteOp {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Insert => "insert",
            Self::Update => "update",
            Self::Delete => "delete",
            Self::Upsert => "upsert",
            Self::Merge => "merge",
        }
    }

    /// Canonical IR DML op lowered from this write-plan operation.  Both
    /// `upsert` and `merge` lower to `std.upsert`; the original op is retained
    /// as provenance on the DML op.
    pub const fn ir_op(self) -> &'static str {
        match self {
            Self::Insert => "std.insert",
            Self::Update => "std.update",
            Self::Delete => "std.delete",
            Self::Upsert | Self::Merge => "std.upsert",
        }
    }

    pub const fn requires_keys(self) -> bool {
        !matches!(self, Self::Insert)
    }

    pub const fn writes_relation(self) -> bool {
        !matches!(self, Self::Delete)
    }
}

/// One ordered physical relation write step in a Binding write plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindingWriteStep {
    pub op: BindingWriteOp,
    /// Optional physical relation override; must match the binding's base
    /// relation or one of its declared join relations.  Absent means the
    /// binding's base relation.
    #[serde(default)]
    pub relation: Option<String>,
    /// Logical field ids used as update/delete match keys or as the default
    /// upsert/merge conflict target.
    #[serde(default)]
    pub keys: Vec<String>,
    /// Upsert/merge conflict target fields; defaults to `keys` for upsert and
    /// merge.
    #[serde(default, alias = "conflict", alias = "conflictKeys")]
    pub conflict_keys: Vec<String>,
    /// Optional allowlist of logical fields writable by this step.
    #[serde(default)]
    pub assignments: Vec<String>,
}

/// Ordered multi-relation Binding write plan.  Legacy single-step declarations
/// (`{ op: update, relation: ..., keys: [...] }`) deserialize into one step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BindingWritePlan {
    pub steps: Vec<BindingWriteStep>,
}

impl<'de> Deserialize<'de> for BindingWritePlan {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Plan { steps: Vec<BindingWriteStep> },
            Single(BindingWriteStep),
        }
        match Repr::deserialize(deserializer)? {
            Repr::Plan { steps } => Ok(Self { steps }),
            Repr::Single(step) => Ok(Self { steps: vec![step] }),
        }
    }
}

/// Explicit structured Binding write-plan request supplied by a runtime caller.
/// `key` carries match/conflict key values; `values` carries fields to insert
/// or assign.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BindingWriteRequest {
    /// Semantic entity target (`entity:<id>` or bare entity id).
    pub target: String,
    /// Optional explicit binding id; otherwise the scoped binding is resolved.
    #[serde(default)]
    pub binding_id: Option<String>,
    #[serde(default)]
    pub key: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub values: BTreeMap<String, serde_json::Value>,
}

/// One group-member mapping inside a group-level Binding mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingFieldGroupMemberDef {
    /// Direct physical column for a joined extension-table column mapping.
    #[serde(default)]
    pub column: Option<String>,
    /// Relative JSON path under the group's shared column/base path.
    #[serde(default)]
    pub json_path: Option<String>,
}

/// Group-level Binding mapping shared by one extension field group.
///
/// Two physical modes are supported:
/// - shared column mode (`column` present): all members extract relative JSON
///   paths from one physical column (for example an `extmap` JSON column),
///   optionally on a joined relation;
/// - extension-table column mode (`column` absent, `join` required): each
///   member maps to a direct physical column on the joined relation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingFieldGroupDef {
    pub extension_id: String,
    pub group_id: String,
    #[serde(default)]
    pub column: Option<String>,
    #[serde(default)]
    pub json_path: Option<String>,
    #[serde(default)]
    pub join: Option<String>,
    #[serde(default)]
    pub fields: BTreeMap<String, BindingFieldGroupMemberDef>,
}

impl BindingFieldGroupDef {
    pub fn shared_column(&self) -> bool {
        self.column.is_some()
    }

    pub fn table_columns(&self) -> bool {
        self.column.is_none() && self.join.is_some()
    }
}

/// Physical implementation binding for an entity (only place physical
/// relations are referenced from the semantic layer).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BindingDef {
    pub id: String,
    /// `entity:<id>` (extension fields are bound through their target entity).
    pub target: String,
    #[serde(default)]
    pub scope: BindingScope,
    /// Physical relation name (`table` or `schema.table`).
    pub relation: String,
    #[serde(default)]
    pub joins: BTreeMap<String, BindingJoinDef>,
    #[serde(default)]
    pub fields: BTreeMap<String, BindingFieldDef>,
    /// Group-level mappings expanded into `fields` during compilation while
    /// retaining group declaration/provenance metadata.
    #[serde(default)]
    pub field_groups: Vec<BindingFieldGroupDef>,
    #[serde(default)]
    pub write: Option<BindingWritePlan>,
    #[serde(default)]
    pub annotations: BTreeMap<String, String>,
    #[serde(default)]
    pub provenance: Vec<String>,
}

impl BindingDef {
    pub fn binding_ref(&self) -> String {
        format!("binding:{}", self.id)
    }

    /// Find the group mapping that produced a field mapping, if any.
    pub fn field_group_for_field(
        &self,
        field_id: &str,
    ) -> Option<(&BindingFieldGroupDef, &BindingFieldGroupMemberDef)> {
        self.field_groups.iter().find_map(|group| {
            group
                .fields
                .get(field_id)
                .map(|member| (group, member))
        })
    }

    pub fn relation_table_name(&self) -> TableName {
        match self.relation.rsplit_once('.') {
            Some((schema, name)) if !schema.is_empty() && !name.is_empty() => {
                TableName::qualified(schema, name)
            }
            _ => TableName::simple(self.relation.clone()),
        }
    }
}

/// Declarative output masking for field reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FieldMaskDef {
    Redact {
        #[serde(default)]
        replacement: Option<String>,
    },
    Partial {
        #[serde(default)]
        keep_prefix: usize,
        #[serde(default)]
        keep_suffix: usize,
        #[serde(default)]
        replacement: Option<String>,
    },
}

impl FieldMaskDef {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Redact { .. } => "redact",
            Self::Partial { .. } => "partial",
        }
    }

    pub fn default_replacement(&self) -> &str {
        match self {
            Self::Redact { replacement } => replacement.as_deref().unwrap_or("***"),
            Self::Partial { replacement, .. } => replacement.as_deref().unwrap_or("*"),
        }
    }
}

/// Policy enforcement lane for row-level policies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RlsLane {
    /// Portable semantic `std.filter` lowering in dendro-parse.
    SemanticFilter,
    /// Database-native row-level security (requires native capability attestation).
    NativeRls,
}

/// PostgreSQL native RLS deployment command projected from semantic policy
/// actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RlsDeploymentCommand {
    All,
    Select,
    Insert,
    Update,
    Delete,
}

impl RlsDeploymentCommand {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Select => "select",
            Self::Insert => "insert",
            Self::Update => "update",
            Self::Delete => "delete",
        }
    }
}

/// PostgreSQL policy mode used to faithfully map semantic AND-combined row
/// policies: semantic allow/deny policies are emitted as restrictive policies
/// on top of one permissive `USING (TRUE)` baseline per physical relation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RlsDeploymentMode {
    Permissive,
    Restrictive,
}

impl RlsDeploymentMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Permissive => "permissive",
            Self::Restrictive => "restrictive",
        }
    }
}

/// One structured database-side native RLS DDL statement projected from a
/// semantic snapshot.  Conditions remain structured IR expressions until the
/// dendro-parse projection renderer lowers them to SQL.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RlsDeploymentStatement {
    pub policy_name: String,
    /// Root entity id used to resolve binding/column mappings for predicates.
    pub entity_id: String,
    /// Physical relation (`schema.table` or `table`).
    pub relation: String,
    pub command: RlsDeploymentCommand,
    pub mode: RlsDeploymentMode,
    /// Empty means PUBLIC in PostgreSQL.
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub using_predicate: Option<SemanticExpr>,
    #[serde(default)]
    pub check_predicate: Option<SemanticExpr>,
    #[serde(default)]
    pub source_policy_id: Option<String>,
}

/// Per-relation security enablement flags in an RLS deployment plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RlsDeploymentTable {
    pub relation: String,
    pub enable_row_security: bool,
    pub force_row_security: bool,
    #[serde(default)]
    pub policy_ids: Vec<String>,
}

/// Explicit opt-in PostgreSQL native RLS deployment projection.  Building or
/// applying this plan is never part of snapshot sync/activation; callers must
/// request the projection and execute the rendered DDL explicitly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RlsDeploymentPlan {
    pub snapshot_id: String,
    pub dialect: Dialect,
    #[serde(default)]
    pub tables: Vec<RlsDeploymentTable>,
    #[serde(default)]
    pub statements: Vec<RlsDeploymentStatement>,
    #[serde(default)]
    pub source_policy_ids: Vec<String>,
}

/// Semantic materialization / export plan contract version.
pub const MATERIALIZATION_PLAN_VERSION: &str = "dendro.materialization/v1";
/// Export artifact envelope + sidecar metadata format version.
pub const MATERIALIZATION_EXPORT_FORMAT_VERSION: &str = "dendro.materialization.export/v1";
/// Default materialized-table / CSV snapshot marker columns.
pub const MATERIALIZATION_SNAPSHOT_ID_COLUMN: &str = "__dendro_snapshot_id";
pub const MATERIALIZATION_CONTENT_HASH_COLUMN: &str = "__dendro_content_hash";

/// Refresh policy attached to an explicit materialization/export plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaterializationRefreshPolicy {
    /// Explicit caller-triggered refresh (executor still treats identical
    /// plan hash/snapshot reruns as idempotent).
    Manual,
    /// Projection is pinned to the plan snapshot; reruns of the same plan
    /// replay the snapshot marker without regenerating the artifact.
    Snapshot,
}

/// Output format of a materialization/export projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaterializationFormat {
    /// Explicit DDL/DML projection into a physical table via an executor.
    Table,
    /// Structured JSON export artifact.
    Json,
    /// RFC 4180 CSV export artifact (with snapshot marker columns).
    Csv,
}

/// Semantic target of an explicit materialization/export projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MaterializationTarget {
    Entity { id: String },
    View { id: String },
    ExtensionTable { id: String },
    Field { entity: String, field: String },
}

impl MaterializationTarget {
    pub fn object_id(&self) -> String {
        match self {
            Self::Entity { id } => format!("entity:{id}"),
            Self::View { id } => format!("view:{id}"),
            Self::ExtensionTable { id } => format!("extension_table:{id}"),
            Self::Field { entity, field } => format!("entity:{entity}#{field}"),
        }
    }

    /// Source semantic object queried to produce projection rows.
    pub fn query_source(&self) -> String {
        match self {
            Self::Entity { id } => format!("entity:{id}"),
            Self::View { id } => format!("view:{id}"),
            Self::ExtensionTable { id } => format!("extension_table:{id}"),
            Self::Field { entity, .. } => format!("entity:{entity}"),
        }
    }
}

/// One projected column plus its applied masking provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializationColumn {
    pub field_id: String,
    pub output_name: String,
    pub type_name: String,
    #[serde(default)]
    pub nullable: bool,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default)]
    pub masked: bool,
    #[serde(default)]
    pub mask_policy_id: Option<String>,
    #[serde(default)]
    pub mask: Option<FieldMaskDef>,
}

/// Structured source query metadata for a materialization/export plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializationQuery {
    pub source_object_id: String,
    #[serde(default)]
    pub source_entity_id: Option<String>,
    #[serde(default)]
    pub fields: Vec<String>,
}

/// Applicable row policy embedded in a materialization plan so explicit
/// exporters execute the same policy filters as query lowering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaterializationRowPolicy {
    pub policy_id: String,
    pub effect: PolicyEffect,
    pub condition: SemanticExpr,
}

/// Snapshot version marker columns/literals carried by materialized outputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializationSnapshotMarker {
    pub snapshot_id_column: String,
    pub content_hash_column: String,
}

/// Audit provenance recorded inside a materialization plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializationAudit {
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub policy_ids: Vec<String>,
    #[serde(default)]
    pub mask_policy_ids: Vec<String>,
    #[serde(default)]
    pub source_relation: Option<String>,
}

/// Explicit view/field/extension-table materialization and export plan.
///
/// Building, rendering or executing this plan is never part of snapshot
/// sync/activation; callers request it explicitly and run rendered SQL or
/// export artifacts through an explicit executor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticMaterializationPlan {
    pub plan_version: String,
    pub plan_id: String,
    pub plan_hash: String,
    pub snapshot_id: String,
    pub content_hash: String,
    pub dialect: Dialect,
    pub target: MaterializationTarget,
    #[serde(default)]
    pub physical_relation: Option<String>,
    pub format: MaterializationFormat,
    pub refresh_policy: MaterializationRefreshPolicy,
    #[serde(default)]
    pub columns: Vec<MaterializationColumn>,
    pub query: MaterializationQuery,
    #[serde(default)]
    pub row_policies: Vec<MaterializationRowPolicy>,
    pub snapshot_marker: MaterializationSnapshotMarker,
    pub audit: MaterializationAudit,
}

/// Per-dialect native RLS capability matrix row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RlsLaneCapability {
    pub dialect: Dialect,
    pub native_row_security: bool,
    pub native_column_privileges: bool,
    pub semantic_filter: bool,
    pub default_lane: RlsLane,
}

/// Dialect RLS lane matrix.  PostgreSQL is the only target with native row
/// security; all dialects support portable semantic filtering.
pub fn rls_lane_matrix() -> Vec<RlsLaneCapability> {
    vec![
        RlsLaneCapability {
            dialect: Dialect::Pg,
            native_row_security: true,
            native_column_privileges: true,
            semantic_filter: true,
            default_lane: RlsLane::SemanticFilter,
        },
        RlsLaneCapability {
            dialect: Dialect::Mysql,
            native_row_security: false,
            native_column_privileges: true,
            semantic_filter: true,
            default_lane: RlsLane::SemanticFilter,
        },
        RlsLaneCapability {
            dialect: Dialect::Sqlite,
            native_row_security: false,
            native_column_privileges: false,
            semantic_filter: true,
            default_lane: RlsLane::SemanticFilter,
        },
        RlsLaneCapability {
            dialect: Dialect::Duckdb,
            native_row_security: false,
            native_column_privileges: false,
            semantic_filter: true,
            default_lane: RlsLane::SemanticFilter,
        },
    ]
}

/// Resolve the effective policy lane with fail-closed native attestation.
pub fn resolve_rls_lane(
    dialect: Dialect,
    requested: Option<RlsLane>,
    native_attested: bool,
) -> MetaResult<RlsLane> {
    let capability = rls_lane_matrix()
        .into_iter()
        .find(|capability| capability.dialect == dialect)
        .ok_or_else(|| MetaError::new(format!("no RLS capability row for dialect {}", dialect.name())))?;
    let lane = requested.unwrap_or(capability.default_lane);
    match lane {
        RlsLane::SemanticFilter if capability.semantic_filter => Ok(RlsLane::SemanticFilter),
        RlsLane::SemanticFilter => Err(MetaError::new(format!(
            "semantic row-filter lane is unsupported for dialect {}",
            dialect.name()
        ))),
        RlsLane::NativeRls if capability.native_row_security && native_attested => {
            Ok(RlsLane::NativeRls)
        }
        RlsLane::NativeRls if !capability.native_row_security => Err(MetaError::new(format!(
            "native RLS lane is unsupported for dialect {}",
            dialect.name()
        ))),
        RlsLane::NativeRls => Err(MetaError::new(format!(
            "native RLS lane for dialect {} requires explicit database-native enforcement attestation",
            dialect.name()
        ))),
    }
}

/// Explicit attestation that database-native row-level security is enabled,
/// forced and enforcing the named semantic policies on a concrete dialect.
///
/// Attestation is supplied by the runtime/deployment along with
/// [`dendro_ir::observe::RewriteContext`] (or an execution adapter).  It is never
/// inferred from policy declarations: policy ids must be named explicitly and
/// non-empty, and an optional relation allow-list scopes the claim to exact
/// physical relations (`schema.table` or `table`, case-insensitive).  An empty
/// relation set means every physical relation resolved for those attested
/// policy ids in the attested dialect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeRlsAttestation {
    pub dialect: Dialect,
    #[serde(default)]
    pub policies: BTreeSet<String>,
    #[serde(default)]
    pub relations: BTreeSet<String>,
    #[serde(default)]
    pub provenance: Vec<String>,
}

impl NativeRlsAttestation {
    pub fn new<P, S>(dialect: Dialect, policies: P) -> Self
    where
        P: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            dialect,
            policies: policies.into_iter().map(Into::into).collect(),
            relations: BTreeSet::new(),
            provenance: Vec::new(),
        }
    }

    pub fn with_relation(mut self, relation: impl Into<String>) -> Self {
        self.relations.insert(relation.into());
        self
    }

    pub fn with_relations<I, S>(mut self, relations: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.relations.extend(relations.into_iter().map(Into::into));
        self
    }

    pub fn with_provenance<I, S>(mut self, provenance: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.provenance.extend(provenance.into_iter().map(Into::into));
        self
    }

    /// Validate that the attestation is non-empty and has well-formed scope.
    pub fn validate(&self) -> MetaResult<()> {
        if self.policies.is_empty() {
            return Err(MetaError::new(
                "native RLS attestation must name at least one policy id",
            ));
        }
        if self.policies.iter().any(|policy| policy.trim().is_empty()) {
            return Err(MetaError::new(
                "native RLS attestation policy ids must be non-empty",
            ));
        }
        if self.relations.iter().any(|relation| relation.trim().is_empty()) {
            return Err(MetaError::new(
                "native RLS attestation relations must be non-empty",
            ));
        }
        Ok(())
    }

    pub fn attests_policy(&self, policy_id: &str) -> bool {
        !self.policies.is_empty() && self.policies.iter().any(|candidate| candidate == policy_id)
    }

    pub fn attests_relation(&self, physical_relation: &str) -> bool {
        self.relations.is_empty()
            || self.relations.iter().any(|candidate| {
                candidate
                    .trim()
                    .eq_ignore_ascii_case(physical_relation.trim())
            })
    }

    pub fn covers(&self, policy_id: &str, physical_relation: &str) -> bool {
        self.attests_policy(policy_id) && self.attests_relation(physical_relation)
    }
}

/// Structured result of resolving one policy's effective RLS lane against the
/// output dialect and an explicit native RLS attestation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RlsLaneResolution {
    pub dialect: Dialect,
    pub policy_id: String,
    pub physical_relation: String,
    pub requested_lane: Option<RlsLane>,
    pub attested: bool,
    pub policy_covered: bool,
    pub relation_covered: bool,
    pub resolved_lane: RlsLane,
    pub fail_closed: bool,
}

/// Resolve the effective lane for one semantic policy against the output
/// dialect and an explicit native RLS attestation.
///
/// - policies without `lane` (or `semantic_filter`) resolve to the portable
///   semantic filter lane for every dialect;
/// - `native_rls` first requires a dialect with native row-security
///   capability (non-PG dialects fail closed as unsupported), then explicit
///   attestation whose dialect matches and whose policy/relation scope covers
///   this policy and physical relation.
pub fn resolve_policy_rls_lane(
    dialect: Dialect,
    policy: &PolicyDef,
    physical_relation: &str,
    attestation: Option<&NativeRlsAttestation>,
) -> MetaResult<RlsLane> {
    resolve_policy_rls_lane_report(dialect, policy, physical_relation, attestation)
        .map(|resolution| resolution.resolved_lane)
}

/// Resolve one policy lane and return the full attestation/coverage provenance
/// record.  Errors are the same fail-closed conditions as
/// [`resolve_policy_rls_lane`].
pub fn resolve_policy_rls_lane_report(
    dialect: Dialect,
    policy: &PolicyDef,
    physical_relation: &str,
    attestation: Option<&NativeRlsAttestation>,
) -> MetaResult<RlsLaneResolution> {
    let requested_lane = policy.lane;
    if requested_lane != Some(RlsLane::NativeRls) {
        let resolved_lane = resolve_rls_lane(dialect, Some(RlsLane::SemanticFilter), false)?;
        return Ok(RlsLaneResolution {
            dialect,
            policy_id: policy.id.clone(),
            physical_relation: physical_relation.to_string(),
            requested_lane,
            attested: false,
            policy_covered: false,
            relation_covered: false,
            resolved_lane,
            fail_closed: false,
        });
    }
    // Capability is checked before attestation so non-PG dialects always
    // fail closed as unsupported, even without attestation.
    resolve_rls_lane(dialect, Some(RlsLane::NativeRls), true)?;
    let attestation = attestation.ok_or_else(|| {
        MetaError::new(format!(
            "semantic policy `{}` requests native_rls lane; explicit database-native RLS attestation is required",
            policy.id
        ))
    })?;
    attestation.validate()?;
    if attestation.dialect != dialect {
        return Err(MetaError::new(format!(
            "native RLS attestation dialect `{}` does not match output dialect `{}` for policy `{}`",
            attestation.dialect.name(),
            dialect.name(),
            policy.id
        )));
    }
    let policy_covered = attestation.attests_policy(&policy.id);
    if !policy_covered {
        return Err(MetaError::new(format!(
            "semantic policy `{}` is not covered by native RLS attestation",
            policy.id
        )));
    }
    let relation_covered = attestation.attests_relation(physical_relation);
    if !relation_covered {
        return Err(MetaError::new(format!(
            "physical relation `{physical_relation}` for policy `{}` is not covered by native RLS attestation",
            policy.id
        )));
    }
    Ok(RlsLaneResolution {
        dialect,
        policy_id: policy.id.clone(),
        physical_relation: physical_relation.to_string(),
        requested_lane,
        attested: true,
        policy_covered,
        relation_covered,
        resolved_lane: RlsLane::NativeRls,
        fail_closed: false,
    })
}

/// One policy row in the effective enforcement audit matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyAuditEntry {
    pub policy_id: String,
    pub resource: String,
    pub effect: PolicyEffect,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub fields: Vec<String>,
    pub has_condition: bool,
    #[serde(default)]
    pub mask_kind: Option<String>,
    #[serde(default)]
    pub requested_lane: Option<RlsLane>,
    /// Effective enforcement lane; `None` when the policy fails closed.
    #[serde(default)]
    pub effective_lane: Option<RlsLane>,
    pub attested: bool,
    pub fail_closed: bool,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub provenance: Vec<String>,
}

/// Policy enforcement audit matrix for one snapshot and target dialect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyAuditMatrix {
    pub snapshot_id: String,
    pub dialect: Dialect,
    #[serde(default)]
    pub entries: Vec<PolicyAuditEntry>,
    pub semantic_filter_count: usize,
    pub native_rls_count: usize,
    pub fail_closed_count: usize,
    pub masked_count: usize,
    pub row_condition_count: usize,
    pub field_policy_count: usize,
    #[serde(default)]
    pub lanes: Vec<RlsLaneCapability>,
}

fn policy_resource_physical_relation(
    snapshot: &SemanticCatalogSnapshot,
    resource: &str,
    dialect: Dialect,
) -> Result<String, String> {
    let Some((kind, id)) = resource.split_once(':') else {
        return Err(format!(
            "policy resource `{resource}` must use <kind>:<id>"
        ));
    };
    let entity_id = match kind {
        "entity" => Some(id.to_string()),
        "aggregate" => {
            let aggregate = snapshot
                .aggregate(id)
                .ok_or_else(|| format!("policy aggregate resource `{resource}` does not resolve"))?;
            aggregate
                .root
                .strip_prefix("entity:")
                .map(str::to_string)
                .or_else(|| Some(aggregate.root.clone()))
        }
        "view" => {
            let view = snapshot
                .views
                .get(id)
                .or_else(|| snapshot.views.get(&format!("view:{id}")))
                .ok_or_else(|| format!("policy view resource `{resource}` does not resolve"))?;
            if let Some(entity) = view.target.strip_prefix("entity:") {
                Some(entity.to_string())
            } else if let Some(aggregate_id) = view.target.strip_prefix("aggregate:") {
                snapshot
                    .aggregate(aggregate_id)
                    .map(|aggregate| {
                        aggregate
                            .root
                            .strip_prefix("entity:")
                            .unwrap_or(&aggregate.root)
                            .to_string()
                    })
            } else {
                None
            }
        }
        other => {
            return Err(format!(
                "policy resource `{resource}` has unsupported kind `{other}`"
            ))
        }
    };
    let Some(entity_id) = entity_id else {
        return Err(format!(
            "policy resource `{resource}` target does not resolve to an entity"
        ));
    };
    let binding = snapshot
        .binding_for_entity(&entity_id, dialect)
        .map_err(|error| error.message)?
        .ok_or_else(|| {
            format!(
                "policy resource `{resource}` target entity `{entity_id}` has no binding for dialect {}",
                dialect.name()
            )
        })?;
    let table = binding.relation_table_name();
    Ok(match &table.schema {
        Some(schema) if !schema.is_empty() => format!("{schema}.{}", table.name),
        _ => table.name,
    })
}

/// Build the deterministic policy enforcement audit matrix for a snapshot and
/// dialect.  Native RLS policies are resolved through the explicit
/// attestation; any policy that cannot resolve safely is recorded as
/// `fail_closed` with its reason rather than silently downgraded.
pub fn build_policy_audit_matrix(
    snapshot: &SemanticCatalogSnapshot,
    dialect: Dialect,
    attestation: Option<&NativeRlsAttestation>,
) -> PolicyAuditMatrix {
    let mut entries = Vec::new();
    for policy in snapshot.policies.values() {
        let mask_kind = policy.mask.as_ref().map(|mask| mask.kind().to_string());
        let mut effective_lane = None;
        let mut attested = false;
        let mut fail_closed = false;
        let mut reason = None;
        if policy.lane == Some(RlsLane::NativeRls) {
            match resolve_rls_lane(dialect, Some(RlsLane::NativeRls), true) {
                Err(error) => {
                    fail_closed = true;
                    reason = Some(error.message);
                }
                Ok(_) => {
                    match policy_resource_physical_relation(snapshot, &policy.resource, dialect) {
                        Ok(relation) => {
                            match resolve_policy_rls_lane_report(
                                dialect,
                                policy,
                                &relation,
                                attestation,
                            ) {
                                Ok(report) => {
                                    effective_lane = Some(report.resolved_lane);
                                    attested = report.attested;
                                }
                                Err(error) => {
                                    fail_closed = true;
                                    reason = Some(error.message);
                                }
                            }
                        }
                        Err(message) => {
                            fail_closed = true;
                            reason = Some(message);
                        }
                    }
                }
            }
        } else {
            match resolve_rls_lane(dialect, policy.lane, false) {
                Ok(lane) => effective_lane = Some(lane),
                Err(error) => {
                    fail_closed = true;
                    reason = Some(error.message);
                }
            }
        }
        entries.push(PolicyAuditEntry {
            policy_id: policy.id.clone(),
            resource: policy.resource.clone(),
            effect: policy.effect,
            actions: policy.actions.clone(),
            roles: policy.roles.clone(),
            fields: policy.fields.clone(),
            has_condition: policy.condition.is_some(),
            mask_kind,
            requested_lane: policy.lane,
            effective_lane,
            attested,
            fail_closed,
            reason,
            provenance: policy.provenance.clone(),
        });
    }
    entries.sort_by(|a, b| a.policy_id.cmp(&b.policy_id));
    let semantic_filter_count = entries
        .iter()
        .filter(|entry| entry.effective_lane == Some(RlsLane::SemanticFilter))
        .count();
    let native_rls_count = entries
        .iter()
        .filter(|entry| entry.effective_lane == Some(RlsLane::NativeRls))
        .count();
    let fail_closed_count = entries.iter().filter(|entry| entry.fail_closed).count();
    let masked_count = entries
        .iter()
        .filter(|entry| entry.mask_kind.is_some())
        .count();
    let row_condition_count = entries.iter().filter(|entry| entry.has_condition).count();
    let field_policy_count = entries
        .iter()
        .filter(|entry| !entry.fields.is_empty())
        .count();
    PolicyAuditMatrix {
        snapshot_id: snapshot.snapshot_id.clone(),
        dialect,
        entries,
        semantic_filter_count,
        native_rls_count,
        fail_closed_count,
        masked_count,
        row_condition_count,
        field_policy_count,
        lanes: rls_lane_matrix(),
    }
}

/// One applied field mask recorded for runtime/emission provenance.
/// One applied field mask recorded for runtime/emission provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldMaskApplication {
    pub field_id: String,
    pub policy_id: String,
    pub kind: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyEffect {
    #[default]
    Allow,
    Deny,
}

/// Field / row access policy contract (not physical GRANT/RLS DDL).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyDef {
    pub id: String,
    pub resource: String,
    #[serde(default)]
    pub fields: Vec<String>,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default)]
    pub effect: PolicyEffect,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub condition: Option<SemanticExpr>,
    /// Optional read-output masking rule (only on allow read policies).
    #[serde(default)]
    pub mask: Option<FieldMaskDef>,
    /// Optional row-policy enforcement lane; defaults to semantic_filter.
    #[serde(default)]
    pub lane: Option<RlsLane>,
    /// Owning extension id when this policy was declared inside an Extension
    /// extension policy block (restricted to that extension's own fields).
    #[serde(default)]
    pub extension_id: Option<String>,
    #[serde(default)]
    pub provenance: Vec<String>,
}

/// Caller/runtime access context used when lowering policy checks and row
/// filters.  Roles are matched case-insensitively; an empty role set still
/// permits policies whose `roles` list is empty (public policies).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SemanticAccessContext {
    #[serde(default)]
    pub roles: BTreeSet<String>,
    #[serde(default)]
    pub principal: Option<String>,
}

impl SemanticAccessContext {
    pub fn with_roles<I, S>(roles: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            roles: roles.into_iter().map(Into::into).collect(),
            principal: None,
        }
    }

    pub fn has_role(&self, role: &str) -> bool {
        self.roles
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(role))
    }
}

/// Lifecycle state of a BO View / aggregate draft transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftStatus {
    /// Mutable draft; fields/members may be changed under write policies.
    Open,
    /// Validated immutable candidate ready for commit or discard.
    Validated,
    /// Committed terminal state; changes were applied atomically.
    Committed,
    /// Discarded terminal state; no changes were applied.
    Discarded,
}

impl DraftStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Committed | Self::Discarded)
    }

    pub fn is_mutable(self) -> bool {
        matches!(self, Self::Open)
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Open, Self::Validated)
                | (Self::Open, Self::Discarded)
                | (Self::Validated, Self::Committed)
                | (Self::Validated, Self::Discarded)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftAction {
    Read,
    Write,
}

/// Policy decision attached to draft reads/writes for auditability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftPolicyDecision {
    pub action: DraftAction,
    pub allowed: bool,
    #[serde(default)]
    pub denied_fields: Vec<String>,
    pub row_allowed: bool,
    #[serde(default)]
    pub reasons: Vec<String>,
}

/// Aggregate-instance transaction boundary for a draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftTransactionBoundary {
    pub draft_id: String,
    pub aggregate_id: String,
    pub root_entity: String,
    pub root_record_key: String,
    pub snapshot_id: String,
    pub base_revision: u64,
    #[serde(default)]
    pub member_entities: Vec<String>,
    pub status: DraftStatus,
}

/// Explicit recovery policy used when opening a persistent draft store whose
/// persisted drafts were created under a different semantic snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftStoreRecoveryPolicy {
    /// Fail closed when persisted state targets another snapshot.
    FailOnSnapshotMismatch,
    /// Explicitly discard non-terminal drafts bound to other snapshots and
    /// rebind the store header to the supplied snapshot.
    DiscardIncompatibleDrafts,
}

impl DraftStoreRecoveryPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FailOnSnapshotMismatch => "fail_on_snapshot_mismatch",
            Self::DiscardIncompatibleDrafts => "discard_incompatible_drafts",
        }
    }
}

/// Observable status of a persistent draft store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftStoreStatus {
    pub snapshot_id: String,
    pub store_revision: u64,
    pub active_draft_count: usize,
    pub terminal_draft_count: usize,
    pub committed_aggregate_count: usize,
}

/// Result of opening/recovering a persistent draft store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftStoreRecoveryReport {
    pub policy: DraftStoreRecoveryPolicy,
    pub snapshot_id: String,
    pub store_revision: u64,
    pub active_draft_count: usize,
    pub terminal_draft_count: usize,
    pub committed_aggregate_count: usize,
    pub removed_temp_files: usize,
    pub stale_lock_recovered: bool,
    pub incompatible_drafts_discarded: usize,
}

/// Materialized BO View row returned by a draft/committed view read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DraftViewRow {
    pub view_id: String,
    pub aggregate_id: String,
    pub record_key: String,
    pub values: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub masks: Vec<FieldMaskApplication>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PackageDependency {
    pub id: String,
    #[serde(default)]
    pub version: Option<String>,
}

/// Logical extension table contributed by a package.  It is never an implicit
/// physical table: physical mapping lives in Binding target `extension_table:<id>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionTableDef {
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub fields: Vec<SemanticFieldDef>,
    #[serde(default)]
    pub provenance: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedExtensionTableColumn {
    pub field_id: String,
    pub logical_name: String,
    #[serde(default)]
    pub physical_column: Option<String>,
    pub type_name: String,
    pub nullable: bool,
    pub writable: bool,
    pub sensitive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedExtensionTable {
    pub id: String,
    #[serde(default)]
    pub binding_id: Option<String>,
    #[serde(default)]
    pub physical_relation: Option<TableName>,
    #[serde(default)]
    pub columns: Vec<ResolvedExtensionTableColumn>,
    #[serde(default)]
    pub provenance: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleSeverity {
    #[default]
    Error,
    Warning,
    Info,
}

/// Evaluation phase of a business-object rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RulePhase {
    /// Checked before write/action execution.
    PreWrite,
    /// Checked after declarative actions/handler patches.
    PostWrite,
    /// Invariant checked in both pre-write and post-write phases.
    #[default]
    Invariant,
}

impl RulePhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreWrite => "pre_write",
            Self::PostWrite => "post_write",
            Self::Invariant => "invariant",
        }
    }

    pub const fn applies_pre_write(self) -> bool {
        matches!(self, Self::PreWrite | Self::Invariant)
    }

    pub const fn applies_post_write(self) -> bool {
        matches!(self, Self::PostWrite | Self::Invariant)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticRuleDef {
    pub id: String,
    pub target: String,
    #[serde(default)]
    pub when: Option<SemanticExpr>,
    pub condition: SemanticExpr,
    #[serde(default)]
    pub phase: RulePhase,
    #[serde(default)]
    pub severity: RuleSeverity,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default)]
    pub provenance: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActionEffect {
    Reject {
        #[serde(default)]
        message: Option<String>,
    },
    SetField {
        field: String,
        value: SemanticExpr,
    },
    EmitEvent {
        event: String,
        #[serde(default)]
        payload: BTreeMap<String, SemanticExpr>,
    },
    /// Invoke an externally injected [`ActionHandlerProvider`] by name with
    /// structured TR expression inputs (never raw SQL).
    InvokeHandler {
        handler: String,
        #[serde(default)]
        input: BTreeMap<String, SemanticExpr>,
    },
}

impl ActionEffect {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Reject { .. } => "reject",
            Self::SetField { .. } => "set_field",
            Self::EmitEvent { .. } => "emit_event",
            Self::InvokeHandler { .. } => "invoke_handler",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticActionDef {
    pub id: String,
    pub target: String,
    #[serde(default)]
    pub when: Option<SemanticExpr>,
    pub effect: ActionEffect,
    #[serde(default)]
    pub provenance: Vec<String>,
}

/// Structured invocation passed to an injectable action handler provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionHandlerInvocation {
    pub action_id: String,
    pub handler: String,
    pub target: String,
    pub object_id: String,
    #[serde(default)]
    pub input: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub record: BTreeMap<String, serde_json::Value>,
}

/// Event emitted by an action handler outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionHandlerEvent {
    pub event: String,
    #[serde(default)]
    pub payload: BTreeMap<String, serde_json::Value>,
}

/// Structured outcome returned by an injectable action handler.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ActionHandlerOutcome {
    /// Field patches (canonical or logical field names resolved by runtime).
    #[serde(default)]
    pub fields: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub events: Vec<ActionHandlerEvent>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub payload: BTreeMap<String, serde_json::Value>,
}

/// Injectible external action handler extension point.
pub trait ActionHandlerProvider: Send + Sync {
    fn invoke(&self, invocation: &ActionHandlerInvocation) -> MetaResult<ActionHandlerOutcome>;
}

/// One named state of a BO state machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateDef {
    pub name: String,
    #[serde(default)]
    pub terminal: bool,
}

fn default_approval_count() -> u32 {
    1
}

/// Approval requirement attached to a state transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateApprovalDef {
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default = "default_approval_count")]
    pub approvals_required: u32,
    /// Optional state to move to when an approver rejects the request.
    #[serde(default)]
    pub reject_to: Option<String>,
}

/// One allowed state transition with optional guard, actions and approval gate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateTransitionDef {
    pub id: String,
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub guard: Option<SemanticExpr>,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default)]
    pub approval: Option<StateApprovalDef>,
}

/// Declarative BO state machine / approval flow bound to a target entity state
/// field.  Runtime transition validation updates the field and records audit
/// events; no physical DDL is implied.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateMachineDef {
    pub id: String,
    pub target: String,
    pub field: String,
    pub initial: String,
    #[serde(default)]
    pub states: Vec<StateDef>,
    #[serde(default)]
    pub transitions: Vec<StateTransitionDef>,
    #[serde(default)]
    pub provenance: Vec<String>,
}

/// Business object / extension package manifest grouping semantic declarations
/// and declaring package-owned extension tables, rules and actions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackageDef {
    pub id: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub namespace: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub dependencies: Vec<PackageDependency>,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub views: Vec<String>,
    #[serde(default)]
    pub bindings: Vec<String>,
    #[serde(default)]
    pub policies: Vec<String>,
    #[serde(default)]
    pub types: Vec<String>,
    #[serde(default)]
    pub extension_tables: Vec<String>,
    #[serde(default)]
    pub rules: Vec<String>,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default)]
    pub provenance: Vec<String>,
}

impl PackageDef {
    pub fn package_ref(&self) -> String {
        format!("package:{}", self.id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticDmlKind {
    Insert,
    Update,
    Delete,
}

/// Field/row policy decision recorded for an INSERT/UPDATE/DELETE execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DmlPolicyDecision {
    pub kind: SemanticDmlKind,
    pub target: String,
    pub allowed: bool,
    #[serde(default)]
    pub denied_fields: Vec<String>,
    #[serde(default)]
    pub matched_rows: usize,
    #[serde(default)]
    pub affected_rows: usize,
    #[serde(default)]
    pub skipped_rows: usize,
    #[serde(default)]
    pub reasons: Vec<String>,
}

/// Mutations accepted by the aggregate write/transaction contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AggregateMutationKind {
    Upsert,
    Delete,
}

impl AggregateMutationKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            AggregateMutationKind::Upsert => "upsert",
            AggregateMutationKind::Delete => "delete",
        }
    }
}

/// One explicit aggregate-instance write request (root + owned members).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AggregateWriteRequest {
    pub aggregate_id: String,
    pub root_record_key: String,
    /// Optimistic concurrency precondition: `None` means insert-only
    /// (revision 0); `Some(n)` requires current revision `n`.
    #[serde(default)]
    pub expected_revision: Option<u64>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    pub kind: AggregateMutationKind,
    #[serde(default)]
    pub root: BTreeMap<String, serde_json::Value>,
    /// Member entity reference -> member record key -> field id -> value.
    #[serde(default)]
    pub members: BTreeMap<String, BTreeMap<String, BTreeMap<String, serde_json::Value>>>,
}

/// Receipt returned for one committed (or idempotently replayed) aggregate write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AggregateWriteReceipt {
    pub aggregate_id: String,
    pub root_record_key: String,
    pub kind: AggregateMutationKind,
    pub snapshot_id: String,
    pub revision: u64,
    #[serde(default)]
    pub previous_revision: Option<u64>,
    #[serde(default)]
    pub replayed: bool,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub outbox_event_ids: Vec<String>,
    #[serde(default)]
    pub request_digest: String,
}

/// Transactional outbox event produced by an aggregate write.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutboxEvent {
    pub id: String,
    pub aggregate_id: String,
    pub root_record_key: String,
    pub event_type: String,
    pub revision: u64,
    pub snapshot_id: String,
    #[serde(default)]
    pub payload: BTreeMap<String, serde_json::Value>,
}

/// Localized label lookup with deterministic fallback: exact locale, base
/// language, explicit fallback label, English locale, first sorted locale.
pub fn resolve_localized_label(
    labels: &BTreeMap<String, String>,
    fallback: Option<&str>,
    locale: &str,
) -> Option<String> {
    let requested = locale.trim();
    if !requested.is_empty() {
        if let Some(value) = labels
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(requested))
            .map(|(_, value)| value.clone())
        {
            return Some(value);
        }
        let requested_base = requested
            .split(['-', '_'])
            .next()
            .unwrap_or(requested)
            .to_ascii_lowercase();
        if !requested_base.is_empty() {
            if let Some(value) = labels
                .iter()
                .filter(|(key, _)| {
                    key.split(['-', '_'])
                        .next()
                        .is_some_and(|base| base.eq_ignore_ascii_case(&requested_base))
                })
                .min_by(|(left, _), (right, _)| left.cmp(right))
                .map(|(_, value)| value.clone())
            {
                return Some(value);
            }
        }
    }
    if let Some(fallback) = fallback.map(str::trim).filter(|value| !value.is_empty()) {
        return Some(fallback.to_string());
    }
    if let Some(value) = labels
        .iter()
        .filter(|(key, _)| {
            key.eq_ignore_ascii_case("en")
                || key
                    .split(['-', '_'])
                    .next()
                    .is_some_and(|base| base.eq_ignore_ascii_case("en"))
        })
        .min_by(|(left, _), (right, _)| left.cmp(right))
        .map(|(_, value)| value.clone())
    {
        return Some(value);
    }
    labels.values().next().cloned()
}

/// Structured field value constraint (enum/range/currency/unit).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FieldConstraint {
    Enum {
        values: Vec<String>,
    },
    Range {
        #[serde(default)]
        min: Option<f64>,
        #[serde(default)]
        max: Option<f64>,
        #[serde(default)]
        exclusive_min: bool,
        #[serde(default)]
        exclusive_max: bool,
    },
    Currency {
        precision: u32,
        scale: u32,
        #[serde(default)]
        currencies: Vec<String>,
        currency_field: String,
    },
    Unit {
        allowed_units: Vec<String>,
        unit_field: String,
    },
}

impl FieldConstraint {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Enum { .. } => "enum",
            Self::Range { .. } => "range",
            Self::Currency { .. } => "currency",
            Self::Unit { .. } => "unit",
        }
    }
}

/// Cross-field record constraint evaluated against a complete entity record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrossFieldConstraint {
    pub id: String,
    pub condition: SemanticExpr,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
}

/// One dictionary item (code table entry) with localized labels and hierarchy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DictionaryItemDef {
    pub code: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub attributes: BTreeMap<String, serde_json::Value>,
}

impl DictionaryItemDef {
    pub fn localized_label(&self, locale: &str) -> Option<String> {
        resolve_localized_label(&self.labels, self.label.as_deref(), locale)
    }
}

/// Declarative dictionary / code table business object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DictionaryDef {
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub items: Vec<DictionaryItemDef>,
    #[serde(default)]
    pub provenance: Vec<String>,
}

impl DictionaryDef {
    pub fn dictionary_ref(&self) -> String {
        format!("dictionary:{}", self.id)
    }

    pub fn item(&self, code: &str) -> Option<&DictionaryItemDef> {
        self.items
            .iter()
            .find(|item| item.code.eq_ignore_ascii_case(code))
    }

    pub fn enabled_items(&self) -> Vec<&DictionaryItemDef> {
        let mut items: Vec<&DictionaryItemDef> = self
            .items
            .iter()
            .filter(|item| item.enabled)
            .collect();
        items.sort_by(|left, right| {
            (left.sort_order, left.code.as_str()).cmp(&(right.sort_order, right.code.as_str()))
        });
        items
    }

    pub fn localized_label(&self, locale: &str) -> Option<String> {
        resolve_localized_label(&self.labels, self.label.as_deref(), locale)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticTypeForm {
    #[default]
    Scalar,
    Struct,
    Enum,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticTypeField {
    pub id: String,
    #[serde(rename = "type")]
    pub type_name: String,
    #[serde(default = "default_true")]
    pub nullable: bool,
}

/// Reusable logical type declaration (not a physical database type).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticTypeDef {
    pub id: String,
    #[serde(default)]
    pub form: SemanticTypeForm,
    #[serde(default)]
    pub fields: Vec<SemanticTypeField>,
    #[serde(default)]
    pub variants: Vec<String>,
    #[serde(default)]
    pub provenance: Vec<String>,
}

/// Immutable compiled semantic catalog snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticCatalogSnapshot {
    #[serde(default = "default_api_version")]
    pub api_version: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub snapshot_id: String,
    #[serde(default)]
    pub content_hash: String,
    #[serde(default)]
    pub entities: BTreeMap<String, EntityDef>,
    #[serde(default)]
    pub aggregates: BTreeMap<String, AggregateDef>,
    #[serde(default)]
    pub views: BTreeMap<String, ViewDef>,
    #[serde(default)]
    pub extensions: BTreeMap<String, ExtensionDef>,
    #[serde(default)]
    pub bindings: BTreeMap<String, BindingDef>,
    #[serde(default)]
    pub policies: BTreeMap<String, PolicyDef>,
    #[serde(default)]
    pub types: BTreeMap<String, SemanticTypeDef>,
    #[serde(default)]
    pub dictionaries: BTreeMap<String, DictionaryDef>,
    #[serde(default)]
    pub packages: BTreeMap<String, PackageDef>,
    #[serde(default)]
    pub extension_tables: BTreeMap<String, ExtensionTableDef>,
    #[serde(default)]
    pub rules: BTreeMap<String, SemanticRuleDef>,
    #[serde(default)]
    pub actions: BTreeMap<String, SemanticActionDef>,
    #[serde(default)]
    pub state_machines: BTreeMap<String, StateMachineDef>,
    /// Declared full-text search indexes over semantic entities/views.
    #[serde(default)]
    pub search_indexes: BTreeMap<String, crate::search::SearchIndexDef>,
    /// Provenance sources per semantic declaration id.
    #[serde(default)]
    pub provenance: BTreeMap<String, Vec<String>>,
}

fn default_api_version() -> String {
    SEMANTIC_API_VERSION.to_string()
}

impl Default for SemanticCatalogSnapshot {
    fn default() -> Self {
        Self {
            api_version: default_api_version(),
            scope: String::new(),
            snapshot_id: String::new(),
            content_hash: String::new(),
            entities: BTreeMap::new(),
            aggregates: BTreeMap::new(),
            views: BTreeMap::new(),
            extensions: BTreeMap::new(),
            bindings: BTreeMap::new(),
            policies: BTreeMap::new(),
            types: BTreeMap::new(),
            dictionaries: BTreeMap::new(),
            packages: BTreeMap::new(),
            extension_tables: BTreeMap::new(),
            rules: BTreeMap::new(),
            actions: BTreeMap::new(),
            state_machines: BTreeMap::new(),
            search_indexes: BTreeMap::new(),
            provenance: BTreeMap::new(),
        }
    }
}

/// The kind of semantic object resolved for a logical table name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticObjectKind {
    Entity,
    View,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedColumnKind {
    Base,
    Extension,
    Derived,
    View,
    /// A member-collection field expanded through a left join on the view.
    Collection,
}

/// Resolved join plan attached to a column sourced from an extension table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedColumnJoin {
    pub join_id: String,
    /// Parent resolved join id whose relation supplies `on.left`; `None`
    /// means the base scan relation.
    #[serde(default)]
    pub parent: Option<String>,
    pub relation: TableName,
    #[serde(default)]
    pub kind: BindingJoinKind,
    #[serde(default)]
    pub on: Vec<BindingJoinColumnPair>,
}

/// One resolved leaf/intermediate member of a composite struct field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedCompositeMember {
    pub field_id: String,
    #[serde(default)]
    pub type_name: String,
    #[serde(default)]
    pub nullable: bool,
    /// Leaf physical column (None for intermediate struct members).
    #[serde(default)]
    pub physical_column: Option<String>,
    /// Full JSON path relative to the physical column root.
    #[serde(default)]
    pub json_path: Option<String>,
    #[serde(default)]
    pub join: Option<ResolvedColumnJoin>,
    #[serde(default)]
    pub members: BTreeMap<String, ResolvedCompositeMember>,
}

/// One resolved field column exposed to the query binder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedSemanticColumn {
    pub field_id: String,
    pub logical_name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub physical_column: Option<String>,
    /// Structured expression for derived fields or Binding `expr` mappings.
    #[serde(default)]
    pub expr: Option<SemanticExpr>,
    /// Optional JSON path extracted from `physical_column`.
    #[serde(default)]
    pub json_path: Option<String>,
    /// Optional resolved extension-table join; when present, `physical_column`
    /// is a column on the joined relation.
    #[serde(default)]
    pub join: Option<ResolvedColumnJoin>,
    /// Full ordered join chain for nested collection/joined columns (empty
    /// for ordinary single-join fields).
    #[serde(default)]
    pub join_chain: Vec<ResolvedColumnJoin>,
    /// Recursive composite member bindings for struct-typed fields.
    #[serde(default)]
    pub members: BTreeMap<String, ResolvedCompositeMember>,
    #[serde(default)]
    pub type_name: String,
    pub kind: ResolvedColumnKind,
    #[serde(default)]
    pub writable: bool,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default)]
    pub extension_id: Option<String>,
    /// Field-group id when this mapping came from a group-level Binding map.
    #[serde(default)]
    pub field_group_id: Option<String>,
    /// Extension owning the field group (provenance pair with `field_group_id`).
    #[serde(default)]
    pub field_group_extension_id: Option<String>,
    /// True when the owning extension/field is declared deprecated.
    #[serde(default)]
    pub deprecated: bool,
}

impl ResolvedSemanticColumn {
    pub fn matches_name(&self, name: &str) -> bool {
        self.field_id.eq_ignore_ascii_case(name)
            || self.logical_name.eq_ignore_ascii_case(name)
            || self.aliases.iter().any(|a| a.eq_ignore_ascii_case(name))
    }
}

/// One resolved member field exposed when a view expands a collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedSemanticCollectionColumn {
    pub field_id: String,
    pub logical_name: String,
    #[serde(default)]
    pub physical_column: String,
    #[serde(default)]
    pub type_name: String,
    #[serde(default)]
    pub nullable: bool,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default)]
    pub writable: bool,
    #[serde(default)]
    pub extension_id: Option<String>,
}

/// One hop of a root-to-member aggregate relation path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedCollectionHop {
    /// Canonical member collection name for this hop.
    pub collection: String,
    /// Owning member entity reference.
    pub member_entity: String,
    #[serde(default)]
    pub binding_id: Option<String>,
    pub physical_relation: TableName,
    /// Member-side physical join columns, in join-pair order.
    #[serde(default)]
    pub member_columns: Vec<String>,
    /// Parent-side canonical field references (root for hop 0, previous member
    /// entity for deeper hops).
    #[serde(default)]
    pub parent_fields: Vec<String>,
    /// Parent-side physical join columns aligned with `member_columns`.
    #[serde(default)]
    pub parent_columns: Vec<String>,
}

/// One owned aggregate member collection resolved for a view's
/// `count(collection)` expressions and collection-field expansion joins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedSemanticCollection {
    pub name: String,
    /// Owning member entity reference (e.g. `entity:sales.order_line`).
    pub member_entity: String,
    #[serde(default)]
    pub binding_id: Option<String>,
    pub physical_relation: TableName,
    /// Member-side physical join columns, in join-pair order.
    #[serde(default)]
    pub member_columns: Vec<String>,
    /// Root-side canonical field references (`entity:<root>#<field-id>`).
    #[serde(default)]
    pub parent_fields: Vec<String>,
    /// Root-side physical join columns aligned with `member_columns`.
    #[serde(default)]
    pub parent_columns: Vec<String>,
    /// Full root-to-member relation path; single-hop collections contain one
    /// entry matching the legacy fields above.
    #[serde(default)]
    pub hops: Vec<ResolvedCollectionHop>,
    /// Plain physical member fields available for view expansion.
    #[serde(default)]
    pub columns: Vec<ResolvedSemanticCollectionColumn>,
}

/// Result of resolving a logical relation name through the semantic layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedSemanticRelation {
    pub snapshot_id: String,
    pub object_id: String,
    pub object_kind: SemanticObjectKind,
    pub logical_name: String,
    #[serde(default)]
    pub binding_id: Option<String>,
    pub physical_relation: TableName,
    #[serde(default)]
    pub columns: Vec<ResolvedSemanticColumn>,
    #[serde(default)]
    pub collections: Vec<ResolvedSemanticCollection>,
    #[serde(default)]
    pub field_groups: Vec<ResolvedFieldGroup>,
    /// Binding scope that matched this resolution (dialect/deployment/tenant).
    #[serde(default)]
    pub binding_scope: Option<BindingScope>,
    /// Policies attached to the resolved resource (entity/view/root aggregate)
    /// evaluated by binder/lowering for field visibility and row filtering.
    #[serde(default)]
    pub policies: Vec<PolicyDef>,
    #[serde(default)]
    pub versioning: RecordVersioning,
}

fn parse_view_collection_path(path: &str, collections: &[String]) -> Option<(String, String)> {
    let (collection, field) = path.split_once('.')?;
    if collection.is_empty()
        || collection.contains(':')
        || path.starts_with("entity:")
        || path.starts_with("extension:")
        || path.starts_with("view:")
    {
        return None;
    }
    if collections
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(collection))
    {
        Some((collection.to_string(), field.to_string()))
    } else {
        None
    }
}

fn collection_column_excluded(
    view: &ViewDef,
    collection: &str,
    column: &ResolvedSemanticCollectionColumn,
) -> bool {
    view.exclude.iter().any(|excluded| {
        let trimmed = excluded.trim();
        if trimmed == "*" {
            return false;
        }
        if let Some((excluded_collection, field)) = trimmed.split_once('.') {
            if excluded_collection.eq_ignore_ascii_case(collection) {
                return field == "*"
                    || field.eq_ignore_ascii_case(&column.field_id)
                    || field.eq_ignore_ascii_case(&column.logical_name);
            }
        }
        let qualified_id = format!("{}.{}", collection, column.field_id);
        let qualified_name = format!("{}.{}", collection, column.logical_name);
        trimmed.eq_ignore_ascii_case(&qualified_id)
            || trimmed.eq_ignore_ascii_case(&qualified_name)
    })
}

fn register_view_column(
    view_id: &str,
    resolved: &mut ResolvedSemanticRelation,
    used_names: &mut BTreeSet<String>,
    column: ResolvedSemanticColumn,
) -> MetaResult<()> {
    let mut own_names = BTreeSet::new();
    for name in std::iter::once(column.field_id.as_str())
        .chain(std::iter::once(column.logical_name.as_str()))
        .chain(column.aliases.iter().map(String::as_str))
    {
        let lower = name.to_ascii_lowercase();
        if !own_names.insert(lower.clone()) {
            continue;
        }
        if !used_names.insert(lower) {
            return Err(MetaError::new(format!(
                "view `{view_id}` expanded column name `{name}` collides; use an explicit `as` alias or `exclude`"
            )));
        }
    }
    resolved.columns.push(column);
    Ok(())
}

impl ResolvedSemanticRelation {
    pub fn column(&self, name: &str) -> Option<&ResolvedSemanticColumn> {
        self.columns.iter().find(|col| col.matches_name(name))
    }

    fn physical_observation(
        &self,
        observability: &dyn ObservabilityProvider,
    ) -> Option<RelationObservation> {
        let object = ObjectName::from_table_name(&self.physical_relation);
        if let Some(observation) = observability.relation(&object) {
            return Some(observation);
        }
        // Unqualified bindings match a unique schema-qualified relation
        // observation by table name (e.g. embedded runtime `main.orders`).
        if self.physical_relation.schema.is_none() {
            let mut matches: Vec<RelationObservation> = observability
                .relations()
                .into_iter()
                .filter(|observation| {
                    observation
                        .relation
                        .name
                        .eq_ignore_ascii_case(&self.physical_relation.name)
                })
                .collect();
            if matches.len() == 1 {
                return matches.pop();
            }
        }
        None
    }

    /// Resolve Entity/View runtime statistics from the injected
    /// `ObservabilityProvider`.  Missing observations yield `usable = false`;
    /// staleness and row estimates are preserved with provenance/epoch.
    pub fn statistics(
        &self,
        observability: &dyn ObservabilityProvider,
        staleness_threshold: f64,
    ) -> ResolvedSemanticStatistics {
        let threshold = if staleness_threshold.is_finite() && staleness_threshold >= 0.0 {
            staleness_threshold
        } else {
            dendro_ir::observe::DEFAULT_STATS_STALENESS_THRESHOLD
        };
        let observability_epoch = observability.epoch();
        match self.physical_observation(observability) {
            Some(observation) => {
                let estimated_rows = observation.estimated_rows;
                let live_rows = observation.live_rows;
                let stats_freshness = match observation.stats_freshness {
                    Some(freshness) => Some(StatsFreshness::new(
                        freshness.collected_rows,
                        freshness.current_rows,
                        threshold,
                    )),
                    None => match (estimated_rows, live_rows) {
                        (Some(estimated), Some(live)) => Some(StatsFreshness::new(
                            estimated,
                            live,
                            threshold,
                        )),
                        _ => None,
                    },
                };
                let stale = stats_freshness.is_some_and(|freshness| freshness.stale());
                let usable = estimated_rows.or(live_rows).is_some() && !stale;
                ResolvedSemanticStatistics {
                    snapshot_id: self.snapshot_id.clone(),
                    object_id: self.object_id.clone(),
                    object_kind: self.object_kind,
                    logical_name: self.logical_name.clone(),
                    physical_relation: self.physical_relation.clone(),
                    observability_epoch,
                    estimated_rows,
                    live_rows,
                    stats_freshness,
                    stale,
                    usable,
                    source: Some("observability".to_string()),
                }
            }
            None => ResolvedSemanticStatistics {
                snapshot_id: self.snapshot_id.clone(),
                object_id: self.object_id.clone(),
                object_kind: self.object_kind,
                logical_name: self.logical_name.clone(),
                physical_relation: self.physical_relation.clone(),
                observability_epoch,
                estimated_rows: None,
                live_rows: None,
                stats_freshness: None,
                stale: false,
                usable: false,
                source: None,
            },
        }
    }
}

fn bare_entity_id(reference: &str) -> &str {
    reference
        .strip_prefix("entity:")
        .or_else(|| reference.strip_prefix("aggregate:"))
        .unwrap_or(reference)
}

fn bare_view_id(reference: &str) -> &str {
    reference.strip_prefix("view:").unwrap_or(reference)
}

fn bare_binding_id(reference: &str) -> &str {
    reference.strip_prefix("binding:").unwrap_or(reference)
}

fn sql_name_matches(id: &str, query: &str) -> bool {
    let id_lower = id.to_ascii_lowercase();
    let normalized_id = id_lower.replace('.', "_");
    let last = id_lower.rsplit('.').next().unwrap_or(&id_lower);
    let query_lower = query.to_ascii_lowercase();
    let query_unqualified = query_lower.rsplit('.').next().unwrap_or(&query_lower);
    id_lower == query_lower
        || normalized_id == query_unqualified
        || last == query_unqualified
}

impl SemanticCatalogSnapshot {
    pub fn entity(&self, reference: &str) -> Option<&EntityDef> {
        self.entities.get(bare_entity_id(reference))
    }

    pub fn aggregate(&self, reference: &str) -> Option<&AggregateDef> {
        self.aggregates
            .get(reference.strip_prefix("aggregate:").unwrap_or(reference))
    }

    pub fn view(&self, reference: &str) -> Option<&ViewDef> {
        self.views.get(bare_view_id(reference))
    }

    pub fn binding(&self, reference: &str) -> Option<&BindingDef> {
        self.bindings.get(bare_binding_id(reference))
    }

    pub fn package(&self, reference: &str) -> Option<&PackageDef> {
        let id = reference
            .strip_prefix("package:")
            .or_else(|| reference.strip_prefix("extension_package:"))
            .unwrap_or(reference);
        self.packages.get(id)
    }

    pub fn extension_table(&self, reference: &str) -> Option<&ExtensionTableDef> {
        let id = reference
            .strip_prefix("extension_table:")
            .or_else(|| reference.strip_prefix("table:"))
            .unwrap_or(reference);
        self.extension_tables.get(id)
    }

    pub fn rule(&self, reference: &str) -> Option<&SemanticRuleDef> {
        let id = reference.strip_prefix("rule:").unwrap_or(reference);
        self.rules.get(id)
    }

    pub fn dictionary(&self, reference: &str) -> Option<&DictionaryDef> {
        self.dictionaries
            .get(reference.strip_prefix("dictionary:").unwrap_or(reference))
    }

    pub fn state_machine(&self, reference: &str) -> Option<&StateMachineDef> {
        self.state_machines
            .get(reference.strip_prefix("state_machine:").unwrap_or(reference))
    }

    pub fn search_index(&self, reference: &str) -> Option<&crate::search::SearchIndexDef> {
        let id = reference
            .strip_prefix("search_index:")
            .or_else(|| reference.strip_prefix("search:"))
            .unwrap_or(reference);
        self.search_indexes.get(id)
    }

    /// Search indexes targeting a semantic object reference (`entity:<id>` or
    /// `view:<id>`), sorted deterministically by index id.
    pub fn search_indexes_for_target(&self, target: &str) -> Vec<&crate::search::SearchIndexDef> {
        let target = target.trim();
        let mut indexes: Vec<&crate::search::SearchIndexDef> = self
            .search_indexes
            .values()
            .filter(|index| index.target.eq_ignore_ascii_case(target))
            .collect();
        indexes.sort_by(|left, right| left.id.cmp(&right.id));
        indexes
    }

    pub fn action(&self, reference: &str) -> Option<&SemanticActionDef> {
        let id = reference.strip_prefix("action:").unwrap_or(reference);
        self.actions.get(id)
    }

    /// Resolve a logical extension table and its optional dialect binding.
    pub fn resolve_extension_table(
        &self,
        table_id: &str,
        dialect: Dialect,
    ) -> MetaResult<Option<ResolvedExtensionTable>> {
        let table_id = table_id
            .strip_prefix("extension_table:")
            .unwrap_or(table_id);
        let Some(table) = self.extension_tables.get(table_id) else {
            return Ok(None);
        };
        let target = format!("extension_table:{table_id}");
        let mut exact = Vec::new();
        let mut wildcard = Vec::new();
        for binding in self.bindings.values() {
            if binding.target != target {
                continue;
            }
            match binding.scope.dialect {
                Some(scope) if scope == dialect => exact.push(binding),
                None => wildcard.push(binding),
                Some(_) => {}
            }
        }
        let candidates = if !exact.is_empty() { exact } else { wildcard };
        let binding = match candidates.as_slice() {
            [] => None,
            [one] => Some(*one),
            many => {
                return Err(MetaError::new(format!(
                    "ambiguous semantic bindings for {target} dialect {}: {}",
                    dialect.name(),
                    many.iter()
                        .map(|binding| binding.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )))
            }
        };
        let columns = table
            .fields
            .iter()
            .map(|field| {
                let physical_column = binding.and_then(|binding| {
                    binding
                        .fields
                        .get(&field.id)
                        .or_else(|| {
                            binding.fields.iter().find_map(|(name, mapping)| {
                                field
                                    .names()
                                    .any(|candidate| candidate.eq_ignore_ascii_case(name))
                                    .then_some(mapping)
                            })
                        })
                        .and_then(|mapping| mapping.physical_column())
                        .map(str::to_string)
                });
                ResolvedExtensionTableColumn {
                    field_id: field.id.clone(),
                    logical_name: field.exposed_name().to_string(),
                    physical_column,
                    type_name: field.type_name.clone(),
                    nullable: field.nullable,
                    writable: field.writable,
                    sensitive: field.sensitive,
                }
            })
            .collect();
        Ok(Some(ResolvedExtensionTable {
            id: table.id.clone(),
            binding_id: binding.map(|binding| binding.id.clone()),
            physical_relation: binding.map(|binding| binding.relation_table_name()),
            columns,
            provenance: table.provenance.clone(),
        }))
    }

    fn policies_for_resources(&self, resources: &BTreeSet<String>) -> Vec<PolicyDef> {
        let mut policies: Vec<PolicyDef> = self
            .policies
            .values()
            .filter(|policy| resources.contains(&policy.resource))
            .cloned()
            .collect();
        policies.sort_by(|a, b| a.id.cmp(&b.id));
        policies
    }

    /// All owned members of an aggregate, including extension-added members
    /// targeting the aggregate (deterministic sorted by entity ref).
    pub fn aggregate_member_defs(&self, aggregate_id: &str) -> Vec<AggregateMemberDef> {
        let aggregate = self
            .aggregate(aggregate_id)
            .or_else(|| self.aggregates.get(aggregate_id));
        let target = format!("aggregate:{}", bare_entity_id(aggregate_id));
        let mut members = Vec::new();
        if let Some(aggregate) = aggregate {
            members.extend(aggregate.members.iter().cloned());
        }
        for extension in self.extensions.values() {
            if extension.target != target {
                continue;
            }
            for member in &extension.members {
                if !members.iter().any(|existing| existing.entity == member.entity) {
                    members.push(member.clone());
                }
            }
        }
        members.sort_by(|a, b| a.entity.cmp(&b.entity));
        members.dedup_by(|a, b| a.entity == b.entity);
        members
    }

    /// Entity refs writable inside an aggregate-instance draft transaction
    /// (root first, then owned members) or `None` when the aggregate is
    /// unknown.
    pub fn draft_boundary_entities(&self, aggregate_id: &str) -> Option<Vec<String>> {
        let aggregate = self
            .aggregate(aggregate_id)
            .or_else(|| self.aggregates.get(aggregate_id))?;
        let mut entities = vec![aggregate.root.clone()];
        for member in self.aggregate_member_defs(aggregate_id) {
            if !entities.contains(&member.entity) {
                entities.push(member.entity);
            }
        }
        Some(entities)
    }

    /// Look up an entity/extension/view field by id, exposed name or alias.
    pub fn entity_field(&self, entity_id: &str, name_or_id: &str) -> Option<&SemanticFieldDef> {
        self.find_entity_field_def(entity_id, name_or_id)
    }

    /// All fields exposed on an entity: its base fields plus fields from
    /// extensions targeting that entity.
    pub fn entity_fields(&self, entity_id: &str) -> Vec<(&SemanticFieldDef, ResolvedColumnKind)> {
        let target = format!("entity:{}", bare_entity_id(entity_id));
        let mut out = Vec::new();
        if let Some(entity) = self.entity(&target) {
            for field in &entity.fields {
                out.push((field, ResolvedColumnKind::Base));
            }
        }
        for extension in self.extensions.values() {
            if extension.target == target {
                for field in &extension.fields {
                    if field.derived.is_some() {
                        out.push((field, ResolvedColumnKind::Derived));
                    } else {
                        out.push((field, ResolvedColumnKind::Extension));
                    }
                }
            }
        }
        out
    }

    /// Find the effective binding for an entity in the requested dialect.
    pub fn binding_for_entity(
        &self,
        entity_id: &str,
        dialect: Dialect,
    ) -> MetaResult<Option<&BindingDef>> {
        self.binding_for_entity_in_scope(entity_id, &SemanticScopeContext::new(dialect))
    }

    /// Resolve the single most-specific binding matching the runtime scope.
    /// Higher specificity (dialect/deployment/tenant constraints) wins; ties at
    /// the highest specificity are ambiguous and fail closed.
    pub fn binding_for_entity_in_scope(
        &self,
        entity_id: &str,
        scope: &SemanticScopeContext,
    ) -> MetaResult<Option<&BindingDef>> {
        let target = format!("entity:{}", bare_entity_id(entity_id));
        let candidates: Vec<&BindingDef> = self
            .bindings
            .values()
            .filter(|binding| binding.target == target && binding.scope.matches_scope(scope))
            .collect();
        if candidates.is_empty() {
            return Ok(None);
        }
        let max_specificity = candidates
            .iter()
            .map(|binding| binding.scope.specificity())
            .max()
            .unwrap_or(0);
        let top: Vec<&BindingDef> = candidates
            .into_iter()
            .filter(|binding| binding.scope.specificity() == max_specificity)
            .collect();
        match top.as_slice() {
            [one] => Ok(Some(*one)),
            many => Err(MetaError::new(format!(
                "ambiguous semantic bindings for {target} in scope {}: {}",
                scope.describe(),
                many.iter()
                    .map(|binding| binding.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    fn resolve_struct_type(&self, type_name: &str) -> Option<&SemanticTypeDef> {
        let id = type_name
            .trim()
            .strip_prefix("type:")
            .unwrap_or(type_name.trim());
        self.types
            .get(id)
            .filter(|definition| definition.form == SemanticTypeForm::Struct)
    }

    fn resolve_member_join(
        &self,
        binding: &BindingDef,
        mapping: &BindingFieldDef,
        label: &str,
    ) -> MetaResult<Option<ResolvedColumnJoin>> {
        let Some(join_id) = mapping.join.as_deref() else {
            return Ok(None);
        };
        let Some(definition) = binding.joins.get(join_id) else {
            return Err(MetaError::new(format!(
                "{label}: references unknown join `{join_id}`"
            )));
        };
        let has_column = mapping
            .column
            .as_deref()
            .map(str::trim)
            .is_some_and(|column| !column.is_empty());
        if !has_column {
            return Err(MetaError::new(format!(
                "{label}: join mapping requires a column"
            )));
        }
        if definition.relation.trim().is_empty() || definition.on.is_empty() {
            return Err(MetaError::new(format!(
                "{label}: join `{join_id}` requires a relation and non-empty on pairs"
            )));
        }
        if definition
            .on
            .iter()
            .any(|pair| pair.left.trim().is_empty() || pair.right.trim().is_empty())
        {
            return Err(MetaError::new(format!(
                "{label}: join `{join_id}` has an empty join column"
            )));
        }
        Ok(Some(ResolvedColumnJoin {
            join_id: join_id.to_string(),
            parent: definition.parent.clone(),
            relation: definition.relation_table_name(),
            kind: definition.kind,
            on: definition.on.clone(),
        }))
    }

    fn join_json_path_member(base: Option<&str>, member: &str) -> String {
        let mut encoded = String::new();
        let simple = !member.is_empty()
            && member
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
            && member
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
        if simple {
            if let Some(base) = base.filter(|base| !base.is_empty()) {
                encoded.push_str(base);
                encoded.push('.');
            }
            encoded.push_str(member);
            return encoded;
        }
        if let Some(base) = base.filter(|base| !base.is_empty()) {
            encoded.push_str(base);
        }
        encoded.push_str("[\"");
        for ch in member.chars() {
            match ch {
                '\\' => encoded.push_str("\\\\"),
                '"' => encoded.push_str("\\\""),
                _ => encoded.push(ch),
            }
        }
        encoded.push_str("\"]");
        encoded
    }

    fn build_json_composite_members(
        &self,
        type_name: &str,
        column: &str,
        json_path: Option<&str>,
        join: &Option<ResolvedColumnJoin>,
        label: &str,
        depth: usize,
    ) -> MetaResult<BTreeMap<String, ResolvedCompositeMember>> {
        if depth > 32 {
            return Err(MetaError::new(format!(
                "{label}: composite Type nesting exceeds 32 levels"
            )));
        }
        let Some(type_def) = self.resolve_struct_type(type_name) else {
            return Ok(BTreeMap::new());
        };
        let mut out = BTreeMap::new();
        for field in &type_def.fields {
            let member_path = Self::join_json_path_member(json_path, &field.id);
            let child_is_struct = self.resolve_struct_type(&field.type_name).is_some();
            let members = if child_is_struct {
                self.build_json_composite_members(
                    &field.type_name,
                    column,
                    Some(&member_path),
                    join,
                    &format!("{label}.{}", field.id),
                    depth + 1,
                )?
            } else {
                BTreeMap::new()
            };
            out.insert(
                field.id.clone(),
                ResolvedCompositeMember {
                    field_id: field.id.clone(),
                    type_name: field.type_name.clone(),
                    nullable: field.nullable,
                    physical_column: (!child_is_struct).then(|| column.to_string()),
                    json_path: (!child_is_struct).then_some(member_path),
                    join: (!child_is_struct).then(|| join.clone()).flatten(),
                    members,
                },
            );
        }
        Ok(out)
    }

    fn build_mapped_composite_members(
        &self,
        type_name: &str,
        binding: &BindingDef,
        mapping: &BindingFieldDef,
        label: &str,
        depth: usize,
    ) -> MetaResult<BTreeMap<String, ResolvedCompositeMember>> {
        if depth > 32 {
            return Err(MetaError::new(format!(
                "{label}: composite member binding nesting exceeds 32 levels"
            )));
        }
        let Some(type_def) = self.resolve_struct_type(type_name) else {
            return Err(MetaError::new(format!(
                "{label}: type `{type_name}` is not a declared struct Type"
            )));
        };
        for key in mapping.members.keys() {
            if !type_def
                .fields
                .iter()
                .any(|field| field.id.eq_ignore_ascii_case(key))
            {
                return Err(MetaError::new(format!(
                    "{label}: composite type `{}` has no member `{key}`",
                    type_def.id
                )));
            }
        }
        let mut out = BTreeMap::new();
        for field in &type_def.fields {
            let member_mapping = mapping
                .members
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(&field.id))
                .map(|(_, value)| value)
                .ok_or_else(|| {
                    MetaError::new(format!(
                        "{label}: missing binding for composite member `{}`",
                        field.id
                    ))
                })?;
            let member_label = format!("{label}.{}", field.id);
            let is_struct = self.resolve_struct_type(&field.type_name).is_some();
            if !member_mapping.members.is_empty() {
                if !is_struct {
                    return Err(MetaError::new(format!(
                        "{member_label}: `members` binding requires a struct Type, got `{}`",
                        field.type_name
                    )));
                }
                let members = self.build_mapped_composite_members(
                    &field.type_name,
                    binding,
                    member_mapping,
                    &member_label,
                    depth + 1,
                )?;
                out.insert(
                    field.id.clone(),
                    ResolvedCompositeMember {
                        field_id: field.id.clone(),
                        type_name: field.type_name.clone(),
                        nullable: field.nullable,
                        physical_column: None,
                        json_path: None,
                        join: None,
                        members,
                    },
                );
                continue;
            }
            if member_mapping.expr.is_some() {
                return Err(MetaError::new(format!(
                    "{member_label}: composite member binding cannot use `expr`; use column/jsonPath/members"
                )));
            }
            let Some(column) = member_mapping
                .column
                .as_deref()
                .map(str::trim)
                .filter(|column| !column.is_empty())
            else {
                return Err(MetaError::new(format!(
                    "{member_label}: composite member binding needs a column, jsonPath or nested members"
                )));
            };
            let join = self.resolve_member_join(binding, member_mapping, &member_label)?;
            if is_struct {
                let members = self.build_json_composite_members(
                    &field.type_name,
                    column,
                    member_mapping.json_path.as_deref(),
                    &join,
                    &member_label,
                    depth + 1,
                )?;
                out.insert(
                    field.id.clone(),
                    ResolvedCompositeMember {
                        field_id: field.id.clone(),
                        type_name: field.type_name.clone(),
                        nullable: field.nullable,
                        physical_column: None,
                        json_path: None,
                        join: None,
                        members,
                    },
                );
            } else {
                out.insert(
                    field.id.clone(),
                    ResolvedCompositeMember {
                        field_id: field.id.clone(),
                        type_name: field.type_name.clone(),
                        nullable: field.nullable,
                        physical_column: Some(column.to_string()),
                        json_path: member_mapping.json_path.clone(),
                        join,
                        members: BTreeMap::new(),
                    },
                );
            }
        }
        Ok(out)
    }

    fn resolved_field_groups_for_target(
        &self,
        target: &str,
        binding: Option<&BindingDef>,
    ) -> Vec<ResolvedFieldGroup> {
        let mut groups = Vec::new();
        for extension in self.extensions.values() {
            if extension.target != target || extension.is_tombstoned() {
                continue;
            }
            for group in &extension.field_groups {
                let mapped = binding.and_then(|binding| {
                    binding.field_groups.iter().find(|mapping| {
                        mapping.extension_id == extension.id && mapping.group_id == group.id
                    })
                });
                groups.push(ResolvedFieldGroup {
                    extension_id: extension.id.clone(),
                    id: group.id.clone(),
                    fields: group.fields.clone(),
                    binding_id: mapped.map(|_| binding.map(|b| b.id.clone())).flatten(),
                    column: mapped.and_then(|mapping| mapping.column.clone()),
                    json_path: mapped.and_then(|mapping| mapping.json_path.clone()),
                    join: mapped.and_then(|mapping| mapping.join.clone()),
                });
            }
        }
        groups.sort_by(|a, b| {
            (a.extension_id.as_str(), a.id.as_str())
                .cmp(&(b.extension_id.as_str(), b.id.as_str()))
        });
        groups
    }

    fn resolve_entity_relation(
        &self,
        entity: &EntityDef,
        scope: &SemanticScopeContext,
        object_id: String,
        object_kind: SemanticObjectKind,
        logical_name: String,
        all_columns: bool,
    ) -> MetaResult<Option<ResolvedSemanticRelation>> {
        let Some(binding) = self.binding_for_entity_in_scope(&entity.id, scope)? else {
            return Ok(None);
        };
        let mut columns = Vec::new();
        let fields = self.entity_fields(&entity.id);
        for (field, kind) in fields {
            let binding_field = binding.fields.get(&field.id).or_else(|| {
                binding
                    .fields
                    .iter()
                    .find(|(name, _)| field.names().any(|n| n.eq_ignore_ascii_case(name)))
                    .map(|(_, value)| value)
            });
            let group_provenance = binding.field_group_for_field(&field.id);
            let field_group_id = group_provenance.map(|(group, _)| group.group_id.clone());
            let field_group_extension_id =
                group_provenance.map(|(group, _)| group.extension_id.clone());
            let physical_column = binding_field.and_then(|bf| bf.physical_column()).map(str::to_string);
            let json_path = binding_field.and_then(|bf| bf.json_path.clone());
            let expr = if field.derived.is_some() {
                field.derived.clone()
            } else {
                binding_field.and_then(|bf| bf.expr.clone())
            };
            let join = match binding_field.and_then(|bf| bf.join.as_deref()) {
                None => None,
                Some(join_id) => {
                    let Some(def) = binding.joins.get(join_id) else {
                        return Err(MetaError::new(format!(
                            "binding `{}` field `{}` references unknown join `{join_id}`",
                            binding.id, field.id
                        )));
                    };
                    if def.relation.trim().is_empty() || def.on.is_empty() {
                        return Err(MetaError::new(format!(
                            "binding `{}` join `{join_id}` requires a relation and non-empty on pairs",
                            binding.id
                        )));
                    }
                    if def.on.iter().any(|pair| {
                        pair.left.trim().is_empty() || pair.right.trim().is_empty()
                    }) {
                        return Err(MetaError::new(format!(
                            "binding `{}` join `{join_id}` has an empty join column",
                            binding.id
                        )));
                    }
                    if physical_column.is_none() {
                        return Err(MetaError::new(format!(
                            "binding `{}` field `{}` join `{join_id}` requires a column",
                            binding.id, field.id
                        )));
                    }
                    Some(ResolvedColumnJoin {
                        join_id: join_id.to_string(),
                        parent: def.parent.clone(),
                        relation: def.relation_table_name(),
                        kind: def.kind,
                        on: def.on.clone(),
                    })
                }
            };
            let column_kind = if field.derived.is_some() {
                ResolvedColumnKind::Derived
            } else {
                kind
            };
            let members = if field.derived.is_some() || !self.resolve_struct_type(&field.type_name).is_some() {
                BTreeMap::new()
            } else if let Some(mapping) = binding_field {
                let label = format!("binding `{}` field `{}`", binding.id, field.id);
                if !mapping.members.is_empty() {
                    if mapping.column.is_some()
                        || mapping.expr.is_some()
                        || mapping.json_path.is_some()
                        || mapping.join.is_some()
                    {
                        return Err(MetaError::new(format!(
                            "{label}: composite `members` binding cannot combine column/expr/jsonPath/join"
                        )));
                    }
                    self.build_mapped_composite_members(
                        &field.type_name,
                        binding,
                        mapping,
                        &label,
                        0,
                    )?
                } else if mapping.expr.is_none() {
                    if let Some(column) = physical_column.as_deref() {
                        self.build_json_composite_members(
                            &field.type_name,
                            column,
                            json_path.as_deref(),
                            &join,
                            &label,
                            0,
                        )?
                    } else {
                        BTreeMap::new()
                    }
                } else {
                    BTreeMap::new()
                }
            } else {
                BTreeMap::new()
            };
            let has_composite_members = !members.is_empty();
            if !all_columns
                && column_kind != ResolvedColumnKind::Derived
                && physical_column.is_none()
                && expr.is_none()
                && !has_composite_members
            {
                // Missing value source: leave it out for view projection
                // resolution; declarations should have failed validation earlier.
                continue;
            }
            columns.push(ResolvedSemanticColumn {
                field_id: field.id.clone(),
                logical_name: field.exposed_name().to_string(),
                aliases: field.aliases.clone(),
                physical_column,
                expr,
                json_path,
                join,
                join_chain: Vec::new(),
                members,
                type_name: field.type_name.clone(),
                kind: column_kind,
                writable: field.writable,
                sensitive: field.sensitive,
                deprecated: field
                    .extension_id
                    .as_deref()
                    .and_then(|extension_id| self.extensions.get(extension_id))
                    .is_some_and(|extension| extension.is_field_deprecated(&field.id)),
                extension_id: field.extension_id.clone(),
                field_group_id,
                field_group_extension_id,
            });
        }
        let mut resources = BTreeSet::new();
        resources.insert(entity.entity_ref());
        for aggregate in self.aggregates.values() {
            if aggregate.root == entity.entity_ref() {
                resources.insert(aggregate.aggregate_ref());
            }
        }
        let policies = self.policies_for_resources(&resources);
        Ok(Some(ResolvedSemanticRelation {
            snapshot_id: self.snapshot_id.clone(),
            object_id,
            object_kind,
            logical_name,
            binding_id: Some(binding.id.clone()),
            physical_relation: binding.relation_table_name(),
            columns,
            collections: Vec::new(),
            field_groups: self.resolved_field_groups_for_target(
                &entity.entity_ref(),
                Some(binding),
            ),
            binding_scope: Some(binding.scope.clone()),
            policies,
            versioning: entity.versioning,
        }))
    }

    fn find_entity_field_def<'a>(
        &'a self,
        entity_id: &str,
        name: &str,
    ) -> Option<&'a SemanticFieldDef> {
        self.entity_fields(entity_id)
            .into_iter()
            .find(|(field, _)| field.names().any(|n| n.eq_ignore_ascii_case(name)))
            .map(|(field, _)| field)
    }

    fn binding_field_for<'a>(
        binding: &'a BindingDef,
        field: &SemanticFieldDef,
    ) -> Option<&'a BindingFieldDef> {
        binding.fields.get(&field.id).or_else(|| {
            binding
                .fields
                .iter()
                .find(|(name, _)| field.names().any(|n| n.eq_ignore_ascii_case(name)))
                .map(|(_, value)| value)
        })
    }

    fn parse_typed_field_ref<'a>(reference: &'a str) -> Option<(&'a str, &'a str, &'a str)> {
        let (kind, rest) = reference.split_once(':')?;
        let (owner, field) = rest.split_once('#')?;
        if owner.is_empty() || field.is_empty() {
            return None;
        }
        Some((kind, owner, field))
    }

    fn resolve_collection_hop(
        &self,
        label: &str,
        member: &AggregateMemberDef,
        parent_entity_id: &str,
        parent_binding: &BindingDef,
        scope: &SemanticScopeContext,
    ) -> MetaResult<ResolvedCollectionHop> {
        let member_entity_id = member
            .entity
            .strip_prefix("entity:")
            .unwrap_or(&member.entity);
        if !self.entities.contains_key(member_entity_id) {
            return Err(MetaError::new(format!(
                "collection `{label}` member entity `{member_entity_id}` does not exist"
            )));
        }
        let Some(member_binding) = self.binding_for_entity_in_scope(member_entity_id, scope)? else {
            return Err(MetaError::new(format!(
                "collection `{label}` member entity `{member_entity_id}` has no binding for {}",
                scope.missing_binding_label()
            )));
        };
        if member.join.member_fields.is_empty()
            || member.join.member_fields.len() != member.join.parent_fields.len()
        {
            return Err(MetaError::new(format!(
                "collection `{label}` join requires equal non-empty member/parent fields"
            )));
        }
        let mut member_columns = Vec::new();
        let mut parent_fields = Vec::new();
        let mut parent_columns = Vec::new();
        for (member_ref, parent_ref) in member
            .join
            .member_fields
            .iter()
            .zip(&member.join.parent_fields)
        {
            let Some((kind, owner, field_name)) = Self::parse_typed_field_ref(member_ref) else {
                return Err(MetaError::new(format!(
                    "collection `{label}` member field reference `{member_ref}` must use <kind>:<id>#<field>"
                )));
            };
            match kind {
                "entity" if owner == member_entity_id => {}
                "entity" => {
                    return Err(MetaError::new(format!(
                        "collection `{label}` member field `{member_ref}` must reference member entity `{member_entity_id}`"
                    )))
                }
                "extension" => {
                    let Some(extension) = self.extensions.get(owner) else {
                        return Err(MetaError::new(format!(
                            "collection `{label}` member field `{member_ref}` references unknown extension `{owner}`"
                        )));
                    };
                    if extension.target != format!("entity:{member_entity_id}") {
                        return Err(MetaError::new(format!(
                            "collection `{label}` member field `{member_ref}` extension does not target `{member_entity_id}`"
                        )));
                    }
                }
                other => {
                    return Err(MetaError::new(format!(
                        "collection `{label}` member field `{member_ref}` has unsupported kind `{other}`"
                    )))
                }
            }
            let Some(field) = self.find_entity_field_def(member_entity_id, field_name) else {
                return Err(MetaError::new(format!(
                    "collection `{label}` member field `{member_ref}` does not resolve"
                )));
            };
            let Some(mapping) = Self::binding_field_for(member_binding, field) else {
                return Err(MetaError::new(format!(
                    "collection `{label}` member binding `{}` does not map field `{}`",
                    member_binding.id, field.id
                )));
            };
            if mapping.expr.is_some() || mapping.json_path.is_some() {
                return Err(MetaError::new(format!(
                    "collection `{label}` member join field `{}` must map to a plain physical column",
                    field.id
                )));
            }
            let Some(column) = mapping.physical_column() else {
                return Err(MetaError::new(format!(
                    "collection `{label}` member binding `{}` has no physical column for field `{}`",
                    member_binding.id, field.id
                )));
            };
            member_columns.push(column.to_string());

            let Some((pkind, powner, pfield_name)) = Self::parse_typed_field_ref(parent_ref) else {
                return Err(MetaError::new(format!(
                    "collection `{label}` parent field reference `{parent_ref}` must use <kind>:<id>#<field>"
                )));
            };
            match pkind {
                "entity" if powner == parent_entity_id => {}
                "entity" => {
                    return Err(MetaError::new(format!(
                        "collection `{label}` parent field `{parent_ref}` must reference parent entity `{parent_entity_id}`"
                    )))
                }
                "extension" => {
                    let Some(extension) = self.extensions.get(powner) else {
                        return Err(MetaError::new(format!(
                            "collection `{label}` parent field `{parent_ref}` references unknown extension `{powner}`"
                        )));
                    };
                    if extension.target != format!("entity:{parent_entity_id}") {
                        return Err(MetaError::new(format!(
                            "collection `{label}` parent field `{parent_ref}` extension does not target `{parent_entity_id}`"
                        )));
                    }
                }
                other => {
                    return Err(MetaError::new(format!(
                        "collection `{label}` parent field `{parent_ref}` has unsupported kind `{other}`"
                    )))
                }
            }
            let Some(parent_field) = self.find_entity_field_def(parent_entity_id, pfield_name)
            else {
                return Err(MetaError::new(format!(
                    "collection `{label}` parent field `{parent_ref}` does not resolve"
                )));
            };
            let Some(parent_mapping) = Self::binding_field_for(parent_binding, parent_field) else {
                return Err(MetaError::new(format!(
                    "collection `{label}` parent binding `{}` does not map field `{}`",
                    parent_binding.id, parent_field.id
                )));
            };
            if parent_mapping.expr.is_some() || parent_mapping.json_path.is_some() {
                return Err(MetaError::new(format!(
                    "collection `{label}` parent join field `{}` must map to a plain physical column",
                    parent_field.id
                )));
            }
            let Some(parent_column) = parent_mapping.physical_column() else {
                return Err(MetaError::new(format!(
                    "collection `{label}` parent binding `{}` has no physical column for field `{}`",
                    parent_binding.id, parent_field.id
                )));
            };
            parent_columns.push(parent_column.to_string());
            parent_fields.push(format!("entity:{parent_entity_id}#{}", parent_field.id));
        }
        Ok(ResolvedCollectionHop {
            collection: member
                .collection
                .clone()
                .unwrap_or_else(|| label.to_string()),
            member_entity: member.entity.clone(),
            binding_id: Some(member_binding.id.clone()),
            physical_relation: member_binding.relation_table_name(),
            member_columns,
            parent_fields,
            parent_columns,
        })
    }

    fn resolve_view_collections(
        &self,
        view: &ViewDef,
        root_entity: &EntityDef,
        scope: &SemanticScopeContext,
    ) -> MetaResult<Vec<ResolvedSemanticCollection>> {
        fn collect_names(value: &serde_json::Value, out: &mut BTreeSet<String>) {
            let Some(obj) = value.as_object() else {
                return;
            };
            if obj.get("op").and_then(serde_json::Value::as_str) == Some("collection") {
                if let Some(reference) = obj.get("ref").and_then(serde_json::Value::as_str) {
                    out.insert(reference.to_string());
                }
            }
            if let Some(input) = obj.get("input") {
                collect_names(input, out);
            }
            if let Some(args) = obj.get("args").and_then(serde_json::Value::as_array) {
                for arg in args {
                    collect_names(arg, out);
                }
            }
        }
        let mut names = BTreeSet::new();
        for field in &view.fields {
            if let Some(expr) = &field.derived {
                collect_names(expr.value(), &mut names);
            }
        }
        for extension in self.extensions.values() {
            if extension.target != view.view_ref() {
                continue;
            }
            for field in &extension.fields {
                if let Some(expr) = &field.derived {
                    collect_names(expr.value(), &mut names);
                }
            }
        }
        let path_candidates: Vec<String> = view
            .select
            .iter()
            .map(|item| item.path.clone())
            .chain(view.exclude.iter().cloned())
            .collect();
        let has_derived_collection = !names.is_empty();
        if !has_derived_collection
            && !path_candidates.iter().any(|path| path != "*" && path.contains('.'))
        {
            return Ok(Vec::new());
        }
        let Some(aggregate_id) = view.target.strip_prefix("aggregate:") else {
            return Err(MetaError::new(format!(
                "view `{}` uses collection aggregation without an aggregate target",
                view.id
            )));
        };
        let Some(aggregate) = self.aggregates.get(aggregate_id) else {
            return Err(MetaError::new(format!(
                "view `{}` collection aggregation references unknown aggregate `{aggregate_id}`",
                view.id
            )));
        };
        let root_id = aggregate
            .root
            .strip_prefix("entity:")
            .unwrap_or(&aggregate.root);
        if root_id != root_entity.id {
            return Err(MetaError::new(format!(
                "view `{}` aggregate root `{}` does not match target entity `{}`",
                view.id, root_id, root_entity.id
            )));
        }
        let mut members: BTreeMap<String, &AggregateMemberDef> = BTreeMap::new();
        let mut members_by_entity: BTreeMap<String, &AggregateMemberDef> = BTreeMap::new();
        for member in &aggregate.members {
            if let Some(collection) = &member.collection {
                members
                    .entry(collection.to_ascii_lowercase())
                    .or_insert(member);
            }
            members_by_entity.entry(member.entity.clone()).or_insert(member);
        }
        for extension in self.extensions.values() {
            if extension.target != format!("aggregate:{aggregate_id}") {
                continue;
            }
            for member in &extension.members {
                if let Some(collection) = &member.collection {
                    members
                        .entry(collection.to_ascii_lowercase())
                        .or_insert(member);
                }
                members_by_entity.entry(member.entity.clone()).or_insert(member);
            }
        }
        for path in &path_candidates {
            if path == "*"
                || path.starts_with("entity:")
                || path.starts_with("extension:")
                || path.starts_with("view:")
            {
                continue;
            }
            if let Some((collection, _field)) = path.split_once('.') {
                if let Some(member) = members.get(&collection.to_ascii_lowercase()) {
                    if let Some(canonical) = &member.collection {
                        names.insert(canonical.clone());
                    } else {
                        names.insert(collection.to_string());
                    }
                }
            }
        }
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let root_binding = self
            .binding_for_entity_in_scope(root_id, scope)?
            .ok_or_else(|| {
                MetaError::new(format!(
                    "view `{}` aggregate root `{root_id}` has no binding for {}",
                    view.id,
                    scope.missing_binding_label()
                ))
            })?;
        let mut out = Vec::new();
        for name in names {
            let Some(target_member) = members.get(&name.to_ascii_lowercase()) else {
                return Err(MetaError::new(format!(
                    "view `{}` references unknown aggregate collection `{name}`",
                    view.id
                )));
            };
            let mut chain: Vec<&AggregateMemberDef> = vec![*target_member];
            let mut visited = BTreeSet::new();
            visited.insert(target_member.entity.clone());
            loop {
                let current = *chain.last().expect("chain non-empty");
                let parent_ref = current
                    .parent
                    .as_deref()
                    .unwrap_or(aggregate.root.as_str());
                if parent_ref == aggregate.root {
                    break;
                }
                if parent_ref.is_empty() {
                    return Err(MetaError::new(format!(
                        "collection `{name}` parent is empty"
                    )));
                }
                let Some(parent_member) = members_by_entity.get(parent_ref) else {
                    return Err(MetaError::new(format!(
                        "collection `{name}` parent `{parent_ref}` is not a declared aggregate member"
                    )));
                };
                if !visited.insert(parent_member.entity.clone()) {
                    return Err(MetaError::new(format!(
                        "collection `{name}` member parent cycle at `{}`",
                        parent_member.entity
                    )));
                }
                chain.push(*parent_member);
                if chain.len() > 32 {
                    return Err(MetaError::new(format!(
                        "collection `{name}` relation path exceeds 32 hops"
                    )));
                }
            }
            chain.reverse();
            let mut hops = Vec::with_capacity(chain.len());
            for (index, hop_member) in chain.iter().enumerate() {
                let parent_entity_id = if index == 0 {
                    root_id.to_string()
                } else {
                    let parent_ref = &chain[index - 1].entity;
                    parent_ref
                        .strip_prefix("entity:")
                        .unwrap_or(parent_ref)
                        .to_string()
                };
                let parent_binding = if index == 0 {
                    root_binding
                } else {
                    self.binding_for_entity_in_scope(&parent_entity_id, scope)?
                        .ok_or_else(|| {
                            MetaError::new(format!(
                                "collection `{name}` parent entity `{parent_entity_id}` has no binding for {}",
                                scope.missing_binding_label()
                            ))
                        })?
                };
                hops.push(self.resolve_collection_hop(
                    &name,
                    hop_member,
                    &parent_entity_id,
                    parent_binding,
                    scope,
                )?);
            }
            let final_hop = hops
                .last()
                .cloned()
                .ok_or_else(|| MetaError::new(format!("collection `{name}` has empty relation path")))?;
            let member_entity_id = final_hop
                .member_entity
                .strip_prefix("entity:")
                .unwrap_or(&final_hop.member_entity)
                .to_string();
            let member_binding = self
                .binding_for_entity_in_scope(&member_entity_id, scope)?
                .ok_or_else(|| {
                    MetaError::new(format!(
                        "collection `{name}` member entity `{member_entity_id}` has no binding for {}",
                        scope.missing_binding_label()
                    ))
                })?;
            let mut columns = Vec::new();
            for (field, _kind) in self.entity_fields(&member_entity_id) {
                if field.derived.is_some() {
                    continue;
                }
                let Some(mapping) = Self::binding_field_for(member_binding, field) else {
                    continue;
                };
                if mapping.expr.is_some() || mapping.json_path.is_some() {
                    continue;
                }
                let Some(column) = mapping.physical_column() else {
                    continue;
                };
                columns.push(ResolvedSemanticCollectionColumn {
                    field_id: field.id.clone(),
                    logical_name: field.exposed_name().to_string(),
                    physical_column: column.to_string(),
                    type_name: field.type_name.clone(),
                    nullable: field.nullable,
                    sensitive: field.sensitive,
                    writable: field.writable,
                    extension_id: field.extension_id.clone(),
                });
            }
            out.push(ResolvedSemanticCollection {
                name: name.clone(),
                member_entity: final_hop.member_entity.clone(),
                binding_id: final_hop.binding_id.clone(),
                physical_relation: final_hop.physical_relation.clone(),
                member_columns: final_hop.member_columns.clone(),
                parent_fields: final_hop.parent_fields.clone(),
                parent_columns: final_hop.parent_columns.clone(),
                hops,
                columns,
            });
        }
        Ok(out)
    }

    /// Resolve a table name used by SQL: physical relation resolution is the
    /// caller's first step; this resolves semantic Entity/View names only.
    ///
    /// Matching is case-insensitive against the stable id, its last dotted
    /// segment, and the id with `.` replaced by `_`.  Ambiguous matches fail.
    pub fn resolve_relation(
        &self,
        name: &str,
        dialect: Dialect,
    ) -> MetaResult<Option<ResolvedSemanticRelation>> {
        self.resolve_relation_in_scope(name, &SemanticScopeContext::new(dialect))
    }

    /// Resolve an Entity/View using a runtime binding scope
    /// (dialect + optional deployment/tenant).
    pub fn resolve_relation_in_scope(
        &self,
        name: &str,
        scope: &SemanticScopeContext,
    ) -> MetaResult<Option<ResolvedSemanticRelation>> {
        let query = name.trim();
        if query.is_empty() {
            return Ok(None);
        }
        let mut entity_matches: Vec<&EntityDef> = self
            .entities
            .values()
            .filter(|entity| sql_name_matches(&entity.id, query))
            .collect();
        entity_matches.sort_by(|a, b| a.id.cmp(&b.id));
        if entity_matches.len() > 1 {
            return Err(MetaError::new(format!(
                "ambiguous semantic entity name `{query}`: {}",
                entity_matches
                    .iter()
                    .map(|entity| entity.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        if let Some(entity) = entity_matches.first() {
            let resolution = self.resolve_entity_relation(
                entity,
                scope,
                entity.entity_ref(),
                SemanticObjectKind::Entity,
                entity.id.clone(),
                true,
            )?;
            return match resolution {
                Some(resolution) => Ok(Some(resolution)),
                None => Err(MetaError::new(format!(
                    "semantic entity `{}` has no binding for {}",
                    entity.id,
                    scope.missing_binding_label()
                ))),
            };
        }

        let mut view_matches: Vec<&ViewDef> = self
            .views
            .values()
            .filter(|view| sql_name_matches(&view.id, query))
            .collect();
        view_matches.sort_by(|a, b| a.id.cmp(&b.id));
        if view_matches.len() > 1 {
            return Err(MetaError::new(format!(
                "ambiguous semantic view name `{query}`: {}",
                view_matches
                    .iter()
                    .map(|view| view.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        if let Some(view) = view_matches.first() {
            let target_entity = if let Some(entity) = self.entity(&view.target) {
                entity
            } else if let Some(aggregate) = self.aggregate(&view.target) {
                let Some(entity) = self.entity(&aggregate.root) else {
                    return Err(MetaError::new(format!(
                        "view `{}` aggregate root `{}` does not resolve to an entity",
                        view.id, aggregate.root
                    )));
                };
                entity
            } else {
                return Err(MetaError::new(format!(
                    "view `{}` target `{}` does not resolve to an entity or aggregate",
                    view.id, view.target
                )));
            };
            let resolution = self.resolve_entity_relation(
                target_entity,
                scope,
                view.view_ref(),
                SemanticObjectKind::View,
                view.id.clone(),
                false,
            )?;
            let Some(mut resolved) = resolution else {
                return Err(MetaError::new(format!(
                    "semantic view `{}` target entity `{}` has no binding for {}",
                    view.id,
                    target_entity.id,
                    scope.missing_binding_label()
                )));
            };
            // Resolve collections first so `<collection>.*` and
            // `<collection>.<field>` selections can expand joined columns.
            resolved.collections = self.resolve_view_collections(view, target_entity, scope)?;
            let mut view_groups = resolved.field_groups.clone();
            view_groups.extend(
                self.resolved_field_groups_for_target(&view.view_ref(), None),
            );
            resolved.field_groups = view_groups;
            let collection_names: Vec<String> = resolved
                .collections
                .iter()
                .map(|collection| collection.name.clone())
                .collect();
            // View aliases: apply view field aliases/expose names as
            // additional logical names where they map to target columns.
            for item in &view.select {
                if parse_view_collection_path(&item.path, &collection_names).is_some() {
                    continue;
                }
                if let Some(alias) = &item.alias {
                    if let Some(column) = resolved.columns.iter_mut().find(|col| {
                        col.matches_name(item.path.rsplit('#').next().unwrap_or(&item.path))
                            || col.field_id.eq_ignore_ascii_case(&item.path)
                    }) {
                        if !column.aliases.iter().any(|a| a == alias) {
                            column.aliases.push(alias.clone());
                        }
                    }
                }
            }
            for extension in self.extensions.values() {
                if extension.target != view.view_ref() {
                    continue;
                }
                for expose in &extension.expose {
                    if let Some(alias) = &expose.alias {
                        if let Some(column) = resolved.columns.iter_mut().find(|col| {
                            expose.field.ends_with(&format!("#{}", col.field_id))
                        }) {
                            if !column.aliases.iter().any(|a| a == alias) {
                                column.aliases.push(alias.clone());
                            }
                        }
                    }
                }
            }
            let mut used_names: BTreeSet<String> = BTreeSet::new();
            for column in &resolved.columns {
                for name in std::iter::once(column.field_id.as_str())
                    .chain(std::iter::once(column.logical_name.as_str()))
                    .chain(column.aliases.iter().map(String::as_str))
                {
                    used_names.insert(name.to_ascii_lowercase());
                }
            }
            // Expand selected owned collections into queried columns joined
            // from the aggregate member relation.  Multiple selected
            // collections produce deterministic left-join chains.
            for item in &view.select {
                let Some((collection_name, field_part)) =
                    parse_view_collection_path(&item.path, &collection_names)
                else {
                    continue;
                };
                let Some(collection) = resolved
                    .collections
                    .iter()
                    .find(|collection| collection.name.eq_ignore_ascii_case(&collection_name))
                    .cloned()
                else {
                    continue;
                };
                let hop_list: Vec<ResolvedCollectionHop> = if collection.hops.is_empty() {
                    vec![ResolvedCollectionHop {
                        collection: collection.name.clone(),
                        member_entity: collection.member_entity.clone(),
                        binding_id: collection.binding_id.clone(),
                        physical_relation: collection.physical_relation.clone(),
                        member_columns: collection.member_columns.clone(),
                        parent_fields: collection.parent_fields.clone(),
                        parent_columns: collection.parent_columns.clone(),
                    }]
                } else {
                    collection.hops.clone()
                };
                let mut join_chain: Vec<ResolvedColumnJoin> = Vec::with_capacity(hop_list.len());
                let mut previous_join_id: Option<String> = None;
                for hop in &hop_list {
                    if hop.member_columns.is_empty()
                        || hop.member_columns.len() != hop.parent_columns.len()
                    {
                        return Err(MetaError::new(format!(
                            "collection `{}` hop `{}` has mismatched join columns for view expansion",
                            collection.name, hop.collection
                        )));
                    }
                    let on: Vec<BindingJoinColumnPair> = hop
                        .parent_columns
                        .iter()
                        .zip(&hop.member_columns)
                        .map(|(left, right)| BindingJoinColumnPair {
                            left: left.clone(),
                            right: right.clone(),
                        })
                        .collect();
                    let join_id = format!("collection:{}", hop.collection);
                    join_chain.push(ResolvedColumnJoin {
                        join_id: join_id.clone(),
                        parent: previous_join_id.clone(),
                        relation: hop.physical_relation.clone(),
                        kind: BindingJoinKind::Left,
                        on,
                    });
                    previous_join_id = Some(join_id);
                }
                let join = join_chain
                    .last()
                    .cloned()
                    .ok_or_else(|| {
                        MetaError::new(format!(
                            "collection `{}` join chain cannot be empty",
                            collection.name
                        ))
                    })?;
                if field_part.trim() == "*" {
                    for member_column in &collection.columns {
                        if collection_column_excluded(view, &collection.name, member_column) {
                            continue;
                        }
                        let logical_name = match &item.alias {
                            Some(prefix) => format!("{prefix}_{}", member_column.logical_name),
                            None => member_column.logical_name.clone(),
                        };
                        let column = ResolvedSemanticColumn {
                            field_id: format!("{}.{}", collection.name, member_column.field_id),
                            logical_name,
                            aliases: Vec::new(),
                            physical_column: Some(member_column.physical_column.clone()),
                            expr: None,
                            json_path: None,
                            join: Some(join.clone()),
                            join_chain: join_chain.clone(),
                            members: BTreeMap::new(),
                            type_name: member_column.type_name.clone(),
                            kind: ResolvedColumnKind::Collection,
                            writable: false,
                            sensitive: member_column.sensitive,
                            deprecated: member_column
                                .extension_id
                                .as_deref()
                                .and_then(|id| self.extensions.get(id))
                                .is_some_and(|extension| {
                                    extension.is_field_deprecated(&member_column.field_id)
                                }),
                            extension_id: member_column.extension_id.clone(),
                            field_group_id: None,
                            field_group_extension_id: None,
                        };
                        register_view_column(&view.id, &mut resolved, &mut used_names, column)?;
                    }
                } else {
                    let Some(member_column) = collection.columns.iter().find(|column| {
                        column.field_id.eq_ignore_ascii_case(&field_part)
                            || column.logical_name.eq_ignore_ascii_case(&field_part)
                    }) else {
                        return Err(MetaError::new(format!(
                            "view `{}` selects unknown field `{field_part}` on collection `{}`",
                            view.id, collection.name
                        )));
                    };
                    if collection_column_excluded(view, &collection.name, member_column) {
                        continue;
                    }
                    let logical_name = item
                        .alias
                        .clone()
                        .unwrap_or_else(|| member_column.logical_name.clone());
                    let column = ResolvedSemanticColumn {
                        field_id: format!("{}.{}", collection.name, member_column.field_id),
                        logical_name,
                        aliases: Vec::new(),
                        physical_column: Some(member_column.physical_column.clone()),
                        expr: None,
                        json_path: None,
                        join: Some(join),
                        join_chain: join_chain.clone(),
                        members: BTreeMap::new(),
                        type_name: member_column.type_name.clone(),
                        kind: ResolvedColumnKind::Collection,
                        writable: false,
                        sensitive: member_column.sensitive,
                        deprecated: member_column
                            .extension_id
                            .as_deref()
                            .and_then(|id| self.extensions.get(id))
                            .is_some_and(|extension| {
                                extension.is_field_deprecated(&member_column.field_id)
                            }),
                        extension_id: member_column.extension_id.clone(),
                        field_group_id: None,
                        field_group_extension_id: None,
                    };
                    register_view_column(&view.id, &mut resolved, &mut used_names, column)?;
                }
            }
            // View-owned derived fields are queryable without a physical
            // column; carry their expression for lowering.
            for field in &view.fields {
                if resolved
                    .columns
                    .iter()
                    .any(|column| column.field_id.eq_ignore_ascii_case(&field.id))
                {
                    continue;
                }
                let column = ResolvedSemanticColumn {
                    field_id: field.id.clone(),
                    logical_name: field.exposed_name().to_string(),
                    aliases: field.aliases.clone(),
                    physical_column: None,
                    expr: field.derived.clone(),
                    json_path: None,
                    join: None,
                    join_chain: Vec::new(),
                    members: BTreeMap::new(),
                    type_name: field.type_name.clone(),
                    kind: ResolvedColumnKind::View,
                    writable: field.writable,
                    sensitive: field.sensitive,
                    deprecated: field
                        .extension_id
                        .as_deref()
                        .and_then(|id| self.extensions.get(id))
                        .is_some_and(|extension| extension.is_field_deprecated(&field.id)),
                    extension_id: field.extension_id.clone(),
                    field_group_id: None,
                    field_group_extension_id: None,
                };
                register_view_column(&view.id, &mut resolved, &mut used_names, column)?;
            }
            // Extension fields targeting a view are derived view fields too.
            for extension in self.extensions.values() {
                if extension.target != view.view_ref() {
                    continue;
                }
                for field in &extension.fields {
                    if resolved
                        .columns
                        .iter()
                        .any(|column| column.field_id.eq_ignore_ascii_case(&field.id))
                    {
                        continue;
                    }
                    let column = ResolvedSemanticColumn {
                        field_id: field.id.clone(),
                        logical_name: field.exposed_name().to_string(),
                        aliases: field.aliases.clone(),
                        physical_column: None,
                        expr: field.derived.clone(),
                        json_path: None,
                        join: None,
                        join_chain: Vec::new(),
                        members: BTreeMap::new(),
                        type_name: field.type_name.clone(),
                        kind: ResolvedColumnKind::View,
                        writable: field.writable,
                        sensitive: field.sensitive,
                        deprecated: field
                            .extension_id
                            .as_deref()
                            .and_then(|id| self.extensions.get(id))
                            .is_some_and(|extension| extension.is_field_deprecated(&field.id)),
                        extension_id: field.extension_id.clone(),
                        field_group_id: None,
                        field_group_extension_id: None,
                    };
                    register_view_column(&view.id, &mut resolved, &mut used_names, column)?;
                }
            }
            let mut resources = BTreeSet::new();
            resources.insert(view.view_ref());
            resources.insert(target_entity.entity_ref());
            if view.target.starts_with("aggregate:") {
                resources.insert(view.target.clone());
            }
            let mut attached: BTreeMap<String, PolicyDef> = resolved
                .policies
                .drain(..)
                .map(|policy| (policy.id.clone(), policy))
                .collect();
            for policy in self.policies_for_resources(&resources) {
                attached.insert(policy.id.clone(), policy);
            }
            resolved.policies = attached.into_values().collect();
            return Ok(Some(resolved));
        }
        Ok(None)
    }

    /// Resolve structure and bindings from this snapshot while attaching
    /// policies from `policy_snapshot` (the active/current snapshot).
    ///
    /// Pinned records are interpreted with their write-time snapshot's
    /// structure, but authorization always comes from the current snapshot:
    /// historical policy records can never relax or bypass current policies.
    pub fn resolve_relation_with_policy_snapshot(
        &self,
        name: &str,
        dialect: Dialect,
        policy_snapshot: &SemanticCatalogSnapshot,
    ) -> MetaResult<Option<ResolvedSemanticRelation>> {
        self.resolve_relation_in_scope_with_policy_snapshot(
            name,
            &SemanticScopeContext::new(dialect),
            policy_snapshot,
        )
    }

    /// Scope-aware pinned/historical resolution with current-policy overlay.
    pub fn resolve_relation_in_scope_with_policy_snapshot(
        &self,
        name: &str,
        scope: &SemanticScopeContext,
        policy_snapshot: &SemanticCatalogSnapshot,
    ) -> MetaResult<Option<ResolvedSemanticRelation>> {
        let Some(mut resolved) = self.resolve_relation_in_scope(name, scope)? else {
            return Ok(None);
        };
        let mut resources = BTreeSet::new();
        match resolved.object_kind {
            SemanticObjectKind::Entity => {
                resources.insert(resolved.object_id.clone());
                for aggregate in self.aggregates.values() {
                    if aggregate.root == resolved.object_id {
                        resources.insert(aggregate.aggregate_ref());
                    }
                }
            }
            SemanticObjectKind::View => {
                let view_id = resolved
                    .object_id
                    .strip_prefix("view:")
                    .unwrap_or(&resolved.logical_name);
                if let Some(view) = self.views.get(view_id) {
                    resources.insert(view.view_ref());
                    if let Some(entity) = self.entity(&view.target) {
                        resources.insert(entity.entity_ref());
                    } else if let Some(aggregate) = self.aggregate(&view.target) {
                        resources.insert(aggregate.aggregate_ref());
                        if let Some(root) = self.entity(&aggregate.root) {
                            resources.insert(root.entity_ref());
                        }
                    } else {
                        resources.insert(view.target.clone());
                    }
                }
            }
        }
        resolved.policies = policy_snapshot.policies_for_resources(&resources);
        Ok(Some(resolved))
    }

    /// Resolve a semantic Entity/View and attach its runtime statistics from
    /// the independent observability provider.
    pub fn resolve_relation_statistics(
        &self,
        name: &str,
        dialect: Dialect,
        observability: &dyn ObservabilityProvider,
        staleness_threshold: f64,
    ) -> MetaResult<Option<ResolvedSemanticStatistics>> {
        Ok(self
            .resolve_relation(name, dialect)?
            .map(|resolved| resolved.statistics(observability, staleness_threshold)))
    }

    /// Versioning policy for a pinned carrier object reference.
    pub fn record_versioning(&self, object_id: &str) -> Option<RecordVersioning> {
        if let Some(entity_id) = object_id.strip_prefix("entity:") {
            return self.entities.get(entity_id).map(|entity| entity.versioning);
        }
        if let Some(aggregate_id) = object_id.strip_prefix("aggregate:") {
            let aggregate = self.aggregates.get(aggregate_id)?;
            return self
                .entity(&aggregate.root)
                .map(|entity| entity.versioning);
        }
        None
    }
}

/// Runtime statistics resolved for a semantic Entity/View from an
/// `ObservabilityProvider` relation observation.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedSemanticStatistics {
    pub snapshot_id: String,
    pub object_id: String,
    pub object_kind: SemanticObjectKind,
    pub logical_name: String,
    pub physical_relation: TableName,
    pub observability_epoch: u64,
    pub estimated_rows: Option<u64>,
    pub live_rows: Option<u64>,
    pub stats_freshness: Option<StatsFreshness>,
    pub stale: bool,
    pub usable: bool,
    pub source: Option<String>,
}

impl ResolvedSemanticStatistics {
    /// Best available row estimate (estimated rows preferred, live rows fallback).
    pub fn row_estimate(&self) -> Option<u64> {
        self.estimated_rows.or(self.live_rows)
    }

    pub fn cost_usable(&self) -> bool {
        self.usable && !self.stale && self.row_estimate().is_some()
    }
}

/// Minimal cost-aware rewrite decision attached to plan/IR provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostAwareRewriteDecision {
    pub applied: bool,
    pub reason: String,
    pub left_rows_before: Option<u64>,
    pub right_rows_before: Option<u64>,
    pub left_rows_after: Option<u64>,
    pub right_rows_after: Option<u64>,
    pub stats_epoch: Option<u64>,
}

/// Decide whether to swap the two scan inputs of an inner join so the
/// smaller estimated relation drives the join.  Missing, stale, unusable or
/// epoch-mismatched statistics fail closed and keep the original order.
pub fn decide_inner_join_swap(
    left_usable: bool,
    right_usable: bool,
    left_stale: bool,
    right_stale: bool,
    left_epoch: u64,
    right_epoch: u64,
    left_rows: Option<u64>,
    right_rows: Option<u64>,
) -> CostAwareRewriteDecision {
    let unchanged = |reason: &str| CostAwareRewriteDecision {
        applied: false,
        reason: reason.to_string(),
        left_rows_before: left_rows,
        right_rows_before: right_rows,
        left_rows_after: left_rows,
        right_rows_after: right_rows,
        stats_epoch: None,
    };
    if left_stale || right_stale {
        return unchanged("statistics_stale");
    }
    if !left_usable || !right_usable {
        return unchanged("statistics_unavailable");
    }
    if left_epoch != right_epoch {
        return CostAwareRewriteDecision {
            applied: false,
            reason: "observability_epoch_mismatch".to_string(),
            left_rows_before: left_rows,
            right_rows_before: right_rows,
            left_rows_after: left_rows,
            right_rows_after: right_rows,
            stats_epoch: Some(left_epoch),
        };
    }
    let (Some(left), Some(right)) = (left_rows, right_rows) else {
        return unchanged("rows_unavailable");
    };
    if right < left {
        CostAwareRewriteDecision {
            applied: true,
            reason: "swap_inner_join_smaller_left".to_string(),
            left_rows_before: Some(left),
            right_rows_before: Some(right),
            left_rows_after: Some(right),
            right_rows_after: Some(left),
            stats_epoch: Some(left_epoch),
        }
    } else {
        CostAwareRewriteDecision {
            applied: false,
            reason: if right == left {
                "equal_row_estimates".to_string()
            } else {
                "current_order_not_worse".to_string()
            },
            left_rows_before: Some(left),
            right_rows_before: Some(right),
            left_rows_after: Some(left),
            right_rows_after: Some(right),
            stats_epoch: Some(left_epoch),
        }
    }
}

/// Extra semantic metadata provider.  Storage is not assumed to be the
/// connected database: an in-memory compiled snapshot, a sidecar database or
/// a remote catalog can all implement this trait.  Parsing/lowering consults
/// it only after the physical [`dendro_ir::meta::MetaProvider`] lookup misses.
pub trait SemanticProvider: Send + Sync {
    /// Semantic catalog epoch (changes invalidate caches).
    fn epoch(&self) -> u64 {
        0
    }

    fn active_snapshot(&self) -> MetaResult<Option<Arc<SemanticCatalogSnapshot>>>;

    fn snapshot(&self, snapshot_id: &str) -> MetaResult<Option<Arc<SemanticCatalogSnapshot>>> {
        Ok(self
            .active_snapshot()?
            .filter(|snapshot| snapshot.snapshot_id == snapshot_id))
    }

    fn resolve_relation(
        &self,
        name: &str,
        dialect: Dialect,
    ) -> MetaResult<Option<ResolvedSemanticRelation>> {
        match self.active_snapshot()? {
            Some(snapshot) => snapshot.resolve_relation(name, dialect),
            None => Ok(None),
        }
    }

    /// Resolve with a runtime binding scope (dialect/deployment/tenant).
    fn resolve_relation_in_scope(
        &self,
        name: &str,
        scope: &SemanticScopeContext,
    ) -> MetaResult<Option<ResolvedSemanticRelation>> {
        match self.active_snapshot()? {
            Some(snapshot) => snapshot.resolve_relation_in_scope(name, scope),
            None => Ok(None),
        }
    }

    /// Resolve a logical relation for a pinned record against its immutable
    /// write-time snapshot.  Current active snapshot policies are attached
    /// when available; a missing historical snapshot fails closed.
    fn resolve_relation_at_snapshot(
        &self,
        name: &str,
        dialect: Dialect,
        snapshot_id: &str,
    ) -> MetaResult<Option<ResolvedSemanticRelation>> {
        if snapshot_id.trim().is_empty() {
            return Err(MetaError::new(
                "pinned semantic resolution requires a non-empty snapshot_id",
            ));
        }
        let Some(historical) = self.snapshot(snapshot_id)? else {
            return Err(MetaError::new(format!(
                "pinned semantic snapshot `{snapshot_id}` is not available"
            )));
        };
        match self.active_snapshot()? {
            Some(current) if current.snapshot_id != historical.snapshot_id => historical
                .resolve_relation_with_policy_snapshot(name, dialect, &current),
            _ => historical.resolve_relation(name, dialect),
        }
    }

    /// Resolve Entity/View runtime statistics through the provider's active
    /// relation resolution and the independent observability provider.
    fn resolve_statistics(
        &self,
        name: &str,
        dialect: Dialect,
        observability: &dyn ObservabilityProvider,
        staleness_threshold: f64,
    ) -> MetaResult<Option<ResolvedSemanticStatistics>> {
        Ok(self
            .resolve_relation(name, dialect)?
            .map(|resolved| resolved.statistics(observability, staleness_threshold)))
    }

    /// Extension field names owned by semantic entities can be resolved for
    /// diagnostics/introspection without exposing storage details.
    fn semantic_names(&self) -> MetaResult<BTreeSet<String>> {
        let mut names = BTreeSet::new();
        if let Some(snapshot) = self.active_snapshot()? {
            for entity in snapshot.entities.values() {
                names.insert(entity.id.clone());
            }
            for view in snapshot.views.values() {
                names.insert(view.id.clone());
            }
        }
        Ok(names)
    }
}

/// Helper to validate that a reference string has the expected typed prefix
/// and return its bare id.
pub fn semantic_ref_id<'a>(reference: &'a str, kind: &str) -> Option<&'a str> {
    reference
        .strip_prefix(kind)
        .and_then(|rest| rest.strip_prefix(':'))
        .filter(|rest| !rest.is_empty())
}
