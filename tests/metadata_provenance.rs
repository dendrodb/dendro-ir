//! Optimizer provenance gate: only physically enforced, local, verified
//! unique constraints/indexes may authorize correctness rewrites.

use std::collections::BTreeMap;

use dendro_ir::meta::{
    ColumnMetadata, ConstraintDialectAttrs, ConstraintKind, ConstraintMetadata,
    ConstraintProvenance, IndexColumnMetadata, IndexMetadata, IndexMethod,
    ObjectName, PgConstraintAttrs, RelationKind, RelationMeta,
    RelationMetadata, SortOrder, SqlType, TableDef, Nullable,
};

fn column(name: &str, primary: bool) -> ColumnMetadata {
    ColumnMetadata {
        name: name.into(),
        ordinal: 0,
        data_type: SqlType::Int { bits: 64, signed: true },
        raw_type: String::new(),
        nullable: Nullable::No,
        default: None,
        generated: false,
        generation_expression: None,
        identity: None,
        auto_increment: false,
        collation: None,
        charset: None,
        comment: None,
        hidden: false,
        primary_key: primary,
        dialect: None,
        extra: BTreeMap::new(),
    }
}

fn constraint(kind: ConstraintKind, columns: &[&str]) -> ConstraintMetadata {
    ConstraintMetadata {
        name: Some("c".into()),
        kind,
        columns: columns.iter().map(|s| (*s).to_string()).collect(),
        referenced: None,
        expression: None,
        deferrable: false,
        initially_deferred: false,
        enforced: Some(true),
        validated: Some(true),
        comment: None,
        dialect: None,
        options: BTreeMap::new(),
    }
}

fn unique_index(name: &str, columns: &[&str]) -> IndexMetadata {
    IndexMetadata {
        name: name.into(),
        relation: ObjectName::simple("orders"),
        method: IndexMethod::BTree,
        unique: true,
        primary: false,
        columns: columns
            .iter()
            .enumerate()
            .map(|(ordinal, name)| IndexColumnMetadata {
                ordinal: ordinal as u32,
                column: Some((*name).into()),
                expression: None,
                order: SortOrder::Asc,
                nulls: Default::default(),
                collation: None,
                opclass: None,
                prefix_length: None,
                included: false,
                extra: BTreeMap::new(),
            })
            .collect(),
        include_columns: Vec::new(),
        predicate: None,
        tablespace: None,
        comment: None,
        valid: true,
        ready: true,
        origin: None,
        definition: None,
        dialect: None,
        options: BTreeMap::new(),
    }
}

fn relation(sources: &[&str]) -> RelationMetadata {
    RelationMetadata {
        relation: RelationMeta {
            name: ObjectName::simple("orders"),
            kind: RelationKind::Table,
            ..Default::default()
        },
        columns: vec![column("id", true), column("order_no", false)],
        constraints: vec![constraint(ConstraintKind::Unique, &["order_no"])],
        indexes: vec![unique_index("uq_order_no", &["order_no"])],
        triggers: Vec::new(),
        statistics: None,
        sources: sources.iter().map(|s| (*s).to_string()).collect(),
        options: BTreeMap::new(),
    }
}

#[test]
fn only_introspected_physically_enforced_facts_authorize_rewrite() {
    let introspected = relation(&["introspect:pg"]);
    assert!(introspected.has_physical_source());
    assert_eq!(
        introspected.constraint_provenance(&introspected.constraints[0]),
        ConstraintProvenance::PhysicalEnforced
    );
    assert_eq!(
        introspected.index_provenance(&introspected.indexes[0]),
        ConstraintProvenance::PhysicalEnforced
    );
    let def = introspected.to_table_def(dendro_ir::meta::Scope::Shared);
    assert_eq!(def.primary_key_provenance, ConstraintProvenance::PhysicalEnforced);
    assert_eq!(def.constraints.unique[0].provenance, ConstraintProvenance::PhysicalEnforced);
    assert_eq!(def.indexes[0].provenance, ConstraintProvenance::PhysicalEnforced);
    assert!(def.has_rewrite_safe_unique_key(&["order_no".into()]));
    assert!(def.has_rewrite_safe_unique_key(&["id".into()]));

    // File/logical declarations never authorize synthesis.
    let file = relation(&["file:model.yaml"]);
    assert!(!file.has_physical_source());
    let file_def = file.to_table_def(dendro_ir::meta::Scope::Shared);
    assert_eq!(file_def.primary_key_provenance, ConstraintProvenance::Logical);
    assert_eq!(file_def.constraints.unique[0].provenance, ConstraintProvenance::Logical);
    assert_eq!(file_def.indexes[0].provenance, ConstraintProvenance::Logical);
    assert!(!file_def.has_rewrite_safe_unique_key(&["order_no".into()]));
    assert!(file_def.rewrite_safe_unique_keys().is_empty());
}

#[test]
fn inherited_partial_invalid_and_expression_indexes_fail_closed() {
    let mut inherited = constraint(ConstraintKind::Unique, &["order_no"]);
    inherited.dialect = Some(ConstraintDialectAttrs::Pg(PgConstraintAttrs {
        is_local: Some(false),
        inh_count: Some(1),
        ..Default::default()
    }));
    let rel = relation(&["introspect:pg"]);
    assert_eq!(
        rel.constraint_provenance(&inherited),
        ConstraintProvenance::Inherited
    );

    let mut partial = unique_index("uq_partial", &["order_no"]);
    partial.predicate = Some("order_no IS NOT NULL".into());
    assert_eq!(rel.index_provenance(&partial), ConstraintProvenance::Logical);

    let mut invalid = unique_index("uq_invalid", &["order_no"]);
    invalid.valid = false;
    assert_eq!(rel.index_provenance(&invalid), ConstraintProvenance::Logical);

    let mut expression = unique_index("uq_expr", &["order_no"]);
    expression.columns[0].column = None;
    expression.columns[0].expression = Some("lower(order_no)".into());
    assert_eq!(rel.index_provenance(&expression), ConstraintProvenance::Logical);

    let mut unverified = constraint(ConstraintKind::Unique, &["order_no"]);
    unverified.enforced = Some(false);
    assert_eq!(
        rel.constraint_provenance(&unverified),
        ConstraintProvenance::Logical
    );

    // Serialized legacy metadata defaults to Logical (fail closed), never
    // accidentally treated as a physically enforced fact.
    let parsed: TableDef = serde_json::from_str(
        r#"{"name":{"name":"t"},"scope":{"t":"shared"},"columns":[],"primary_key":["id"],"indexes":[{"name":"i","columns":["id"],"unique":true,"method":{"t":"b_tree"}}]}"#,
    )
    .expect("decode legacy table");
    assert_eq!(parsed.primary_key_provenance, ConstraintProvenance::Logical);
    assert_eq!(parsed.indexes[0].provenance, ConstraintProvenance::Logical);
    assert!(parsed.rewrite_safe_unique_keys().is_empty());
}
