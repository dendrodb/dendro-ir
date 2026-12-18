//! Index hint provenance shared by semantic providers and query optimizers.
//!
//! Semantic `indexHints` are advisory and bind through the entity binding to
//! physical columns.  This module resolves each hint against either a rich
//! [`MetadataSnapshot`] or a [`MetaProvider`] (falling back to its compact
//! [`TableDef`]) and reports matched physical indexes with explicit
//! rewrite-provenance classification.  Only indexes with
//! `ConstraintProvenance::PhysicalEnforced` (`allows_rewrite = true`) may be
//! used by optimizer index selection/pushdown.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use dendro_ir::channel::Dialect;
use dendro_ir::meta::{
    ConstraintProvenance, IndexMethod, MetaProvider, MetaResult, MetadataSnapshot, RelationMetadata,
    TableDef, TableName,
};
use crate::semantic::{
    BindingDef, BindingFieldDef, SemanticCatalogSnapshot, SemanticFieldDef, SemanticIndexHint,
    SemanticScopeContext,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhysicalIndexProvenance {
    pub name: String,
    pub relation: String,
    pub method: String,
    pub unique: bool,
    pub primary: bool,
    pub valid: bool,
    pub ready: bool,
    pub key_columns: Vec<String>,
    pub expression_keys: Vec<String>,
    pub predicate: Option<String>,
    pub include_columns: Vec<String>,
    pub origin: Option<String>,
    pub definition: Option<String>,
    pub relation_sources: Vec<String>,
    /// Provenance class of this physical index fact.
    #[serde(default)]
    pub provenance: ConstraintProvenance,
    /// True only for `PhysicalEnforced` indexes; optimizer selection/pushdown
    /// must gate on this flag.
    #[serde(default)]
    pub allows_rewrite: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexHintProvenance {
    pub entity_id: String,
    pub field_id: String,
    pub hint_id: String,
    pub hint_fields: Vec<String>,
    pub declared_unique: bool,
    pub binding_id: Option<String>,
    pub physical_relation: Option<String>,
    pub mapped_columns: Vec<String>,
    pub matched_indexes: Vec<PhysicalIndexProvenance>,
    /// True only when a valid, ready, non-partial physical unique/primary
    /// index enforces exactly the hinted physical columns.
    pub physical_unique_enforced: bool,
    pub issues: Vec<String>,
}

fn method_name(method: &IndexMethod) -> String {
    match method {
        IndexMethod::BTree => "btree".into(),
        IndexMethod::Hash => "hash".into(),
        IndexMethod::Fulltext => "fulltext".into(),
        IndexMethod::Vector => "vector".into(),
        IndexMethod::Gin => "gin".into(),
        IndexMethod::Gist => "gist".into(),
        IndexMethod::Brin => "brin".into(),
        IndexMethod::Spatial => "spatial".into(),
        IndexMethod::Bitmap => "bitmap".into(),
        IndexMethod::Other { raw } => raw.clone(),
        _ => "unknown".into(),
    }
}

fn relation_display(relation: &dendro_ir::meta::RelationMeta) -> String {
    match &relation.name.schema {
        Some(schema) if !schema.is_empty() => format!("{schema}.{}", relation.name.name),
        _ => relation.name.name.clone(),
    }
}

fn table_display(name: &TableName) -> String {
    match &name.schema {
        Some(schema) if !schema.is_empty() => format!("{schema}.{}", name.name),
        _ => name.name.clone(),
    }
}

fn find_relation<'a>(
    metadata: &'a MetadataSnapshot,
    relation: &TableName,
) -> Option<&'a RelationMetadata> {
    metadata.relations.iter().find(|candidate| {
        if !candidate
            .relation
            .name
            .name
            .eq_ignore_ascii_case(&relation.name)
        {
            return false;
        }
        match (&relation.schema, &candidate.relation.name.schema) {
            (Some(schema), Some(candidate_schema)) => {
                schema.eq_ignore_ascii_case(candidate_schema)
            }
            (Some(_), None) => false,
            (None, _) => true,
        }
    })
}

