//! A3: catalog/txn are a second-layer contract, not SSA ops.
//!
//! DDL and row changes share one commit graph; schema rules are enforced by
//! the catalog layer; the SSA registry never exposes CREATE/BEGIN as ops.

use dendro_ir::catalog_ir::{
    apply_ddl, apply_schema_change, DdlStatement, SchemaChange,
};
use dendro_ir::meta::{
    ColumnDef, InMemoryCatalog, MetaProvider, Nullable, Scope, SqlType, TableDef, TableName,
};
use dendro_ir::txn::{Change, CommitGraph};
use dendro_ir::ops::lookup_op;
use dendro_ir::scalar::Value;

fn table() -> TableDef {
    TableDef {
        name: TableName::simple("orders"),
        scope: Scope::Shared,
        columns: vec![ColumnDef {
            name: "id".to_string(),
            ty: SqlType::Int {
                bits: 64,
                signed: true,
            },
            raw: None,
            nullable: Nullable::No,
            default: None,
            generated: false,
            collation: None,
        }],
        constraints: Default::default(),
        primary_key: vec!["id".to_string()],
        primary_key_provenance: dendro_ir::meta::ConstraintProvenance::PhysicalEnforced,
        indexes: vec![],
        value_types: vec![],
        ext_fields: vec![],
        checks: vec![],
        sources: vec![],
    }
}

fn column(name: &str, nullable: Nullable) -> ColumnDef {
    ColumnDef {
        name: name.to_string(),
        ty: SqlType::Bool,
        raw: None,
        nullable,
        default: None,
        generated: false,
        collation: None,
    }
}

#[test]
fn ddl_and_row_changes_share_one_commit_graph() {
    let mut graph = CommitGraph::new();
    let root = graph.create_branch("main", None).unwrap();
    let head = graph
        .commit_ddl_on(
            "main",
            vec![root],
            "create orders",
            vec![DdlStatement::CreateTable {
                def: table(),
                if_not_exists: false,
            }],
        )
        .unwrap();
    let head = graph
        .commit_changes_on(
            "main",
            vec![head],
            "insert order 1",
            vec![Change::insert(9, 1, vec![Value::Int(1)])],
        )
        .unwrap();

    let commit = graph.commit(head).expect("head commit");
    assert_eq!(commit.ddl.len(), 0, "row commit carries no DDL");
    assert_eq!(commit.changes.len(), 1);
    assert_eq!(graph.ddl_at("main").len(), 1, "DDL remains visible on the branch");
}

#[test]
fn merged_ddl_and_rows_reach_one_catalog_snapshot() {
    let mut graph = CommitGraph::new();
    let root = graph.create_branch("main", None).unwrap();
    let created = graph
        .commit_ddl_on(
            "main",
            vec![root],
            "create orders",
            vec![DdlStatement::CreateTable {
                def: table(),
                if_not_exists: false,
            }],
        )
        .unwrap();
    let feature = graph.create_branch("feature", Some(created)).unwrap();
    graph
        .commit_ddl_on(
            "feature",
            vec![feature],
            "add note",
            vec![DdlStatement::AlterTable {
                table: TableName::simple("orders"),
                change: SchemaChange::AddColumn {
                    def: column("note", Nullable::Yes),
                    after: None,
                },
            }],
        )
        .unwrap();
    let main_head = graph.head("main").unwrap();
    graph
        .commit_changes_on(
            "main",
            vec![main_head],
            "insert order 1",
            vec![Change::insert(9, 1, vec![Value::Int(1)])],
        )
        .unwrap();

    let txn = graph.begin_write("main").unwrap();
    let feature_head = graph.head("feature").unwrap();
    graph
        .merge_write_policy(&txn, feature_head, "merge ddl")
        .expect("ddl merge");

    let mut catalog = InMemoryCatalog::new(false);
    for statement in graph.ddl_history("main") {
        apply_ddl(&mut catalog, &statement).expect("apply ddl");
    }
    let orders = catalog
        .table(&TableName::simple("orders"))
        .unwrap()
        .expect("orders exists");
    assert!(orders.columns.iter().any(|column| column.name == "note"));
    assert!(orders.columns.iter().any(|column| column.name == "id"));
}

#[test]
fn catalog_layer_owns_schema_validation() {
    let err = apply_schema_change(
        &table(),
        &SchemaChange::AddColumn {
            def: column("required", Nullable::No),
            after: None,
        },
    )
    .expect_err("NOT NULL without a default must be rejected by the catalog layer");
    assert!(err.message.contains("NOT NULL"), "{err:?}");
}

#[test]
fn ssa_registry_does_not_expose_ddl_or_transaction_ops() {
    for name in [
        "std.create_table",
        "std.drop_table",
        "std.alter_table",
        "std.begin",
        "std.commit",
        "std.rollback",
    ] {
        assert!(
            lookup_op(name).is_none(),
            "`{name}` must stay outside the SSA registry (ADR-001)"
        );
    }
}
