//! Semantic layer contract: compiled snapshot resolution + record versioning
//! naming, bound to the text-declaration design in docs/DESIGN-semantic-layer.md.

use std::collections::BTreeMap;
use std::sync::Arc;

use dendro_ir::channel::Dialect;
use dendro_aef::semantic::*;
use dendro_aef::semantic::AggregateDeletePolicy;
use dendro_aef::semantic::RulePhase;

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
        labels: Default::default(),
        constraints: Vec::new(),
    }
}

fn snapshot() -> SemanticCatalogSnapshot {
    let mut snapshot = SemanticCatalogSnapshot::default();
    snapshot.scope = "default".into();
    snapshot.snapshot_id = "snap_test".into();
    snapshot.entities.insert(
        "sales.order".into(),
        EntityDef {
            labels: Default::default(),
            constraints: Vec::new(),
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
            lifecycle: ExtensionLifecycle::Active,
            target: "entity:sales.order".into(),
            fields: vec![SemanticFieldDef {
                extension_id: Some("acme.esg".into()),
                ..field("eco_level", "string(1)")
            }],
            field_lifecycle: Vec::new(),
            field_groups: Vec::new(),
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
                        members: BTreeMap::new(),
                    },
                ),
                (
                    "order_no".into(),
                    BindingFieldDef {
                        column: Some("order_number".into()),
                        expr: None,
                        json_path: None,
                        join: None,
                        members: BTreeMap::new(),
                    },
                ),
                (
                    "eco_level".into(),
                    BindingFieldDef {
                        column: Some("extmap".into()),
                        expr: None,
                        json_path: None,
                        join: None,
                        members: BTreeMap::new(),
                    },
                ),
            ]),
            field_groups: Vec::new(),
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
            labels: Default::default(),
            constraints: Vec::new(),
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
            labels: Default::default(),
            constraints: Vec::new(),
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
            delete_policy: AggregateDeletePolicy::Cascade,
            soft_delete_field: None,
            soft_delete_value: None,
            members: vec![AggregateMemberDef {
                entity: "entity:sales.order_line".into(),
                role: MemberRole::Child,
                parent: Some("entity:sales.order".into()),
                ownership: Some("owned".into()),
                collection: Some("lines".into()),
                cardinality: Cardinality::Many,
                versioning: RecordVersioning::Inherit,
                delete_policy: AggregateDeletePolicy::Cascade,
                soft_delete_field: None,
                soft_delete_value: None,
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
                labels: Default::default(),
                constraints: Vec::new(),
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
                        members: BTreeMap::new(),
                    },
                )
            })
            .collect(),
        field_groups: Vec::new(),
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
fn binding_field_group_mapping_preserves_provenance_and_combines_paths() {
    assert_eq!(
        combine_json_paths(Some("esg"), "metrics.carbon").unwrap(),
        "esg.metrics.carbon"
    );
    assert_eq!(
        combine_json_paths(None, "eco[\"display.name\"]").unwrap(),
        "eco[\"display.name\"]"
    );
    assert!(combine_json_paths(Some("esg"), "$absolute").is_err());
    assert!(combine_json_paths(Some("esg"), "").is_err());

    let mut snapshot = snapshot();
    snapshot
        .extensions
        .get_mut("acme.esg")
        .expect("extension")
        .field_groups = vec![ExtensionFieldGroup {
        id: "extmap".into(),
        fields: vec!["eco_level".into()],
    }];
    let binding = snapshot
        .bindings
        .get_mut("prod.pg.sales_order")
        .expect("binding");
    binding.fields.get_mut("eco_level").expect("eco").column = Some("extmap".into());
    binding.fields.get_mut("eco_level").expect("eco").json_path =
        Some("esg.eco".into());
    binding.field_groups = vec![BindingFieldGroupDef {
        extension_id: "acme.esg".into(),
        group_id: "extmap".into(),
        column: Some("extmap".into()),
        json_path: Some("esg".into()),
        join: None,
        fields: BTreeMap::from([(
            "eco_level".into(),
            BindingFieldGroupMemberDef {
                column: None,
                json_path: Some("eco".into()),
            },
        )]),
    }];
    let resolved = snapshot
        .resolve_relation("sales_order", Dialect::Pg)
        .expect("resolve")
        .expect("entity resolves");
    let eco = resolved.column("eco_level").expect("eco column");
    assert_eq!(eco.physical_column.as_deref(), Some("extmap"));
    assert_eq!(eco.json_path.as_deref(), Some("esg.eco"));
    assert_eq!(eco.field_group_id.as_deref(), Some("extmap"));
    assert_eq!(eco.field_group_extension_id.as_deref(), Some("acme.esg"));
    let group = resolved
        .field_groups
        .iter()
        .find(|group| group.extension_id == "acme.esg" && group.id == "extmap")
        .expect("resolved field group");
    assert_eq!(group.binding_id.as_deref(), Some("prod.pg.sales_order"));
    assert_eq!(group.column.as_deref(), Some("extmap"));
    assert_eq!(group.json_path.as_deref(), Some("esg"));
    let serialized = serde_json::to_value(&resolved).expect("serialize");
    let round_trip: ResolvedSemanticRelation =
        serde_json::from_value(serialized).expect("round trip");
    assert_eq!(round_trip.column("eco_level").unwrap().field_group_id.as_deref(), Some("extmap"));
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
            parent: None,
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
            mask: None,
            lane: None,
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
            mask: None,
            lane: None,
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
            mask: None,
            lane: None,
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

#[test]
fn entity_and_view_statistics_resolve_from_observability_with_provenance() {
    use dendro_ir::feedback::StatsFreshness;
    use dendro_ir::meta::ObjectName;
    use dendro_ir::observe::{InMemoryObservability, ObservabilityProvider, RelationObservation};

    let mut snapshot = snapshot();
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

    let mut obs = InMemoryObservability::new();
    let relation = ObjectName::simple("orders");
    let base_obs = RelationObservation {
        relation: relation.clone(),
        estimated_rows: Some(120),
        live_rows: Some(130),
        ..Default::default()
    };
    obs.record_relation(base_obs.clone());
    let entity_stats = snapshot
        .resolve_relation_statistics("sales_order", Dialect::Pg, &obs, 0.5)
        .expect("resolve stats")
        .expect("entity stats");
    assert_eq!(entity_stats.object_kind, SemanticObjectKind::Entity);
    assert_eq!(entity_stats.object_id, "entity:sales.order");
    assert_eq!(entity_stats.snapshot_id, "snap_test");
    assert_eq!(entity_stats.physical_relation.name, "orders");
    assert_eq!(entity_stats.estimated_rows, Some(120));
    assert_eq!(entity_stats.live_rows, Some(130));
    assert_eq!(entity_stats.row_estimate(), Some(120));
    assert_eq!(entity_stats.source.as_deref(), Some("observability"));
    assert_eq!(entity_stats.observability_epoch, obs.epoch());
    assert!(!entity_stats.stale);
    assert!(entity_stats.usable);

    let view_stats = snapshot
        .resolve_relation_statistics("sales_order_view", Dialect::Pg, &obs, 0.5)
        .expect("resolve view stats")
        .expect("view stats");
    assert_eq!(view_stats.object_kind, SemanticObjectKind::View);
    assert_eq!(view_stats.object_id, "view:sales.order.view");
    assert_eq!(view_stats.estimated_rows, Some(120));
    assert!(view_stats.usable);

    // Stale statistics stay provenance-tagged but are not usable for rewrites.
    obs.record_relation(RelationObservation {
        relation: relation.clone(),
        estimated_rows: Some(120),
        live_rows: Some(900),
        stats_freshness: Some(StatsFreshness::new(120, 900, 0.25)),
        ..Default::default()
    });
    let stale = snapshot
        .resolve_relation_statistics("sales_order", Dialect::Pg, &obs, 0.25)
        .unwrap()
        .unwrap();
    assert!(stale.stale);
    assert!(!stale.usable);
    assert!(!stale.cost_usable());
    assert_eq!(stale.source.as_deref(), Some("observability"));

    // Missing observation: fail closed (unusable, no source).
    let empty = InMemoryObservability::new();
    let missing = snapshot
        .resolve_relation_statistics("sales_order", Dialect::Pg, &empty, 0.25)
        .unwrap()
        .unwrap();
    assert!(!missing.usable);
    assert!(missing.source.is_none());
    assert_eq!(missing.row_estimate(), None);

    // Unqualified binding relation matches a unique schema-qualified
    // observation (embedded runtime records `main.orders`).
    let mut qualified = InMemoryObservability::new();
    qualified.record_relation(RelationObservation {
        relation: ObjectName::qualified("main", "orders"),
        estimated_rows: Some(7),
        ..Default::default()
    });
    let fallback = snapshot
        .resolve_relation_statistics("sales_order", Dialect::Pg, &qualified, 0.25)
        .unwrap()
        .unwrap();
    assert_eq!(fallback.estimated_rows, Some(7));
    assert!(fallback.usable);
}

#[test]
fn cost_aware_inner_join_decision_swaps_only_with_fresh_same_epoch_stats() {
    let swapped = decide_inner_join_swap(
        true,
        true,
        false,
        false,
        9,
        9,
        Some(1000),
        Some(10),
    );
    assert!(swapped.applied);
    assert_eq!(swapped.reason, "swap_inner_join_smaller_left");
    assert_eq!(swapped.left_rows_before, Some(1000));
    assert_eq!(swapped.right_rows_after, Some(1000));
    assert_eq!(swapped.stats_epoch, Some(9));
    assert_eq!(swapped.left_rows_after, Some(10));

    let already_small = decide_inner_join_swap(
        true, true, false, false, 1, 1, Some(10), Some(1000),
    );
    assert!(!already_small.applied);
    assert_eq!(already_small.reason, "current_order_not_worse");

    let equal = decide_inner_join_swap(true, true, false, false, 1, 1, Some(10), Some(10));
    assert!(!equal.applied);
    assert_eq!(equal.reason, "equal_row_estimates");

    let stale = decide_inner_join_swap(true, true, true, false, 1, 1, Some(10), Some(1));
    assert!(!stale.applied);
    assert_eq!(stale.reason, "statistics_stale");

    let unusable = decide_inner_join_swap(true, false, false, false, 1, 1, Some(10), Some(1));
    assert!(!unusable.applied);
    assert_eq!(unusable.reason, "statistics_unavailable");

    let epoch = decide_inner_join_swap(true, true, false, false, 1, 2, Some(10), Some(1));
    assert!(!epoch.applied);
    assert_eq!(epoch.reason, "observability_epoch_mismatch");

    let no_rows = decide_inner_join_swap(true, true, false, false, 1, 1, Some(10), None);
    assert!(!no_rows.applied);
    assert_eq!(no_rows.reason, "rows_unavailable");
}

#[test]
fn draft_lifecycle_contract_and_aggregate_boundary_entities() {
    assert!(DraftStatus::Open.is_mutable());
    assert!(!DraftStatus::Validated.is_mutable());
    assert!(DraftStatus::Open.can_transition_to(DraftStatus::Validated));
    assert!(DraftStatus::Open.can_transition_to(DraftStatus::Discarded));
    assert!(DraftStatus::Validated.can_transition_to(DraftStatus::Committed));
    assert!(DraftStatus::Validated.can_transition_to(DraftStatus::Discarded));
    assert!(!DraftStatus::Open.can_transition_to(DraftStatus::Committed));
    assert!(!DraftStatus::Committed.can_transition_to(DraftStatus::Discarded));
    assert!(DraftStatus::Discarded.is_terminal());

    let mut snap = snapshot();
    snap.aggregates.insert(
        "sales.order".into(),
        AggregateDef {
            id: "sales.order".into(),
            label: None,
            root: "entity:sales.order".into(),
            extensible: Default::default(),
            delete_policy: AggregateDeletePolicy::Cascade,
            soft_delete_field: None,
            soft_delete_value: None,
            members: vec![AggregateMemberDef {
                entity: "entity:sales.order_line".into(),
                role: MemberRole::Child,
                parent: Some("entity:sales.order".into()),
                ownership: Some("owned".into()),
                collection: Some("lines".into()),
                cardinality: Cardinality::Many,
                versioning: RecordVersioning::Inherit,
                delete_policy: AggregateDeletePolicy::Cascade,
                soft_delete_field: None,
                soft_delete_value: None,
                join: AggregateJoin {
                    member_fields: vec!["entity:sales.order_line#order_id".into()],
                    parent_fields: vec!["entity:sales.order#id".into()],
                },
            }],
            provenance: Vec::new(),
        },
    );
    snap.extensions.insert(
        "acme.order_esg".into(),
        ExtensionDef {
            id: "acme.order_esg".into(),
            version: Some("1.0".into()),
            namespace: Some("acme".into()),
            owner: None,
            lifecycle: ExtensionLifecycle::Active,
            target: "aggregate:sales.order".into(),
            fields: Vec::new(),
            field_lifecycle: Vec::new(),
            field_groups: Vec::new(),
            expose: Vec::new(),
            members: vec![AggregateMemberDef {
                entity: "entity:acme.esg".into(),
                role: MemberRole::Extension,
                parent: Some("entity:sales.order".into()),
                ownership: Some("owned".into()),
                collection: Some("esg".into()),
                cardinality: Cardinality::One,
                versioning: RecordVersioning::Inherit,
                delete_policy: AggregateDeletePolicy::Cascade,
                soft_delete_field: None,
                soft_delete_value: None,
                join: AggregateJoin::default(),
            }],
            provenance: Vec::new(),
        },
    );
    let members = snap.aggregate_member_defs("sales.order");
    assert_eq!(members.len(), 2);
    assert!(members.iter().any(|m| m.entity == "entity:sales.order_line"));
    assert!(members.iter().any(|m| m.entity == "entity:acme.esg"));
    assert_eq!(
        snap.draft_boundary_entities("sales.order").unwrap(),
        vec![
            "entity:sales.order".to_string(),
            "entity:acme.esg".to_string(),
            "entity:sales.order_line".to_string(),
        ]
    );
    assert!(snap.draft_boundary_entities("missing").is_none());
}

#[test]
fn package_contract_and_extension_table_binding_resolution() {
    let mut snap = snapshot();
    snap.packages.insert(
        "acme.esg".into(),
        PackageDef {
            id: "acme.esg".into(),
            version: Some("1.0.0".into()),
            namespace: Some("acme".into()),
            label: None,
            description: Some("ESG package".into()),
            dependencies: vec![PackageDependency {
                id: "core.erp".into(),
                version: Some("1.0.0".into()),
            }],
            extensions: vec!["acme.esg".into()],
            views: vec![],
            bindings: vec!["acme.esg.audit_binding".into()],
            policies: vec![],
            types: vec![],
            extension_tables: vec!["acme.esg.audit".into()],
            rules: vec!["acme.esg.rule".into()],
            actions: vec!["acme.esg.action".into()],
            provenance: vec!["package.yaml".into()],
        },
    );
    assert_eq!(snap.package("package:acme.esg").unwrap().version.as_deref(), Some("1.0.0"));
    assert_eq!(snap.package("acme.esg").unwrap().id, "acme.esg");

    snap.extension_tables.insert(
        "acme.esg.audit".into(),
        ExtensionTableDef {
            id: "acme.esg.audit".into(),
            label: None,
            fields: vec![
                field("order_id", "uuid"),
                SemanticFieldDef {
                    writable: false,
                    sensitive: true,
                    ..field("note", "string(64)")
                },
            ],
            provenance: vec!["table.yaml".into()],
        },
    );
    snap.bindings.insert(
        "acme.esg.audit_binding".into(),
        BindingDef {
            id: "acme.esg.audit_binding".into(),
            target: "extension_table:acme.esg.audit".into(),
            scope: BindingScope {
                dialect: Some(Dialect::Sqlite),
                deployment: None,
                tenant: None,
            },
            relation: "acme_order_audit".into(),
            joins: BTreeMap::new(),
            fields: BTreeMap::from([
                (
                    "order_id".into(),
                    BindingFieldDef {
                        column: Some("order_id".into()),
                        expr: None,
                        json_path: None,
                        join: None,
                        members: BTreeMap::new(),
                    },
                ),
                (
                    "note".into(),
                    BindingFieldDef {
                        column: Some("audit_note".into()),
                        expr: None,
                        json_path: None,
                        join: None,
                        members: BTreeMap::new(),
                    },
                ),
            ]),
            field_groups: Vec::new(),
            write: None,
            annotations: BTreeMap::new(),
            provenance: Vec::new(),
        },
    );
    let resolved = snap
        .resolve_extension_table("extension_table:acme.esg.audit", Dialect::Sqlite)
        .expect("resolve extension table")
        .expect("table exists");
    assert_eq!(resolved.id, "acme.esg.audit");
    assert_eq!(resolved.binding_id.as_deref(), Some("acme.esg.audit_binding"));
    assert_eq!(resolved.physical_relation.as_ref().unwrap().name, "acme_order_audit");
    assert_eq!(resolved.columns.len(), 2);
    assert_eq!(resolved.columns[1].physical_column.as_deref(), Some("audit_note"));
    assert!(resolved.columns[1].sensitive);

    // No binding in another dialect yields logical schema without physical target.
    let logical = snap
        .resolve_extension_table("acme.esg.audit", Dialect::Pg)
        .unwrap()
        .unwrap();
    assert!(logical.binding_id.is_none());
    assert!(logical.physical_relation.is_none());

    let rule = SemanticRuleDef {
        id: "acme.esg.rule".into(),
        target: "entity:sales.order".into(),
        when: None,
        condition: SemanticExpr(serde_json::json!({
            "op": "eq",
            "args": [
                { "op": "field", "ref": "entity:sales.order#id" },
                { "op": "literal", "value": "x" }
            ]
        })),
        phase: RulePhase::Invariant,
        severity: RuleSeverity::Error,
        message: Some("must match".into()),
        actions: vec!["acme.esg.action".into()],
        provenance: Vec::new(),
    };
    snap.rules.insert(rule.id.clone(), rule);
    let action = SemanticActionDef {
        id: "acme.esg.action".into(),
        target: "entity:sales.order".into(),
        when: None,
        effect: ActionEffect::EmitEvent {
            event: "acme.esg.review".into(),
            payload: BTreeMap::new(),
        },
        provenance: Vec::new(),
    };
    snap.actions.insert(action.id.clone(), action);
    assert_eq!(snap.rule("rule:acme.esg.rule").unwrap().severity, RuleSeverity::Error);
    assert_eq!(snap.action("action:acme.esg.action").unwrap().effect.kind(), "emit_event");
}

#[test]
fn field_mask_and_rls_lane_matrix_contract() {
    let redact = FieldMaskDef::Redact {
        replacement: Some("***".into()),
    };
    assert_eq!(redact.kind(), "redact");
    assert_eq!(redact.default_replacement(), "***");
    let partial = FieldMaskDef::Partial {
        keep_prefix: 2,
        keep_suffix: 2,
        replacement: None,
    };
    assert_eq!(partial.kind(), "partial");
    assert_eq!(partial.default_replacement(), "*");

    let matrix = rls_lane_matrix();
    assert_eq!(matrix.len(), 4);
    let pg = matrix.iter().find(|row| row.dialect == Dialect::Pg).unwrap();
    assert!(pg.native_row_security && pg.native_column_privileges && pg.semantic_filter);
    for dialect in [Dialect::Mysql, Dialect::Sqlite, Dialect::Duckdb] {
        let row = matrix.iter().find(|row| row.dialect == dialect).unwrap();
        assert!(!row.native_row_security);
        assert!(row.semantic_filter);
        assert_eq!(row.default_lane, RlsLane::SemanticFilter);
        assert!(resolve_rls_lane(dialect, Some(RlsLane::NativeRls), true).is_err());
    }
    assert_eq!(
        resolve_rls_lane(Dialect::Pg, None, false).unwrap(),
        RlsLane::SemanticFilter
    );
    assert_eq!(
        resolve_rls_lane(Dialect::Pg, Some(RlsLane::NativeRls), true).unwrap(),
        RlsLane::NativeRls
    );
    assert!(resolve_rls_lane(Dialect::Pg, Some(RlsLane::NativeRls), false).is_err());
}


#[test]
fn native_rls_attestation_scopes_policy_relation_and_dialect() {
    let mut policy = PolicyDef {
        id: "row.tenant".into(),
        resource: "entity:sales.order".into(),
        fields: Vec::new(),
        actions: vec!["read".into(), "write".into()],
        effect: PolicyEffect::Allow,
        roles: vec!["clerk".into()],
        condition: Some(SemanticExpr(serde_json::json!({
            "op": "eq",
            "args": [
                { "op": "field", "ref": "entity:sales.order#tenant_id" },
                { "op": "literal", "value": 42 }
            ]
        }))),
        mask: None,
        lane: Some(RlsLane::NativeRls),
        extension_id: None,
        provenance: Vec::new(),
    };

    // No attestation: explicit PG native lane fails closed.
    let err = resolve_policy_rls_lane(Dialect::Pg, &policy, "public.orders", None)
        .expect_err("missing attestation");
    assert!(err.message.contains("explicit database-native RLS attestation"), "{}", err.message);

    // Attestation scope defaults to all relations for attested policies, but
    // still requires explicit non-empty policy ids.
    let broad = NativeRlsAttestation::new(Dialect::Pg, ["row.tenant"]);
    assert!(broad.validate().is_ok());
    assert!(broad.attests_policy("row.tenant"));
    assert!(broad.attests_relation("any.relation"));
    assert!(!broad.covers("row.other", "orders"));
    assert_eq!(
        resolve_policy_rls_lane(Dialect::Pg, &policy, "public.orders", Some(&broad)).unwrap(),
        RlsLane::NativeRls
    );

    // Relation-scoped attestation matches case-insensitively and rejects
    // uncovered physical relations.
    let scoped = NativeRlsAttestation::new(Dialect::Pg, ["row.tenant"])
        .with_relation("public.orders")
        .with_provenance(["deployment:pg-native-rls"]);
    assert!(scoped.covers("row.tenant", "PUBLIC.ORDERS"));
    let report =
        resolve_policy_rls_lane_report(Dialect::Pg, &policy, "public.orders", Some(&scoped))
            .unwrap();
    assert_eq!(report.dialect, Dialect::Pg);
    assert_eq!(report.policy_id, "row.tenant");
    assert_eq!(report.physical_relation, "public.orders");
    assert_eq!(report.requested_lane, Some(RlsLane::NativeRls));
    assert!(report.attested && report.policy_covered && report.relation_covered);
    assert_eq!(report.resolved_lane, RlsLane::NativeRls);
    assert!(!report.fail_closed);
    assert_eq!(
        resolve_policy_rls_lane(Dialect::Pg, &policy, "public.orders", Some(&scoped)).unwrap(),
        RlsLane::NativeRls
    );
    let err = resolve_policy_rls_lane(Dialect::Pg, &policy, "public.other", Some(&scoped))
        .expect_err("uncovered relation");
    assert!(err.message.contains("not covered by native RLS attestation"), "{}", err.message);

    // Policy coverage is explicit: another policy id is not attested.
    let other_policy = NativeRlsAttestation::new(Dialect::Pg, ["row.other"]);
    let err = resolve_policy_rls_lane(Dialect::Pg, &policy, "public.orders", Some(&other_policy))
        .expect_err("uncovered policy");
    assert!(err.message.contains("not covered by native RLS attestation"), "{}", err.message);

    // Wrong attestation dialect and empty attestation fail closed.
    let wrong_dialect = NativeRlsAttestation::new(Dialect::Mysql, ["row.tenant"]);
    let err = resolve_policy_rls_lane(
        Dialect::Pg,
        &policy,
        "public.orders",
        Some(&wrong_dialect),
    )
    .expect_err("dialect mismatch");
    assert!(err.message.contains("does not match output dialect"), "{}", err.message);
    let empty = NativeRlsAttestation::new(Dialect::Pg, Vec::<String>::new());
    assert!(empty.validate().is_err());
    let err = resolve_policy_rls_lane(Dialect::Pg, &policy, "public.orders", Some(&empty))
        .expect_err("empty attestation");
    assert!(err.message.contains("at least one policy id"), "{}", err.message);

    // Non-PG dialects fail closed as unsupported even with a matching attestation.
    for dialect in [Dialect::Mysql, Dialect::Sqlite, Dialect::Duckdb] {
        let attestation = NativeRlsAttestation::new(dialect, ["row.tenant"]);
        let err = resolve_policy_rls_lane(dialect, &policy, "orders", Some(&attestation))
            .expect_err("non-PG native lane unsupported");
        assert!(err.message.contains("unsupported for dialect"), "{}", err.message);
        let err = resolve_policy_rls_lane(dialect, &policy, "orders", None)
            .expect_err("non-PG native lane unsupported without attestation");
        assert!(err.message.contains("unsupported for dialect"), "{}", err.message);
    }

    // Semantic filter lane remains available regardless of attestation.
    policy.lane = None;
    policy.id = "row.semantic".into();
    let semantic_report =
        resolve_policy_rls_lane_report(Dialect::Pg, &policy, "public.orders", None).unwrap();
    assert_eq!(semantic_report.requested_lane, None);
    assert!(!semantic_report.attested && !semantic_report.policy_covered);
    assert_eq!(semantic_report.resolved_lane, RlsLane::SemanticFilter);
    assert_eq!(
        resolve_policy_rls_lane(Dialect::Pg, &policy, "public.orders", None).unwrap(),
        RlsLane::SemanticFilter
    );
    assert_eq!(
        resolve_policy_rls_lane(Dialect::Pg, &policy, "public.orders", Some(&broad)).unwrap(),
        RlsLane::SemanticFilter
    );
    for dialect in [Dialect::Mysql, Dialect::Sqlite, Dialect::Duckdb] {
        assert_eq!(
            resolve_policy_rls_lane(dialect, &policy, "orders", None).unwrap(),
            RlsLane::SemanticFilter
        );
    }
}


#[test]
fn policy_audit_matrix_reports_lanes_masks_and_fail_closed_entries() {
    let mut snap = snapshot();
    snap.policies.insert(
        "p.semantic".into(),
        PolicyDef {
            id: "p.semantic".into(),
            resource: "entity:sales.order".into(),
            fields: Vec::new(),
            actions: vec!["read".into()],
            effect: PolicyEffect::Allow,
            roles: Vec::new(),
            condition: Some(SemanticExpr(serde_json::json!({
                "op": "eq",
                "args": [
                    { "op": "field", "ref": "entity:sales.order#id" },
                    { "op": "literal", "value": "1" }
                ]
            }))),
            mask: None,
            lane: None,
            extension_id: None,
            provenance: vec!["model.yaml".into()],
        },
    );
    snap.policies.insert(
        "p.mask".into(),
        PolicyDef {
            id: "p.mask".into(),
            resource: "entity:sales.order".into(),
            fields: vec!["entity:sales.order#order_no".into()],
            actions: vec!["read".into()],
            effect: PolicyEffect::Allow,
            roles: vec!["finance".into()],
            condition: None,
            mask: Some(FieldMaskDef::Redact {
                replacement: Some("***".into()),
            }),
            lane: Some(RlsLane::SemanticFilter),
            extension_id: None,
            provenance: vec!["model.yaml".into()],
        },
    );
    snap.policies.insert(
        "p.native".into(),
        PolicyDef {
            id: "p.native".into(),
            resource: "entity:sales.order".into(),
            fields: Vec::new(),
            actions: vec!["read".into(), "write".into()],
            effect: PolicyEffect::Allow,
            roles: vec!["clerk".into()],
            condition: Some(SemanticExpr(serde_json::json!({
                "op": "eq",
                "args": [
                    { "op": "field", "ref": "entity:sales.order#id" },
                    { "op": "literal", "value": "1" }
                ]
            }))),
            mask: None,
            lane: Some(RlsLane::NativeRls),
            extension_id: None,
            provenance: vec!["model.yaml".into()],
        },
    );

    let attestation = NativeRlsAttestation::new(Dialect::Pg, ["p.native"])
        .with_relation("orders")
        .with_provenance(["deployment:pg-rls"]);
    let matrix = build_policy_audit_matrix(&snap, Dialect::Pg, Some(&attestation));
    assert_eq!(matrix.snapshot_id, "snap_test");
    assert_eq!(matrix.dialect, Dialect::Pg);
    assert_eq!(matrix.entries.len(), 3);
    assert_eq!(matrix.semantic_filter_count, 2);
    assert_eq!(matrix.native_rls_count, 1);
    assert_eq!(matrix.fail_closed_count, 0);
    assert_eq!(matrix.masked_count, 1);
    assert_eq!(matrix.row_condition_count, 2);
    assert_eq!(matrix.field_policy_count, 1);
    assert_eq!(matrix.lanes.len(), 4);
    let native = matrix.entries.iter().find(|e| e.policy_id == "p.native").unwrap();
    assert_eq!(native.requested_lane, Some(RlsLane::NativeRls));
    assert_eq!(native.effective_lane, Some(RlsLane::NativeRls));
    assert!(native.attested && !native.fail_closed && native.reason.is_none());
    let masked = matrix.entries.iter().find(|e| e.policy_id == "p.mask").unwrap();
    assert_eq!(masked.mask_kind.as_deref(), Some("redact"));
    assert_eq!(masked.effective_lane, Some(RlsLane::SemanticFilter));
    assert!(!masked.attested && !masked.fail_closed);

    // Missing attestation fails the native policy closed in the audit matrix.
    let matrix = build_policy_audit_matrix(&snap, Dialect::Pg, None);
    let native = matrix.entries.iter().find(|e| e.policy_id == "p.native").unwrap();
    assert!(native.fail_closed);
    assert_eq!(native.effective_lane, None);
    assert!(native.reason.as_deref().unwrap_or("").contains("attestation"));
    assert_eq!(matrix.fail_closed_count, 1);
    assert_eq!(matrix.native_rls_count, 0);

    // Non-PG dialect fails native lane closed as unsupported.
    let sqlite_att = NativeRlsAttestation::new(Dialect::Sqlite, ["p.native"])
        .with_relation("orders");
    let matrix = build_policy_audit_matrix(&snap, Dialect::Sqlite, Some(&sqlite_att));
    let native = matrix.entries.iter().find(|e| e.policy_id == "p.native").unwrap();
    assert!(native.fail_closed);
    assert!(native.reason.as_deref().unwrap_or("").contains("unsupported for dialect"));
    assert_eq!(matrix.fail_closed_count, 1);
}


#[test]
fn json_path_parser_supports_complex_quoted_keys_and_nested_indices() {
    assert_eq!(
        parse_json_path("account.tier").unwrap(),
        vec![
            JsonPathSegment::Key { key: "account".into() },
            JsonPathSegment::Key { key: "tier".into() }
        ]
    );
    assert_eq!(
        parse_json_path("items.0.code").unwrap(),
        vec![
            JsonPathSegment::Key { key: "items".into() },
            JsonPathSegment::Index { index: 0 },
            JsonPathSegment::Key { key: "code".into() }
        ]
    );
    assert_eq!(
        parse_json_path("items[0][12].code").unwrap(),
        vec![
            JsonPathSegment::Key { key: "items".into() },
            JsonPathSegment::Index { index: 0 },
            JsonPathSegment::Index { index: 12 },
            JsonPathSegment::Key { key: "code".into() }
        ]
    );
    assert_eq!(
        parse_json_path("$['meta']['display name'].value").unwrap(),
        vec![
            JsonPathSegment::Key { key: "meta".into() },
            JsonPathSegment::Key { key: "display name".into() },
            JsonPathSegment::Key { key: "value".into() }
        ]
    );
    assert_eq!(
        parse_json_path(r#"meta["a.b"]["x.b\"y"]["0"]"#).unwrap(),
        vec![
            JsonPathSegment::Key { key: "meta".into() },
            JsonPathSegment::Key { key: "a.b".into() },
            JsonPathSegment::Key { key: "x.b\"y".into() },
            JsonPathSegment::Key { key: "0".into() }
        ]
    );
    assert_eq!(
        parse_json_path(r#"meta["\u0061"]["\uD83D\uDE00"]"#).unwrap(),
        vec![
            JsonPathSegment::Key { key: "meta".into() },
            JsonPathSegment::Key { key: "a".into() },
            JsonPathSegment::Key { key: "😀".into() }
        ]
    );
    let err = parse_json_path("bad..path").unwrap_err();
    assert!(err.message.contains("empty segment"), "{}", err.message);
    assert!(parse_json_path("").is_err());
    assert!(parse_json_path("meta[").is_err());
    assert!(parse_json_path("meta[\"unterminated]").is_err());
    assert!(parse_json_path("meta[]").is_err());
    assert!(parse_json_path("meta[\"bad\\q\"]").is_err());
    assert!(parse_json_path("meta[\"\\u12\"]").is_err());
}

#[test]
fn composite_member_resolution_expands_multi_column_and_nested_json_bindings() {
    let mut snapshot = SemanticCatalogSnapshot::default();
    snapshot.scope = "default".into();
    snapshot.snapshot_id = "snap_composite".into();
    snapshot.types.insert(
        "common.Geo".into(),
        SemanticTypeDef {
            id: "common.Geo".into(),
            form: SemanticTypeForm::Struct,
            fields: vec![
                SemanticTypeField {
                    id: "lat".into(),
                    type_name: "string(16)".into(),
                    nullable: false,
                },
                SemanticTypeField {
                    id: "lng".into(),
                    type_name: "string(16)".into(),
                    nullable: false,
                },
            ],
            variants: Vec::new(),
            provenance: Vec::new(),
        },
    );
    snapshot.types.insert(
        "common.Address".into(),
        SemanticTypeDef {
            id: "common.Address".into(),
            form: SemanticTypeForm::Struct,
            fields: vec![
                SemanticTypeField {
                    id: "street".into(),
                    type_name: "string(64)".into(),
                    nullable: false,
                },
                SemanticTypeField {
                    id: "geo".into(),
                    type_name: "type:common.Geo".into(),
                    nullable: true,
                },
            ],
            variants: Vec::new(),
            provenance: Vec::new(),
        },
    );
    snapshot.types.insert(
        "common.Money".into(),
        SemanticTypeDef {
            id: "common.Money".into(),
            form: SemanticTypeForm::Struct,
            fields: vec![
                SemanticTypeField {
                    id: "amount".into(),
                    type_name: "decimal(18,2)".into(),
                    nullable: false,
                },
                SemanticTypeField {
                    id: "currency".into(),
                    type_name: "string(3)".into(),
                    nullable: false,
                },
            ],
            variants: Vec::new(),
            provenance: Vec::new(),
        },
    );
    let mut entity = EntityDef {
        labels: Default::default(),
        constraints: Vec::new(),
id: "invoice".into(),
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
                ..field("address", "type:common.Address")
            },
            SemanticFieldDef {
                writable: false,
                ..field("json_address", "type:common.Address")
            },
            SemanticFieldDef {
                writable: false,
                ..field("money", "type:common.Money")
            },
        ],
        provenance: Vec::new(),
    };
    entity
        .fields
        .iter_mut()
        .for_each(|field| field.writable = false);
    snapshot.entities.insert("invoice".into(), entity);
    let nested_member = |column: &str| BindingFieldDef {
        column: Some(column.into()),
        expr: None,
        json_path: None,
        join: None,
        members: BTreeMap::new(),
    };
    let mut geo_members = BTreeMap::new();
    geo_members.insert("lat".into(), nested_member("geo_lat"));
    geo_members.insert("lng".into(), nested_member("geo_lng"));
    let mut address_members = BTreeMap::new();
    address_members.insert("street".into(), nested_member("street_col"));
    address_members.insert(
        "geo".into(),
        BindingFieldDef {
            column: None,
            expr: None,
            json_path: None,
            join: None,
            members: geo_members,
        },
    );
    snapshot.bindings.insert(
        "b.invoice".into(),
        BindingDef {
            id: "b.invoice".into(),
            target: "entity:invoice".into(),
            scope: BindingScope::default(),
            relation: "invoices".into(),
            joins: BTreeMap::new(),
            fields: BTreeMap::from([
                ("id".into(), nested_member("id")),
                (
                    "address".into(),
                    BindingFieldDef {
                        column: None,
                        expr: None,
                        json_path: None,
                        join: None,
                        members: address_members,
                    },
                ),
                (
                    "json_address".into(),
                    BindingFieldDef {
                        column: Some("addr_payload".into()),
                        expr: None,
                        json_path: Some("addr".into()),
                        join: None,
                        members: BTreeMap::new(),
                    },
                ),
                (
                    "money".into(),
                    BindingFieldDef {
                        column: Some("money_payload".into()),
                        expr: None,
                        json_path: Some("money".into()),
                        join: None,
                        members: BTreeMap::new(),
                    },
                ),
            ]),
            field_groups: Vec::new(),
            write: None,
            annotations: BTreeMap::new(),
            provenance: Vec::new(),
        },
    );

    let resolved = snapshot
        .resolve_relation("invoice", Dialect::Pg)
        .expect("resolve")
        .expect("invoice resolves");
    let address = resolved.column("address").expect("address column");
    assert_eq!(address.kind, ResolvedColumnKind::Base);
    assert!(address.physical_column.is_none());
    assert!(address.json_path.is_none());
    let street = &address.members["street"];
    assert_eq!(street.type_name, "string(64)");
    assert_eq!(street.physical_column.as_deref(), Some("street_col"));
    assert!(street.json_path.is_none());
    let geo = &address.members["geo"];
    assert!(geo.physical_column.is_none());
    assert_eq!(geo.members["lat"].physical_column.as_deref(), Some("geo_lat"));
    assert_eq!(geo.members["lng"].physical_column.as_deref(), Some("geo_lng"));

    let json_address = resolved.column("json_address").expect("json address");
    assert_eq!(json_address.physical_column.as_deref(), Some("addr_payload"));
    assert_eq!(json_address.json_path.as_deref(), Some("addr"));
    assert_eq!(
        json_address.members["street"].json_path.as_deref(),
        Some("addr.street")
    );
    let json_geo = &json_address.members["geo"];
    assert_eq!(
        json_geo.members["lat"].json_path.as_deref(),
        Some("addr.geo.lat")
    );
    assert_eq!(
        json_geo.members["lat"].physical_column.as_deref(),
        Some("addr_payload")
    );

    let money = resolved.column("money").expect("money column");
    assert_eq!(
        money.members["amount"].json_path.as_deref(),
        Some("money.amount")
    );
    assert_eq!(
        money.members["currency"].json_path.as_deref(),
        Some("money.currency")
    );
}


#[test]
fn multi_hop_binding_join_chain_resolves_parent_metadata() {
    let mut snap = snapshot();
    snap.entities
        .get_mut("sales.order")
        .expect("entity")
        .fields
        .push(SemanticFieldDef {
            writable: false,
            ..field("metric_score", "string(16)")
        });
    let binding = snap
        .bindings
        .get_mut("prod.pg.sales_order")
        .expect("binding");
    binding.joins.insert(
        "esg".into(),
        BindingJoinDef {
            id: "esg".into(),
            parent: None,
            relation: "order_esg".into(),
            kind: BindingJoinKind::Left,
            on: vec![BindingJoinColumnPair {
                left: "id".into(),
                right: "order_id".into(),
            }],
        },
    );
    binding.joins.insert(
        "metrics".into(),
        BindingJoinDef {
            id: "metrics".into(),
            parent: Some("esg".into()),
            relation: "order_metrics".into(),
            kind: BindingJoinKind::Inner,
            on: vec![
                BindingJoinColumnPair {
                    left: "metric_id".into(),
                    right: "id".into(),
                },
                BindingJoinColumnPair {
                    left: "tenant_id".into(),
                    right: "tenant_id".into(),
                },
            ],
        },
    );
    let field_mapping = |column: &str, join: &str| BindingFieldDef {
        column: Some(column.into()),
        expr: None,
        json_path: None,
        join: Some(join.into()),
        members: BTreeMap::new(),
    };
    binding
        .fields
        .insert("eco_level".into(), field_mapping("eco_level", "esg"));
    binding
        .fields
        .insert("metric_score".into(), field_mapping("score", "metrics"));

    let resolved = snap
        .resolve_relation("sales_order", Dialect::Pg)
        .expect("resolve")
        .expect("entity resolves");
    let esg = resolved.column("eco_level").expect("esg column");
    let esg_join = esg.join.as_ref().expect("esg join");
    assert_eq!(esg_join.join_id, "esg");
    assert_eq!(esg_join.parent, None);
    assert_eq!(esg_join.kind, BindingJoinKind::Left);
    let metric = resolved.column("metric_score").expect("metric column");
    assert_eq!(metric.physical_column.as_deref(), Some("score"));
    let metric_join = metric.join.as_ref().expect("metric join");
    assert_eq!(metric_join.join_id, "metrics");
    assert_eq!(metric_join.parent.as_deref(), Some("esg"));
    assert_eq!(metric_join.relation.name, "order_metrics");
    assert_eq!(metric_join.kind, BindingJoinKind::Inner);
    assert_eq!(metric_join.on.len(), 2);
}

#[test]
fn nested_aggregate_collection_resolves_multi_hop_path_and_join_chain() {
    let mut snap = SemanticCatalogSnapshot::default();
    snap.scope = "default".into();
    snap.snapshot_id = "snap_nested_coll".into();
    let entity = |id: &str, versioning: RecordVersioning, fields: &[(&str, &str)]| EntityDef {
        labels: Default::default(),
        constraints: Vec::new(),
id: id.into(),
        label: None,
        versioning,
        extensible: Default::default(),
        keys: Vec::new(),
        fields: fields
            .iter()
            .map(|(field_id, type_name)| SemanticFieldDef {
                writable: false,
                ..field(field_id, type_name)
            })
            .collect(),
        provenance: Vec::new(),
    };
    snap.entities.insert(
        "sales.order".into(),
        entity(
            "sales.order",
            RecordVersioning::Latest,
            &[("id", "integer"), ("order_no", "string(16)")],
        ),
    );
    snap.entities.insert(
        "sales.order_line".into(),
        entity(
            "sales.order_line",
            RecordVersioning::Inherit,
            &[("id", "integer"), ("order_id", "integer")],
        ),
    );
    snap.entities.insert(
        "sales.order_note".into(),
        entity(
            "sales.order_note",
            RecordVersioning::Inherit,
            &[("id", "integer"), ("line_id", "integer"), ("body", "string(64)")],
        ),
    );
    snap.aggregates.insert(
        "sales.order".into(),
        AggregateDef {
            id: "sales.order".into(),
            label: None,
            root: "entity:sales.order".into(),
            extensible: Default::default(),
            delete_policy: AggregateDeletePolicy::Cascade,
            soft_delete_field: None,
            soft_delete_value: None,
            members: vec![
                AggregateMemberDef {
                    entity: "entity:sales.order_line".into(),
                    role: MemberRole::Child,
                    parent: Some("entity:sales.order".into()),
                    ownership: Some("owned".into()),
                    collection: Some("lines".into()),
                    cardinality: Cardinality::Many,
                    versioning: RecordVersioning::Inherit,
                    delete_policy: AggregateDeletePolicy::Cascade,
                    soft_delete_field: None,
                    soft_delete_value: None,
                    join: AggregateJoin {
                        member_fields: vec!["entity:sales.order_line#order_id".into()],
                        parent_fields: vec!["entity:sales.order#id".into()],
                    },
                },
                AggregateMemberDef {
                    entity: "entity:sales.order_note".into(),
                    role: MemberRole::Detail,
                    parent: Some("entity:sales.order_line".into()),
                    ownership: Some("owned".into()),
                    collection: Some("notes".into()),
                    cardinality: Cardinality::Many,
                    versioning: RecordVersioning::Inherit,
                    delete_policy: AggregateDeletePolicy::Cascade,
                    soft_delete_field: None,
                    soft_delete_value: None,
                    join: AggregateJoin {
                        member_fields: vec!["entity:sales.order_note#line_id".into()],
                        parent_fields: vec!["entity:sales.order_line#id".into()],
                    },
                },
            ],
            provenance: Vec::new(),
        },
    );
    let view_field = |id: &str, collection: &str| SemanticFieldDef {
        id: id.into(),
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
            "input": { "op": "collection", "ref": collection }
        }))),
        binding: None,
        index_hints: Vec::new(),
        annotations: BTreeMap::new(),
        extension_id: None,
        labels: Default::default(),
        constraints: Vec::new(),
    };
    snap.views.insert(
        "sales.order.form".into(),
        ViewDef {
            id: "sales.order.form".into(),
            label: None,
            target: "aggregate:sales.order".into(),
            select: vec![
                ViewSelectItem {
                    path: "*".into(),
                    alias: None,
                },
                ViewSelectItem {
                    path: "notes.*".into(),
                    alias: Some("note".into()),
                },
            ],
            exclude: Vec::new(),
            fields: vec![view_field("line_count", "lines"), view_field("note_count", "notes")],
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
                        members: BTreeMap::new(),
                    },
                )
            })
            .collect(),
        field_groups: Vec::new(),
        write: None,
        annotations: BTreeMap::new(),
        provenance: Vec::new(),
    };
    snap.bindings.insert(
        "b.order".into(),
        binding(
            "b.order",
            "entity:sales.order",
            "orders",
            &[("id", "id"), ("order_no", "order_number")],
        ),
    );
    snap.bindings.insert(
        "b.line".into(),
        binding(
            "b.line",
            "entity:sales.order_line",
            "order_lines",
            &[("id", "line_id"), ("order_id", "order_id")],
        ),
    );
    snap.bindings.insert(
        "b.note".into(),
        binding(
            "b.note",
            "entity:sales.order_note",
            "order_notes",
            &[("id", "id"), ("line_id", "line_id"), ("body", "body")],
        ),
    );

    let resolved = snap
        .resolve_relation("sales_order_form", Dialect::Pg)
        .expect("resolve view")
        .expect("view resolves");
    let notes = resolved
        .collections
        .iter()
        .find(|collection| collection.name == "notes")
        .expect("notes collection");
    assert_eq!(notes.hops.len(), 2);
    assert_eq!(notes.hops[0].collection, "lines");
    assert_eq!(notes.hops[0].member_entity, "entity:sales.order_line");
    assert_eq!(notes.hops[0].member_columns, vec!["order_id".to_string()]);
    assert_eq!(notes.hops[0].parent_columns, vec!["id".to_string()]);
    assert_eq!(notes.hops[0].parent_fields, vec!["entity:sales.order#id".to_string()]);
    assert_eq!(notes.hops[1].collection, "notes");
    assert_eq!(notes.hops[1].member_entity, "entity:sales.order_note");
    assert_eq!(notes.hops[1].member_columns, vec!["line_id".to_string()]);
    assert_eq!(notes.hops[1].parent_fields, vec!["entity:sales.order_line#id".to_string()]);
    assert_eq!(notes.hops[1].parent_columns, vec!["line_id".to_string()]);
    assert_eq!(notes.member_entity, "entity:sales.order_note");
    assert_eq!(notes.member_columns, vec!["line_id".to_string()]);
    assert_eq!(notes.parent_fields, vec!["entity:sales.order_line#id".to_string()]);

    let body = resolved.column("note_body").expect("expanded note body");
    assert_eq!(body.kind, ResolvedColumnKind::Collection);
    assert_eq!(body.physical_column.as_deref(), Some("body"));
    let join = body.join.as_ref().expect("final join");
    assert_eq!(join.join_id, "collection:notes");
    assert_eq!(join.parent.as_deref(), Some("collection:lines"));
    assert_eq!(join.relation.name, "order_notes");
    assert_eq!(join.on[0].left, "line_id");
    assert_eq!(join.on[0].right, "line_id");
    assert_eq!(body.join_chain.len(), 2);
    assert_eq!(body.join_chain[0].join_id, "collection:lines");
    assert_eq!(body.join_chain[0].parent, None);
    assert_eq!(body.join_chain[0].relation.name, "order_lines");
    assert_eq!(body.join_chain[0].on[0].left, "id");
    assert_eq!(body.join_chain[0].on[0].right, "order_id");
    assert_eq!(body.join_chain[1].join_id, "collection:notes");
    assert_eq!(body.join_chain[1].parent.as_deref(), Some("collection:lines"));
}