fn find_entity_field<'a>(
    snapshot: &'a SemanticCatalogSnapshot,
    entity_id: &str,
    reference: &str,
) -> Option<&'a SemanticFieldDef> {
    let field_name = if let Some((kind, rest)) = reference.split_once(':') {
        if kind == "entity" {
            let (owner, field) = rest.split_once('#')?;
            if owner != entity_id {
                return None;
            }
            field
        } else if kind == "extension" {
            let (owner, field) = rest.split_once('#')?;
            let extension = snapshot.extensions.get(owner)?;
            if extension.target != format!("entity:{entity_id}") {
                return None;
            }
            return extension
                .fields
                .iter()
                .find(|field_def| field_def.names().any(|name| name.eq_ignore_ascii_case(field)));
        } else {
            return None;
        }
    } else if let Some((_owner, field)) = reference.rsplit_once('#') {
        field
    } else {
        reference
    };
    snapshot
        .entity_fields(entity_id)
        .into_iter()
        .find(|(field, _)| {
            field
                .names()
                .any(|name| name.eq_ignore_ascii_case(field_name))
        })
        .map(|(field, _)| field)
}

fn binding_mapping<'a>(
    binding: &'a BindingDef,
    field: &SemanticFieldDef,
) -> Option<&'a BindingFieldDef> {
    binding.fields.get(&field.id).or_else(|| {
        binding.fields.iter().find_map(|(name, mapping)| {
            field
                .names()
                .any(|candidate| candidate.eq_ignore_ascii_case(name))
                .then_some(mapping)
        })
    })
}

fn collect_hints<'a>(
    snapshot: &'a SemanticCatalogSnapshot,
    entity_id: &str,
) -> Vec<(&'a SemanticFieldDef, &'a SemanticIndexHint)> {
    let mut out = Vec::new();
    for (field, _) in snapshot.entity_fields(entity_id) {
        for hint in &field.index_hints {
            out.push((field, hint));
        }
    }
    out
}

struct PhysicalIndexView {
    name: String,
    method: String,
    unique: bool,
    primary: bool,
    valid: bool,
    ready: bool,
    key_columns: Vec<String>,
    expression_keys: Vec<String>,
    predicate: Option<String>,
    include_columns: Vec<String>,
    origin: Option<String>,
    definition: Option<String>,
    provenance: ConstraintProvenance,
}

struct RelationIndexView {
    relation: String,
    sources: Vec<String>,
    indexes: Vec<PhysicalIndexView>,
}

fn view_from_relation(relation: &RelationMetadata) -> RelationIndexView {
    let indexes = relation
        .indexes
        .iter()
        .map(|index| {
            let key_columns: Vec<String> = index
                .columns
                .iter()
                .filter(|column| !column.included)
                .filter_map(|column| column.column.clone())
                .collect();
            let expression_keys: Vec<String> = index
                .columns
                .iter()
                .filter(|column| !column.included)
                .filter_map(|column| column.expression.clone())
                .collect();
            PhysicalIndexView {
                name: index.name.clone(),
                method: method_name(&index.method),
                unique: index.unique,
                primary: index.primary,
                valid: index.valid,
                ready: index.ready,
                key_columns,
                expression_keys,
                predicate: index.predicate.clone(),
                include_columns: index.include_columns.clone(),
                origin: index.origin.clone(),
                definition: index.definition.clone(),
                provenance: relation.index_provenance(index),
            }
        })
        .collect();
    RelationIndexView {
        relation: relation_display(&relation.relation),
        sources: relation.sources.clone(),
        indexes,
    }
}

fn view_from_table(name: &TableName, table: &TableDef) -> RelationIndexView {
    let indexes = table
        .indexes
        .iter()
        .map(|index| PhysicalIndexView {
            name: index.name.clone(),
            method: method_name(&index.method),
            unique: index.unique,
            primary: false,
            valid: true,
            ready: true,
            key_columns: index.columns.clone(),
            expression_keys: Vec::new(),
            predicate: None,
            include_columns: Vec::new(),
            origin: None,
            definition: None,
            provenance: index.provenance,
        })
        .collect();
    RelationIndexView {
        relation: table_display(name),
        sources: table.sources.clone(),
        indexes,
    }
}

