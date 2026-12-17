//! H9: online index build lifecycle, resume, and old-index retirement.

use dendro_ir::catalog_ir::{
    apply_ddl, index_build_plan, DdlStatement, IndexBuild, IndexPhase,
};
use dendro_ir::exec_plan::{ExecOp, FragmentId, SinkKind, SourceKind};
use dendro_ir::meta::{
    ColumnDef, IndexDef, IndexMethod, InMemoryCatalog, MetaProvider, Nullable, Scope, SqlType,
    TableDef, TableName,
};
use dendro_ir::payload::ScanSpec;

fn table() -> TableDef {
    TableDef {
        name: TableName::simple("orders"),
        scope: Scope::Shared,
        columns: vec![
            ColumnDef {
                name: "id".to_string(),
                ty: SqlType::Int { bits: 64, signed: true },
                raw: None,
                nullable: Nullable::No,
                default: None,
                generated: false,
                collation: None,
            },
            ColumnDef {
                name: "customer".to_string(),
                ty: SqlType::Text { max: None, padded: false },
                raw: None,
                nullable: Nullable::Yes,
                default: None,
                generated: false,
                collation: None,
            },
        ],
        constraints: Default::default(),
        primary_key: vec!["id".to_string()],
        primary_key_provenance: dendro_ir::meta::ConstraintProvenance::PhysicalEnforced,
        indexes: vec![IndexDef {
            name: "orders_customer_old".to_string(),
            columns: vec!["customer".to_string()],
            unique: false,
            method: IndexMethod::BTree,
            provenance: dendro_ir::meta::ConstraintProvenance::Logical,
        }],
        value_types: vec![],
        ext_fields: vec![],
        checks: vec![],
        sources: vec![],
    }
}

#[test]
fn interrupted_build_resumes_from_the_recorded_phase_and_progress() {
    let mut build = IndexBuild::new(7, 3, 1_000);
    build.record_backfill(400);
    assert_eq!(build.phase, IndexPhase::Backfill);
    assert_eq!(build.progress_percent(), 40);

    // The host persists phase + progress; a restart decodes them and continues.
    let snapshot = serde_json::to_string(&build).expect("serialize");
    let mut resumed: IndexBuild = serde_json::from_str(&snapshot).expect("deserialize");
    assert_eq!(resumed, build);
    assert_eq!(resumed.progress_percent(), 40);

    resumed.record_backfill(600);
    assert_eq!(resumed.progress_percent(), 100);
    resumed.advance();
    assert_eq!(resumed.phase, IndexPhase::Swap);
    resumed.advance();
    assert!(resumed.is_done());
}

#[test]
fn build_plan_pins_the_table_and_index_so_a_resume_targets_the_same_object() {
    let plan = index_build_plan(7, 3);
    plan.validate().expect("valid plan");
    let fragment = plan.fragment(FragmentId(0));
    let source = fragment
        .operators
        .iter()
        .find(|operator| matches!(operator.op, ExecOp::Source(SourceKind::CurrentRange)))
        .expect("base scan");
    assert_eq!(ScanSpec::decode(&source.payload).unwrap().table, 7);
    let sink = fragment
        .operators
        .iter()
        .find(|operator| matches!(operator.op, ExecOp::Sink(SinkKind::Insert)))
        .expect("index sink");
    assert_eq!(sink.payload, vec![3]);

    let resumed = IndexBuild::new(7, 3, 1_000);
    let snapshot = serde_json::to_string(&resumed).expect("serialize");
    let decoded: IndexBuild = serde_json::from_str(&snapshot).expect("deserialize");
    assert_eq!((decoded.table, decoded.index), (7, 3));
}

#[test]
fn swapping_in_a_new_index_retires_the_old_one_through_catalog_ddl() {
    let mut catalog = InMemoryCatalog::new(false);
    catalog.put_table(table());

    let drop_old = DdlStatement::DropIndex {
        table: TableName::simple("orders"),
        name: "orders_customer_old".to_string(),
        if_exists: false,
    };
    apply_ddl(&mut catalog, &drop_old).expect("drop old index");
    let stored = catalog
        .table(&TableName::simple("orders"))
        .unwrap()
        .expect("table still exists");
    assert!(stored.indexes.is_empty(), "old index retired");

    let missing = apply_ddl(&mut catalog, &drop_old).expect_err("already dropped");
    assert_eq!(missing.state, "42P01");
}