#[test]
fn rls_deployment_plan_contract_is_structured_and_roundtrips() {
    let condition = SemanticExpr(serde_json::json!({
        "op": "eq",
        "args": [
            { "op": "field", "ref": "entity:sales.order#tenant_id" },
            { "op": "literal", "value": 42 }
        ]
    }));
    let plan = RlsDeploymentPlan {
        snapshot_id: "snap_rls".into(),
        dialect: Dialect::Pg,
        tables: vec![RlsDeploymentTable {
            relation: "orders".into(),
            enable_row_security: true,
            force_row_security: true,
            policy_ids: vec!["p.row".into()],
        }],
        statements: vec![
            RlsDeploymentStatement {
                policy_name: "dendro_rls_base".into(),
                entity_id: "sales.order".into(),
                relation: "orders".into(),
                command: RlsDeploymentCommand::All,
                mode: RlsDeploymentMode::Permissive,
                roles: Vec::new(),
                using_predicate: Some(SemanticExpr(serde_json::json!({
                    "op": "literal", "value": true
                }))),
                check_predicate: Some(SemanticExpr(serde_json::json!({
                    "op": "literal", "value": true
                }))),
                source_policy_id: None,
            },
            RlsDeploymentStatement {
                policy_name: "dendro_rls_p_row".into(),
                entity_id: "sales.order".into(),
                relation: "orders".into(),
                command: RlsDeploymentCommand::Select,
                mode: RlsDeploymentMode::Restrictive,
                roles: vec!["clerk".into()],
                using_predicate: Some(condition),
                check_predicate: None,
                source_policy_id: Some("p.row".into()),
            },
        ],
        source_policy_ids: vec!["p.row".into()],
    };
    let json = serde_json::to_string(&plan).expect("serialize plan");
    let decoded: RlsDeploymentPlan = serde_json::from_str(&json).expect("deserialize plan");
    assert_eq!(decoded, plan);
    assert_eq!(RlsDeploymentCommand::All.as_str(), "all");
    assert_eq!(RlsDeploymentCommand::Select.as_str(), "select");
    assert_eq!(RlsDeploymentCommand::Insert.as_str(), "insert");
    assert_eq!(RlsDeploymentCommand::Update.as_str(), "update");
    assert_eq!(RlsDeploymentCommand::Delete.as_str(), "delete");
    assert_eq!(RlsDeploymentMode::Permissive.as_str(), "permissive");
    assert_eq!(RlsDeploymentMode::Restrictive.as_str(), "restrictive");
}