fn resolve_entity_hints<F>(
    snapshot: &SemanticCatalogSnapshot,
    entity_id: &str,
    scope: &SemanticScopeContext,
    mut lookup: F,
) -> MetaResult<Vec<IndexHintProvenance>>
where
    F: FnMut(&TableName) -> MetaResult<Option<RelationIndexView>>,
{
    let binding = snapshot.binding_for_entity_in_scope(entity_id, scope)?;
    let relation_view = match binding {
        Some(binding) => lookup(&binding.relation_table_name())?,
        None => None,
    };
    let mut out = Vec::new();
    for (field, hint) in collect_hints(snapshot, entity_id) {
        let mut issues = Vec::new();
        let mut mapped_columns = Vec::new();
        let mut seen_columns = BTreeSet::new();
        for reference in &hint.fields {
            let Some(target_field) = find_entity_field(snapshot, entity_id, reference) else {
                issues.push(format!(
                    "hint field `{reference}` does not resolve on entity `{entity_id}`"
                ));
                continue;
            };
            let Some(binding) = binding else {
                issues.push(format!(
                    "entity `{entity_id}` has no binding for scope {}",
                    scope.describe()
                ));
                break;
            };
            let Some(mapping) = binding_mapping(binding, target_field) else {
                issues.push(format!(
                    "field `{}` is not mapped by binding `{}`",
                    target_field.id, binding.id
                ));
                continue;
            };
            if mapping.expr.is_some() || mapping.json_path.is_some() {
                issues.push(format!(
                    "field `{}` is expression/JSON-path mapped and is not a direct physical column",
                    target_field.id
                ));
                continue;
            }
            let Some(column) = mapping.physical_column() else {
                issues.push(format!(
                    "field `{}` has no physical column in binding `{}`",
                    target_field.id, binding.id
                ));
                continue;
            };
            let lower = column.to_ascii_lowercase();
            if seen_columns.insert(lower) {
                mapped_columns.push(column.to_string());
            }
        }

        let physical_relation = binding.map(|binding| {
            let relation = binding.relation_table_name();
            table_display(&relation)
        });
        let mut matched_indexes = Vec::new();
        let mut physical_unique_enforced = false;
        if binding.is_some() {
            match &relation_view {
                None => issues.push(format!(
                    "physical relation for binding `{}` is absent from metadata",
                    binding.map(|binding| binding.id.as_str()).unwrap_or("")
                )),
                Some(view) if !mapped_columns.is_empty() && issues.is_empty() => {
                    for index in &view.indexes {
                        let leading_match = index.key_columns.len() >= mapped_columns.len()
                            && index
                                .key_columns
                                .iter()
                                .take(mapped_columns.len())
                                .zip(&mapped_columns)
                                .all(|(left, right)| left.eq_ignore_ascii_case(right));
                        if !leading_match {
                            continue;
                        }
                        let allows_rewrite = index.provenance.allows_rewrite();
                        let exact_unique_enforced = allows_rewrite
                            && index.unique
                            && index.valid
                            && index.ready
                            && index.predicate.is_none()
                            && index.expression_keys.is_empty()
                            && index.key_columns.len() == mapped_columns.len();
                        physical_unique_enforced |= exact_unique_enforced;
                        matched_indexes.push(PhysicalIndexProvenance {
                            name: index.name.clone(),
                            relation: view.relation.clone(),
                            method: index.method.clone(),
                            unique: index.unique,
                            primary: index.primary,
                            valid: index.valid,
                            ready: index.ready,
                            key_columns: index.key_columns.clone(),
                            expression_keys: index.expression_keys.clone(),
                            predicate: index.predicate.clone(),
                            include_columns: index.include_columns.clone(),
                            origin: index.origin.clone(),
                            definition: index.definition.clone(),
                            relation_sources: view.sources.clone(),
                            provenance: index.provenance,
                            allows_rewrite,
                        });
                    }
                    matched_indexes.sort_by(|a, b| a.name.cmp(&b.name));
                    if matched_indexes.is_empty() {
                        issues.push(format!(
                            "no physical index on `{}` has leading columns matching the hinted fields",
                            view.relation
                        ));
                    }
                }
                Some(_) => {}
            }
        }
        if hint.unique && !physical_unique_enforced && issues.is_empty() {
            issues.push(
                "declared unique hint is not backed by a valid, ready, non-partial physical unique index on exactly those columns"
                    .to_string(),
            );
        }
        out.push(IndexHintProvenance {
            entity_id: entity_id.to_string(),
            field_id: field.id.clone(),
            hint_id: hint.id.clone(),
            hint_fields: hint.fields.clone(),
            declared_unique: hint.unique,
            binding_id: binding.map(|binding| binding.id.clone()),
            physical_relation,
            mapped_columns,
            matched_indexes,
            physical_unique_enforced,
            issues,
        });
    }
    Ok(out)
}

