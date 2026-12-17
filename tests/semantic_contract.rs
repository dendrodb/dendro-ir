//! Semantic layer contract: compiled snapshot resolution + record versioning
//! naming, bound to the text-declaration design in docs/DESIGN-semantic-layer.md.

use std::collections::BTreeMap;
use std::sync::Arc;

use dendro_ir::channel::Dialect;
use dendro_ir::semantic::*;

fn field(id: &str, type_name: &str) -> SemanticFieldDef {
    SemanticFieldDef {
        id: id.into(),
        name: None,
        aliases: Vec::new(),
        type_name: type_name.into(),
        nullable: true,
        writable: true,
        sensitive: false,
        unique: false,
        default: None,
        derived: None,
        binding: None,
        index_hints: Vec::new(),
        annotations: BTreeMap::new(),
        extension_id: None,
    }
}

fn snapshot() -> SemanticCatalogSnapshot {
    let mut snapshot = SemanticCatalogSnapshot::default();
    snapshot.scope = "default".into();
    snapshot.snapshot_id = "snap_test".into();
    snapshot.entities.insert(
        "sales.order".into(),
        EntityDef {
            id: "sales.order".into(),
            label: Some("Sales Order".into()),
            versioning: RecordVersioning::Latest,
            extensible: ExtensibleCapabilities {
                fields: true,
                ..Default::default()
            },
            keys: vec![SemanticKeyDef {
                fields: vec!["id".into()],
                primary: true,
            }],
            fields: vec![
                field("id", "uuid"),
                field("order_no", "string(32)"),
                SemanticFieldDef {
                    derived: Some(SemanticExpr(serde_json::json!({
                        "op": "upper",
                        "args": [{ "op": "field", "ref": "entity:sales.order#order_no" }]
                    }))),
                    ..field("display_no", "string(32)")
                },
            ],
            provenance: Vec::new(),
        },
    );
    snapshot.extensions.insert(
        "acme.esg".into(),
        ExtensionDef {
            id: "acme.esg".into(),
            version: Some("1.0.0".into()),
            namespace: Some("acme".into()),
            owner: None,
            target: "entity:sales.order".into(),
            fields: vec![SemanticFieldDef {
                extension_id: Some("acme.esg".into()),
                ..field("eco_level", "string(1)")
            }],
            expose: Vec::new(),
            members: Vec::new(),
            provenance: Vec::new(),
        },
    );
    snapshot.bindings.insert(
        "prod.pg.sales_order".into(),
        BindingDef {
            id: "prod.pg.sales_order".into(),
            target: "entity:sales.order".into(),
            scope: BindingScope {
                dialect: Some(Dialect::Pg),
                deployment: None,
                tenant: None,
            },
            relation: "orders".into(),
            fields: BTreeMap::from([
                (
                    "id".into(),
                    BindingFieldDef {
                        column: Some("id".into()),
                        expr: None,
                        json_path: None,
                    },
                ),
                (
                    "order_no".into(),
                    BindingFieldDef {
                        column: Some("order_number".into()),
                        expr: None,
                        json_path: None,
                    },
                ),
                (
                    "eco_level".into(),
                    BindingFieldDef {
                        column: Some("extmap".into()),
                        expr: None,
                        json_path: None,
                    },
                ),
            ]),
            write: None,
            annotations: BTreeMap::new(),
            provenance: Vec::new(),
        },
    );
    snapshot
}

#[test]
fn versioning_names_are_latest_pinned_inherit() {
    assert_eq!(
        serde_json::from_str::<RecordVersioning>("\"latest\"").unwrap(),
        RecordVersioning::Latest
    );
    assert_eq!(
        serde_json::from_str::<RecordVersioning>("\"pinned\"").unwrap(),
        RecordVersioning::Pinned
    );
    assert_eq!(
        serde_json::from_str::<RecordVersioning>("\"inherit\"").unwrap(),
        RecordVersioning::Inherit
    );
    assert_eq!(
        serde_json::to_string(&RecordVersioning::Pinned).unwrap(),
        "\"pinned\""
    );
}

#[test]
fn entity_resolves_after_physical_miss_and_exposes_binding_columns() {
    let snapshot = snapshot();
    let resolved = snapshot
        .resolve_relation("sales_order", Dialect::Pg)
        .unwrap()
        .expect("entity should resolve through binding");
    assert_eq!(resolved.object_kind, SemanticObjectKind::Entity);
    assert_eq!(resolved.object_id, "entity:sales.order");
    assert_eq!(resolved.snapshot_id, "snap_test");
    assert_eq!(resolved.binding_id.as_deref(), Some("prod.pg.sales_order"));
    assert_eq!(resolved.physical_relation.name, "orders");
    assert_eq!(resolved.versioning, RecordVersioning::Latest);

    let order_no = resolved.column("order_no").expect("base field");
    assert_eq!(order_no.kind, ResolvedColumnKind::Base);
    assert_eq!(order_no.physical_column.as_deref(), Some("order_number"));

    let eco = resolved.column("eco_level").expect("extension field");
    assert_eq!(eco.kind, ResolvedColumnKind::Extension);
    assert_eq!(eco.extension_id.as_deref(), Some("acme.esg"));
    assert_eq!(eco.physical_column.as_deref(), Some("extmap"));

    let derived = resolved.column("display_no").expect("derived field");
    assert_eq!(derived.kind, ResolvedColumnKind::Derived);
    assert_eq!(derived.type_name, "string(32)");
    assert_eq!(
        derived
            .expr
            .as_ref()
            .and_then(|expr| expr.value().get("op"))
            .and_then(|op| op.as_str()),
        Some("upper")
    );

    // A known entity with no binding for the requested dialect fails closed
    // rather than falling through to an unresolved physical name.
    let err = snapshot
        .resolve_relation("sales_order", Dialect::Mysql)
        .expect_err("missing dialect binding must not resolve as physical");
    assert!(err.message.contains("no binding for dialect mysql"), "{err}");
}

#[test]
fn provider_lookup_is_separate_from_physical_metadata() {
    struct Provider(Arc<SemanticCatalogSnapshot>);
    impl SemanticProvider for Provider {
        fn active_snapshot(&self) -> dendro_ir::meta::MetaResult<Option<Arc<SemanticCatalogSnapshot>>> {
            Ok(Some(self.0.clone()))
        }
    }

    let provider = Provider(Arc::new(snapshot()));
    let resolved = provider
        .resolve_relation("sales_order", Dialect::Pg)
        .unwrap()
        .unwrap();
    assert_eq!(resolved.object_kind, SemanticObjectKind::Entity);
    assert!(provider
        .resolve_relation("orders", Dialect::Pg)
        .unwrap()
        .is_none());
    assert_eq!(
        provider.semantic_names().unwrap().into_iter().collect::<Vec<_>>(),
        vec!["sales.order".to_string()]
    );
}
