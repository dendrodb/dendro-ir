//! H9: DDL statements as commits, merged across branches.

use dendro_ir::catalog_ir::{apply_ddl, DdlStatement, SchemaChange};
use dendro_ir::meta::{ColumnDef, InMemoryCatalog, MetaProvider, Nullable, Scope, SqlType, TableDef, TableName};
use dendro_ir::txn::{Change, CommitGraph, TxnError};

fn table() -> TableDef {
    TableDef {
        name: TableName::simple("orders"),
        scope: Scope::Shared,
        columns: vec![ColumnDef {
            name: "id".to_string(),
            ty: SqlType::Int { bits: 64, signed: true },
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

fn column(name: &str) -> ColumnDef {
    ColumnDef {
        name: name.to_string(),
        ty: SqlType::Bool,
        raw: None,
        nullable: Nullable::Yes,
        default: None,
        generated: false,
        collation: None,
    }
}

#[test]
fn ddl_commits_merge_into_the_target_branch() {
    let mut graph = CommitGraph::new();
    let root = graph.create_branch("main", None).unwrap();
    let feature = graph.create_branch("feature", Some(root)).unwrap();
    graph
        .commit_changes_on(
            "main",
            vec![root],
            "diverge",
            vec![Change::insert(9, 1, vec![dendro_ir::scalar::Value::Int(1)])],
        )
        .unwrap();
    graph
        .commit_ddl_on(
            "feature",
            vec![feature],
            "create orders",
            vec![DdlStatement::CreateTable {
                def: table(),
                if_not_exists: false,
            }],
        )
        .unwrap();
    let txn = graph.begin_write("main").unwrap();
    let feature_head = graph.head("feature").unwrap();
    graph
        .merge_write_policy(&txn, feature_head, "merge")
        .expect("ddl merge");
    let ddl = graph.ddl_at("main");
    assert_eq!(ddl.len(), 1);

    let mut catalog = InMemoryCatalog::new(false);
    for statement in &ddl {
        apply_ddl(&mut catalog, statement).expect("apply ddl");
    }
    assert!(catalog.table(&TableName::simple("orders")).unwrap().is_some());
}

#[test]
fn divergent_ddl_on_the_same_object_conflicts() {
    let mut graph = CommitGraph::new();
    let root = graph.create_branch("main", None).unwrap();
    let feature = graph.create_branch("feature", Some(root)).unwrap();
    graph
        .commit_ddl_on(
            "main",
            vec![root],
            "add a",
            vec![DdlStatement::AlterTable {
                table: TableName::simple("orders"),
                change: SchemaChange::AddColumn {
                    def: column("a"),
                    after: None,
                },
            }],
        )
        .unwrap();
    graph
        .commit_ddl_on(
            "feature",
            vec![feature],
            "add b",
            vec![DdlStatement::AlterTable {
                table: TableName::simple("orders"),
                change: SchemaChange::AddColumn {
                    def: column("b"),
                    after: None,
                },
            }],
        )
        .unwrap();
    let txn = graph.begin_write("main").unwrap();
    let feature_head = graph.head("feature").unwrap();
    let error = graph
        .merge_write_policy(&txn, feature_head, "merge")
        .expect_err("DDL conflict");
    assert!(matches!(error, TxnError::DdlConflicts(_)), "{error:?}");
}