/// Resolve all semantic index hints against a rich metadata snapshot.
pub fn resolve_index_hints(
    snapshot: &SemanticCatalogSnapshot,
    dialect: Dialect,
    metadata: &MetadataSnapshot,
) -> MetaResult<Vec<IndexHintProvenance>> {
    let mut out = Vec::new();
    for entity_id in snapshot.entities.keys() {
        let scope = SemanticScopeContext::new(dialect);
        let mut entity_hints = resolve_entity_hints(snapshot, entity_id, &scope, |relation| {
            Ok(find_relation(metadata, relation).map(view_from_relation))
        })?;
        out.append(&mut entity_hints);
    }
    out.sort_by(|a, b| {
        (
            a.entity_id.as_str(),
            a.field_id.as_str(),
            a.hint_id.as_str(),
        )
            .cmp(&(b.entity_id.as_str(), b.field_id.as_str(), b.hint_id.as_str()))
    });
    Ok(out)
}

fn lookup_provider_relation(
    provider: &dyn MetaProvider,
    relation: &TableName,
) -> MetaResult<Option<RelationIndexView>> {
    if let Some(rich) = provider.relation_metadata(relation)? {
        return Ok(Some(view_from_relation(&rich)));
    }
    let table = provider.table(relation)?;
    Ok(table.map(|table| view_from_table(relation, &table)))
}

/// Resolve index hints for one entity using a [`MetaProvider`].
///
/// The provider's rich [`RelationMetadata`] is preferred when available;
/// otherwise its compact [`TableDef`] indexes are used with their recorded
/// provenance (typically `Logical` for non-introspected metadata).
pub fn resolve_entity_index_hints_from_provider(
    snapshot: &SemanticCatalogSnapshot,
    entity_id: &str,
    dialect: Dialect,
    provider: &dyn MetaProvider,
) -> MetaResult<Vec<IndexHintProvenance>> {
    resolve_entity_index_hints_in_scope_from_provider(
        snapshot,
        entity_id,
        &SemanticScopeContext::new(dialect),
        provider,
    )
}

/// Scope-aware index-hint resolution for one entity.
pub fn resolve_entity_index_hints_in_scope_from_provider(
    snapshot: &SemanticCatalogSnapshot,
    entity_id: &str,
    scope: &SemanticScopeContext,
    provider: &dyn MetaProvider,
) -> MetaResult<Vec<IndexHintProvenance>> {
    if !snapshot.entities.contains_key(entity_id) {
        return Ok(Vec::new());
    }
    let mut out = resolve_entity_hints(snapshot, entity_id, scope, |relation| {
        lookup_provider_relation(provider, relation)
    })?;
    out.sort_by(|a, b| {
        (
            a.entity_id.as_str(),
            a.field_id.as_str(),
            a.hint_id.as_str(),
        )
            .cmp(&(b.entity_id.as_str(), b.field_id.as_str(), b.hint_id.as_str()))
    });
    Ok(out)
}

/// Resolve all entity index hints using a [`MetaProvider`].
pub fn resolve_index_hints_from_provider(
    snapshot: &SemanticCatalogSnapshot,
    dialect: Dialect,
    provider: &dyn MetaProvider,
) -> MetaResult<Vec<IndexHintProvenance>> {
    let mut out = Vec::new();
    for entity_id in snapshot.entities.keys() {
        let mut entity_hints =
            resolve_entity_index_hints_from_provider(snapshot, entity_id, dialect, provider)?;
        out.append(&mut entity_hints);
    }
    out.sort_by(|a, b| {
        (
            a.entity_id.as_str(),
            a.field_id.as_str(),
            a.hint_id.as_str(),
        )
            .cmp(&(b.entity_id.as_str(), b.field_id.as_str(), b.hint_id.as_str()))
    });
    Ok(out)
}

/// Indexed view of resolved provenance used by optimizer selection.
pub fn rewrite_safe_indexes(hints: &[IndexHintProvenance]) -> Vec<&PhysicalIndexProvenance> {
    let mut seen = BTreeMap::new();
    for hint in hints {
        for index in &hint.matched_indexes {
            if index.allows_rewrite && index.valid && index.ready && index.predicate.is_none() && index.expression_keys.is_empty() {
                seen.entry((index.name.clone(), index.relation.clone()))
                    .or_insert(index);
            }
        }
    }
    seen.into_values().collect()
}
