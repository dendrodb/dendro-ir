//! Dialect feature namespace prefixes + Allium source-alignment assertions.

use dendro_ir::channel::Dialect;
use dendro_ir::meta::{
    insert_dialect_attr, CatalogObjectMetadata, ColumnDialectAttrs, ConstraintDialectAttrs,
    DialectMetadataAttrs, IndexDialectAttrs, MetaValue, MetadataSnapshot, MysqlRelationAttrs,
    ObjectName, PgColumnAttrs, PgRelationAttrs, RelationDialectAttrs, RoutineKind,
    RoutineMetadata, SchemaDialectAttrs, SequenceMetadata, TriggerDialectAttrs, TypeMetadata,
    TypeObjectKind,
};
use dendro_ir::observe::{ObservabilityCapabilities, RelationObservation};

#[test]
fn dialect_metadata_attributes_carry_namespace_prefixes() {
    let pg_rel = RelationDialectAttrs::Pg(PgRelationAttrs {
        reloptions: Some("fillfactor=90".into()),
        force_row_security: Some(false),
        all_visible: Some(12),
        natts: Some(3),
        checks: Some(1),
        ..Default::default()
    });
    assert_eq!(pg_rel.namespace(), "pg");
    assert_eq!(pg_rel.qualified_key("reloptions"), "pg.reloptions");
    assert_eq!(pg_rel.qualified_key("natts"), "pg.natts");

    let mysql_rel = RelationDialectAttrs::Mysql(MysqlRelationAttrs {
        engine: Some("InnoDB".into()),
        max_data_length: Some(1024),
        ..Default::default()
    });
    assert_eq!(mysql_rel.namespace(), "mysql");
    assert_eq!(mysql_rel.qualified_key("engine"), "mysql.engine");

    let sqlite_rel = RelationDialectAttrs::Other {
        namespace: "sqlite".into(),
        attrs: Default::default(),
    };
    assert_eq!(sqlite_rel.qualified_key("strict"), "sqlite.strict");
    let duckdb_rel = RelationDialectAttrs::Other {
        namespace: "duckdb".into(),
        attrs: Default::default(),
    };
    assert_eq!(duckdb_rel.qualified_key("internal"), "duckdb.internal");

    let col = ColumnDialectAttrs::Pg(PgColumnAttrs {
        attstorage: Some("x".into()),
        attstattarget: Some(100),
        attoptions: Some("{k=v}".into()),
        ..Default::default()
    });
    assert_eq!(col.qualified_key("attstorage"), "pg.attstorage");
    let idx = IndexDialectAttrs::Other {
        namespace: "mysql".into(),
        attrs: Default::default(),
    };
    assert_eq!(idx.qualified_key("is_visible"), "mysql.is_visible");
    let con = ConstraintDialectAttrs::Other {
        namespace: "sqlite".into(),
        attrs: Default::default(),
    };
    assert_eq!(con.qualified_key("pragma_id"), "sqlite.pragma_id");
    let trg = TriggerDialectAttrs::Other {
        namespace: "pg".into(),
        attrs: Default::default(),
    };
    assert_eq!(trg.qualified_key("enabled_code"), "pg.enabled_code");
    let schema = SchemaDialectAttrs::Other {
        namespace: "duckdb".into(),
        attrs: Default::default(),
    };
    assert_eq!(schema.qualified_key("sql"), "duckdb.sql");
}