#[test]
fn materialization_plan_contract_is_structured_and_roundtrips() {
    let target = MaterializationTarget::View {
        id: "sales.order.view".into(),
    };
    assert_eq!(target.object_id(), "view:sales.order.view");
    assert_eq!(target.query_source(), "view:sales.order.view");
    assert_eq!(
        MaterializationTarget::Field {
            entity: "sales.order".into(),
            field: "order_no".into()
        }
        .object_id(),
        "entity:sales.order#order_no"
    );
    let plan = SemanticMaterializationPlan {
        plan_version: MATERIALIZATION_PLAN_VERSION.into(),
        plan_id: "mat_x".into(),
        plan_hash: "x".into(),
        snapshot_id: "snap_test".into(),
        content_hash: "hash".into(),
        dialect: Dialect::Pg,
        target,
        physical_relation: Some("public.orders_export".into()),
        format: MaterializationFormat::Table,
        refresh_policy: MaterializationRefreshPolicy::Snapshot,
        columns: vec![MaterializationColumn {
            field_id: "order_no".into(),
            output_name: "order_no".into(),
            type_name: "string(32)".into(),
            nullable: false,
            sensitive: true,
            masked: true,
            mask_policy_id: Some("mask.order_no".into()),
            mask: Some(FieldMaskDef::Redact {
                replacement: Some("***".into()),
            }),
        }],
        query: MaterializationQuery {
            source_object_id: "view:sales.order.view".into(),
            source_entity_id: Some("sales.order".into()),
            fields: vec!["order_no".into()],
        },
        row_policies: vec![MaterializationRowPolicy {
            policy_id: "row.tenant".into(),
            effect: PolicyEffect::Allow,
            condition: SemanticExpr(serde_json::json!({
                "op": "eq",
                "args": [
                    { "op": "field", "ref": "entity:sales.order#tenant_id" },
                    { "op": "literal", "value": 42 }
                ]
            })),
        }],
        snapshot_marker: MaterializationSnapshotMarker {
            snapshot_id_column: MATERIALIZATION_SNAPSHOT_ID_COLUMN.into(),
            content_hash_column: MATERIALIZATION_CONTENT_HASH_COLUMN.into(),
        },
        audit: MaterializationAudit {
            roles: vec!["clerk".into()],
            policy_ids: vec!["mask.order_no".into(), "row.tenant".into()],
            mask_policy_ids: vec!["mask.order_no".into()],
            source_relation: Some("orders".into()),
        },
    };
    let json = serde_json::to_string(&plan).expect("serialize materialization plan");
    let decoded: SemanticMaterializationPlan =
        serde_json::from_str(&json).expect("deserialize materialization plan");
    assert_eq!(decoded, plan);
    assert_eq!(MATERIALIZATION_PLAN_VERSION, "dendro.materialization/v1");
    assert_eq!(
        MATERIALIZATION_EXPORT_FORMAT_VERSION,
        "dendro.materialization.export/v1"
    );
}
