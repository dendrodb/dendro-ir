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
            joins: BTreeMap::new(),
            fields: BTreeMap::from([
                (
                    "id".into(),
                    BindingFieldDef {
                        column: Some("id".into()),
                        expr: None,
                        json_path: None,
                        join: None,
                    },
                ),
                (
                    "order_no".into(),
                    BindingFieldDef {
                        column: Some("order_number".into()),
                        expr: None,
                        json_path: None,
                        join: None,
                    },
                ),
                (
                    "eco_level".into(),
                    BindingFieldDef {
                        column: Some("extmap".into()),
                        expr: None,
                        json_path: None,
                        join: None,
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

fn collection_snapshot() -> SemanticCatalogSnapshot {
    let mut snapshot = SemanticCatalogSnapshot::default();
    snapshot.scope = "default".into();
    snapshot.snapshot_id = "snap_coll".into();
    snapshot.entities.insert(
        "sales.order".into(),
        EntityDef {
            id: "sales.order".into(),
            label: None,
            versioning: RecordVersioning::Latest,
            extensible: Default::default(),
            keys: Vec::new(),
            fields: vec![
                SemanticFieldDef {
                    writable: false,
                    ..field("id", "integer")
                },
                SemanticFieldDef {
                    writable: false,
                    ..field("order_no", "string(16)")
                },
            ],
            provenance: Vec::new(),
        },
    );
    snapshot.entities.insert(
        "sales.order_line".into(),
        EntityDef {
            id: "sales.order_line".into(),
            label: None,
            versioning: RecordVersioning::Inherit,
            extensible: Default::default(),
            keys: Vec::new(),
            fields: vec![
                SemanticFieldDef {
                    writable: false,
                    ..field("id", "integer")
                },
                SemanticFieldDef {
                    writable: false,
                    ..field("order_id", "integer")
                },
            ],
            provenance: Vec::new(),
        },
    );
    snapshot.aggregates.insert(
        "sales.order".into(),
        AggregateDef {
            id: "sales.order".into(),
            label: None,
            root: "entity:sales.order".into(),
            extensible: Default::default(),
            members: vec![AggregateMemberDef {
                entity: "entity:sales.order_line".into(),
                role: MemberRole::Child,
                parent: Some("entity:sales.order".into()),
                ownership: Some("owned".into()),
                collection: Some("lines".into()),
                cardinality: Cardinality::Many,
                versioning: RecordVersioning::Inherit,
                join: AggregateJoin {
                    member_fields: vec!["entity:sales.order_line#order_id".into()],
                    parent_fields: vec!["entity:sales.order#id".into()],
                },
            }],
            provenance: Vec::new(),
        },
    );
    snapshot.views.insert(
        "sales.order.form".into(),
        ViewDef {
            id: "sales.order.form".into(),
            label: None,
            target: "aggregate:sales.order".into(),
            select: vec![ViewSelectItem {
                path: "*".into(),
                alias: None,
            }],
            exclude: Vec::new(),
            fields: vec![SemanticFieldDef {
                id: "line_count".into(),
                name: None,
                aliases: Vec::new(),
                type_name: "integer".into(),
                nullable: false,
                writable: false,
                sensitive: false,
                unique: false,
                default: None,
                derived: Some(SemanticExpr(serde_json::json!({
                    "op": "count",
                    "input": { "op": "collection", "ref": "lines" }
                }))),
                binding: None,
                index_hints: Vec::new(),
                annotations: BTreeMap::new(),
                extension_id: None,
            }],
            persistence: ViewPersistence::Inline,
            extensible: Default::default(),
            provenance: Vec::new(),
        },
    );
    let binding = |id: &str, target: &str, relation: &str, mappings: &[(&str, &str)]| BindingDef {
        id: id.into(),
        target: target.into(),
        scope: BindingScope::default(),
        relation: relation.into(),
        joins: BTreeMap::new(),
        fields: mappings
            .iter()
            .map(|(field_id, column)| {
                (
                    (*field_id).to_string(),
                    BindingFieldDef {
                        column: Some((*column).to_string()),
                        expr: None,
                        json_path: None,
                        join: None,
                    },
                )
            })
            .collect(),
        write: None,
        annotations: BTreeMap::new(),
        provenance: Vec::new(),
    };
    snapshot.bindings.insert(
        "any.order".into(),
        binding(
            "any.order",
            "entity:sales.order",
            "orders",
            &[("id", "id"), ("order_no", "order_number")],
        ),
    );
    snapshot.bindings.insert(
        "any.line".into(),
        binding(
            "any.line",
            "entity:sales.order_line",
            "order_lines",
            &[("id", "id"), ("order_id", "order_id")],
        ),
    );
    snapshot
}

#[test]
fn view_collection_count_resolves_member_binding_and_join() {
    let snapshot = collection_snapshot();
    let resolved = snapshot
        .resolve_relation("sales_order_form", Dialect::Pg)
        .expect("resolve view")
        .expect("view resolves");
    let line_count = resolved.column("line_count").expect("view derived field");
    assert_eq!(line_count.kind, ResolvedColumnKind::View);
    assert!(line_count.expr.is_some());
    assert_eq!(resolved.collections.len(), 1);
    let collection = &resolved.collections[0];
    assert_eq!(collection.name, "lines");
    assert_eq!(collection.member_entity, "entity:sales.order_line");
    assert_eq!(collection.binding_id.as_deref(), Some("any.line"));
    assert_eq!(collection.physical_relation.name, "order_lines");
    assert_eq!(collection.member_columns, vec!["order_id".to_string()]);
    assert_eq!(
        collection.parent_fields,
        vec!["entity:sales.order#id".to_string()]
    );

    let mut missing_member_binding = collection_snapshot();
    missing_member_binding.bindings.remove("any.line");
    let err = missing_member_binding
        .resolve_relation("sales_order_form", Dialect::Pg)
        .expect_err("missing member binding fails closed");
    assert!(err.message.contains("has no binding for dialect pg"), "{err}");
}

#[test]
fn binding_extension_table_join_resolves_column_join_metadata() {
    let mut snapshot = snapshot();
    let binding = snapshot
        .bindings
        .get_mut("prod.pg.sales_order")
        .expect("binding");
    binding.joins.insert(
        "esg".into(),
        BindingJoinDef {
            id: "esg".into(),
            relation: "order_esg".into(),
            kind: BindingJoinKind::Left,
            on: vec![BindingJoinColumnPair {
                left: "id".into(),
                right: "order_id".into(),
            }],
        },
    );
    let eco_mapping = binding.fields.get_mut("eco_level").expect("eco mapping");
    eco_mapping.column = Some("eco_level".into());
    eco_mapping.join = Some("esg".into());

    let resolved = snapshot
        .resolve_relation("sales_order", Dialect::Pg)
        .expect("resolve")
        .expect("entity resolves");
    let eco = resolved.column("eco_level").expect("eco column");
    assert_eq!(eco.physical_column.as_deref(), Some("eco_level"));
    let join = eco.join.as_ref().expect("resolved join");
    assert_eq!(join.join_id, "esg");
    assert_eq!(join.relation.name, "order_esg");
    assert_eq!(join.kind, BindingJoinKind::Left);
    assert_eq!(
        join.on,
        vec![BindingJoinColumnPair {
            left: "id".into(),
            right: "order_id".into()
        }]
    );

    let mut missing_join = snapshot;
    let binding = missing_join
        .bindings
        .get_mut("prod.pg.sales_order")
        .expect("binding");
    binding.fields.get_mut("eco_level").expect("eco").join = Some("missing".into());
    let err = missing_join
        .resolve_relation("sales_order", Dialect::Pg)
        .expect_err("unknown join must fail closed");
    assert!(err.message.contains("unknown join `missing`"), "{err}");
}

#[test]
fn resolved_relation_attaches_resource_policies() {
    let mut snapshot = snapshot();
    snapshot.policies.insert(
        "p.read".into(),
        PolicyDef {
            id: "p.read".into(),
            resource: "entity:sales.order".into(),
            fields: vec!["entity:sales.order#order_no".into()],
            actions: vec!["read".into()],
            effect: PolicyEffect::Allow,
            roles: vec!["reader".into()],
            condition: Some(SemanticExpr(serde_json::json!({
                "op": "eq",
                "args": [
                    { "op": "field", "ref": "entity:sales.order#id" },
                    { "op": "literal", "value": "x" }
                ]
            }))),
            extension_id: None,
            provenance: Vec::new(),
        },
    );
    snapshot.views.insert(
        "sales.order.view".into(),
        ViewDef {
            id: "sales.order.view".into(),
            label: None,
            target: "entity:sales.order".into(),
            select: Vec::new(),
            exclude: Vec::new(),
            fields: Vec::new(),
            persistence: ViewPersistence::Inline,
            extensible: Default::default(),
            provenance: Vec::new(),
        },
    );
    let resolved = snapshot
        .resolve_relation("sales_order", Dialect::Pg)
        .expect("resolve")
        .expect("entity resolves");
    assert_eq!(resolved.policies.len(), 1);
    assert_eq!(resolved.policies[0].id, "p.read");
    let view = snapshot
        .resolve_relation("sales_order_view", Dialect::Pg)
        .expect("resolve view")
        .expect("view resolves");
    assert_eq!(view.policies.len(), 1);
    assert_eq!(view.policies[0].id, "p.read");
}

#[test]
fn pinned_record_version_validates_and_uses_current_policy_snapshot() {
    let active = snapshot();
    let mut historical = active.clone();
    historical.snapshot_id = "snap_historical".into();
    historical.content_hash = "hash_historical".into();
    historical
        .entities
        .get_mut("sales.order")
        .expect("entity")
        .versioning = RecordVersioning::Pinned;
    // Historical binding points at an old physical column.
    historical
        .bindings
        .get_mut("prod.pg.sales_order")
        .expect("binding")
        .fields
        .get_mut("order_no")
        .expect("order_no")
        .column = Some("legacy_order_number".into());
    historical.policies.insert(
        "p.legacy".into(),
        PolicyDef {
            id: "p.legacy".into(),
            resource: "entity:sales.order".into(),
            fields: Vec::new(),
            actions: vec!["read".into()],
            effect: PolicyEffect::Allow,
            roles: Vec::new(),
            condition: None,
            extension_id: None,
            provenance: Vec::new(),
        },
    );

    let mut active_with_policy = active.clone();
    active_with_policy.snapshot_id = "snap_current".into();
    active_with_policy.content_hash = "hash_current".into();
    active_with_policy.policies.insert(
        "p.current".into(),
        PolicyDef {
            id: "p.current".into(),
            resource: "entity:sales.order".into(),
            fields: Vec::new(),
            actions: vec!["read".into()],
            effect: PolicyEffect::Allow,
            roles: vec!["reader".into()],
            condition: None,
            extension_id: None,
            provenance: Vec::new(),
        },
    );

    struct HistoryProvider {
        active: Arc<SemanticCatalogSnapshot>,
        historical: Arc<SemanticCatalogSnapshot>,
    }
    impl SemanticProvider for HistoryProvider {
        fn active_snapshot(
            &self,
        ) -> dendro_ir::meta::MetaResult<Option<Arc<SemanticCatalogSnapshot>>> {
            Ok(Some(self.active.clone()))
        }
        fn snapshot(
            &self,
            snapshot_id: &str,
        ) -> dendro_ir::meta::MetaResult<Option<Arc<SemanticCatalogSnapshot>>> {
            if snapshot_id == self.active.snapshot_id {
                Ok(Some(self.active.clone()))
            } else if snapshot_id == self.historical.snapshot_id {
                Ok(Some(self.historical.clone()))
            } else {
                Ok(None)
            }
        }
    }

    let provider = HistoryProvider {
        active: Arc::new(active_with_policy),
        historical: Arc::new(historical),
    };
    let version = PinnedRecordVersion::new(
        "entity:sales.order",
        "id=1",
        "snap_historical",
        "hash_historical",
    )
    .with_pinned_at("2026-01-01T00:00:00Z");
    version.validate().expect("valid pin");
    assert_eq!(provider.active_snapshot().unwrap().unwrap().record_versioning("entity:sales.order"), Some(RecordVersioning::Latest));
    assert_eq!(provider.snapshot("snap_historical").unwrap().unwrap().record_versioning("entity:sales.order"), Some(RecordVersioning::Pinned));
    let resolution = version.resolution();
    assert_eq!(resolution.snapshot_id, "snap_historical");
    assert!(resolution.current_policies_only);

    let resolved = provider
        .resolve_relation_at_snapshot("sales_order", Dialect::Pg, &version.snapshot_id)
        .expect("pinned resolve")
        .expect("entity resolves");
    assert_eq!(resolved.snapshot_id, "snap_historical");
    assert_eq!(
        resolved
            .column("order_no")
            .and_then(|column| column.physical_column.as_deref()),
        Some("legacy_order_number")
    );
    let policy_ids: Vec<&str> = resolved.policies.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(policy_ids, vec!["p.current"]);
    assert!(!policy_ids.contains(&"p.legacy"));

    let err = provider
        .resolve_relation_at_snapshot("sales_order", Dialect::Pg, "snap_missing")
        .expect_err("missing historical snapshot fails closed");
    assert!(err.message.contains("not available"), "{err}");

    let mut bad = version.clone();
    bad.record_key.clear();
    assert!(bad.validate().is_err());
    let mut bad = version;
    bad.object_id = "sales.order".into();
    assert!(bad.validate().is_err());
}