#[test]
fn comprehensive_catalog_objects_preserve_namespaced_attributes() {
    let mut attrs = Default::default();
    insert_dialect_attr(
        &mut attrs,
        "pg",
        "relkind",
        MetaValue::Text("sequence".into()),
    );
    assert!(attrs.contains_key("pg.relkind"));

    let mut obj = CatalogObjectMetadata {
        namespace: "pg".into(),
        kind: "operator".into(),
        name: ObjectName::qualified("public", "+"),
        parent: None,
        definition: Some("plpgsql".into()),
        attributes: Default::default(),
    };
    obj.insert_attr("oid", MetaValue::Int(17));
    obj.insert_attr("pg.already_prefixed", MetaValue::Bool(true));
    assert!(obj.attributes.contains_key("pg.oid"));
    assert!(obj.attributes.contains_key("pg.already_prefixed"));
    assert_eq!(obj.attributes["pg.oid"].as_i64(), Some(17));

    let mut snapshot = MetadataSnapshot::new(Dialect::Pg);
    snapshot.sequences.push(SequenceMetadata {
        name: ObjectName::qualified("public", "orders_id_seq"),
        increment: Some(2),
        ..Default::default()
    });
    snapshot.types.push(TypeMetadata {
        name: ObjectName::qualified("public", "order_status"),
        kind: TypeObjectKind::Enum,
        enum_values: vec!["new".into(), "paid".into()],
        ..Default::default()
    });
    snapshot.routines.push(RoutineMetadata {
        name: ObjectName::qualified("public", "touch()"),
        kind: RoutineKind::Function,
        language: Some("plpgsql".into()),
        returns_set: false,
        ..Default::default()
    });
    snapshot.catalog_objects.push(obj);

    let encoded = serde_json::to_string(&snapshot).unwrap();
    let decoded: MetadataSnapshot = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, snapshot);
    assert_eq!(decoded.sequences[0].increment, Some(2));
    assert_eq!(decoded.types[0].enum_values.len(), 2);
    assert_eq!(decoded.routines[0].language.as_deref(), Some("plpgsql"));
}

#[test]
fn source_aligned_dialect_structures_roundtrip_and_defaults_are_safe() {
    let pg = PgRelationAttrs {
        reloptions: Some("autovacuum_enabled=false".into()),
        replica_identity: Some("d".into()),
        is_partition: Some(true),
        row_security_enabled: Some(true),
        force_row_security: Some(false),
        is_populated: Some(true),
        has_index: Some(true),
        is_shared: Some(false),
        has_triggers: Some(true),
        has_subclass: Some(false),
        all_visible: Some(7),
        natts: Some(4),
        checks: Some(2),
    };
    let json = serde_json::to_string(&pg).unwrap();
    assert_eq!(serde_json::from_str::<PgRelationAttrs>(&json).unwrap(), pg);

    let mysql = MysqlRelationAttrs {
        engine: Some("InnoDB".into()),
        max_data_length: Some(u64::MAX),
        max_index_length: Some(4096),
        check_time: Some("NULL".into()),
        ..Default::default()
    };
    let json = serde_json::to_string(&mysql).unwrap();
    assert_eq!(
        serde_json::from_str::<MysqlRelationAttrs>(&json).unwrap(),
        mysql
    );

    let obs = RelationObservation {
        sequential_tuples_read: Some(100),
        hot_updates: Some(5),
        last_vacuum: Some("2026-12-17".into()),
        ..Default::default()
    };
    assert_eq!(obs.sequential_tuples_read, Some(100));
    assert!(ObservabilityCapabilities::default().runtime_relation_stats == false);
}

#[test]
fn allium_specs_encode_namespaced_source_aligned_features() {
    let metadata = include_str!("../spec/metadata.allium");
    for needle in [
        "\"pg.reloptions\"",
        "\"pg.attstorage\"",
        "\"pg.is_clustered\"",
        "\"mysql.engine\"",
        "\"mysql.character_octet_length\"",
        "\"mysql.is_visible\"",
        "\"sqlite.without_rowid\"",
        "\"duckdb.estimated_size\"",
        "pg_class.reloptions",
        "pg_attribute.attcompression",
        "pg_index.indisclustered",
        "information_schema",
        "\"pg.is_clustered\"",
    ] {
        assert!(metadata.contains(needle), "metadata.allium missing {needle}");
    }
    let observability = include_str!("../spec/observability.allium");
    for needle in [
        "\"pg.seq_scan\"",
        "\"pg.n_tup_hot_upd\"",
        "\"mysql.table_io_waits\"",
        "\"pg.search_path\"",
        "\"mysql.sql_mode\"",
        "pg_stat_user_tables",
        "performance_schema.table_io_waits_summary_by_table",
    ] {
        assert!(
            observability.contains(needle),
            "observability.allium missing {needle}"
        );
    }
    for spec in [metadata, observability] {
        assert!(spec.contains("namespace prefix"));
    }
}
