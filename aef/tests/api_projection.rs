//! API/UI metadata projection IR contract checks.

use std::collections::BTreeMap;

use dendro_aef::api_projection::{
    ApiDictionaryProjection, ApiFieldAccessProjection, ApiFieldGroupProjection, ApiFieldProjection,
    ApiMaskPolicyProjection, ApiPolicyProjection, ApiProjection, ApiProjectionOptions,
    ApiQueryCapabilities, ApiResourceKind, ApiResourceProjection, ApiSchemaKind,
    ApiSearchIndexProjection, ApiStateMachineProjection, ApiTypeProjection, ApiValueSchema,
    UiControlKind, UiMetadataProjection, UI_METADATA_VERSION, API_PROJECTION_VERSION,
    OPENAPI_VERSION,
};
use dendro_aef::search::SearchLane;
use dendro_aef::semantic::{FieldMaskDef, RecordVersioning};

#[test]
fn projection_options_defaults_and_builders() {
    let options = ApiProjectionOptions::default();
    assert_eq!(options.locale, "en");
    assert_eq!(options.route_prefix, "/api");
    let options = ApiProjectionOptions::new("zh-CN", "/v1").with_locale("en");
    assert_eq!(options.locale, "en");
    assert_eq!(options.route_prefix, "/v1");
}

#[test]
fn projection_contract_roundtrips_and_serializes_enums() {
    assert_eq!(API_PROJECTION_VERSION, "dendro.api-projection/v1");
    assert_eq!(OPENAPI_VERSION, "3.1.0");
    assert_eq!(UI_METADATA_VERSION, "dendro.ui-metadata/v1");
    assert_eq!(ApiResourceKind::Entity.as_str(), "entity");
    assert_eq!(ApiSchemaKind::String.as_str(), "string");
    assert_eq!(UiControlKind::DateTime.as_str(), "date_time");
    assert_eq!(serde_json::to_value(ApiResourceKind::View).unwrap(), "view");
    assert_eq!(serde_json::to_value(UiControlKind::Select).unwrap(), "select");
    assert_eq!(serde_json::to_value(SearchLane::External).unwrap(), "external");

    let field = ApiFieldProjection {
        field_id: "note".to_string(),
        name: "note".to_string(),
        title: Some("Note".to_string()),
        labels: BTreeMap::new(),
        aliases: Vec::new(),
        type_name: "text".to_string(),
        schema: ApiValueSchema {
            kind: ApiSchemaKind::String,
            nullable: true,
            ..ApiValueSchema::default()
        },
        nullable: true,
        writable: true,
        read_only: false,
        required: false,
        sensitive: false,
        deprecated: false,
        derived: false,
        extension_id: None,
        field_group_id: None,
        constraints: Vec::new(),
        annotations: BTreeMap::new(),
        access: ApiFieldAccessProjection::default(),
    };
    let resource = ApiResourceProjection {
        object_id: "entity:sales.order".to_string(),
        kind: ApiResourceKind::Entity,
        id: "sales.order".to_string(),
        schema_name: "Entity_sales_order".to_string(),
        operation_id: "list_entity_sales_order".to_string(),
        route: "/api/entities/sales.order".to_string(),
        title: Some("Order".to_string()),
        labels: BTreeMap::new(),
        versioning: RecordVersioning::Latest,
        fields: vec![field],
        key_fields: vec!["id".to_string()],
        collections: Vec::new(),
        field_groups: vec![ApiFieldGroupProjection {
            id: "main".to_string(),
            extension_id: None,
            fields: vec!["note".to_string()],
        }],
        policies: vec![ApiPolicyProjection {
            id: "mask.note".to_string(),
            resource: "entity:sales.order".to_string(),
            fields: vec!["entity:sales.order#note".to_string()],
            actions: vec!["read".to_string()],
            effect: dendro_aef::semantic::PolicyEffect::Allow,
            roles: vec!["clerk".to_string()],
            condition: None,
            mask: Some(FieldMaskDef::Redact {
                replacement: Some("***".to_string()),
            }),
            lane: None,
        }],
        query: ApiQueryCapabilities::default(),
        writable: true,
    };
    let projection = ApiProjection {
        projection_version: API_PROJECTION_VERSION.to_string(),
        projection_id: "api_test".to_string(),
        projection_hash: "hash".to_string(),
        openapi_version: OPENAPI_VERSION.to_string(),
        ui_version: UI_METADATA_VERSION.to_string(),
        snapshot_id: "snap_test".to_string(),
        content_hash: "content".to_string(),
        scope: "default".to_string(),
        locale: "en".to_string(),
        route_prefix: "/api".to_string(),
        resources: vec![resource],
        types: vec![ApiTypeProjection {
            id: "common.Money".to_string(),
            schema_name: "Type_common_Money".to_string(),
            form: dendro_aef::semantic::SemanticTypeForm::Struct,
            fields: Vec::new(),
            variants: Vec::new(),
        }],
        dictionaries: vec![ApiDictionaryProjection {
            id: "currency".to_string(),
            title: None,
            labels: BTreeMap::new(),
            items: Vec::new(),
        }],
        state_machines: vec![ApiStateMachineProjection {
            id: "order_flow".to_string(),
            target: "entity:sales.order".to_string(),
            field: "state".to_string(),
            initial: "draft".to_string(),
            states: Vec::new(),
            transitions: Vec::new(),
        }],
        search_indexes: vec![ApiSearchIndexProjection {
            id: "orders_search".to_string(),
            target: "entity:sales.order".to_string(),
            fields: vec!["note".to_string()],
            lane: SearchLane::DbNative,
            provider: None,
            language: "simple".to_string(),
        }],
        ui: UiMetadataProjection::default(),
    };
    let json = serde_json::to_value(&projection).expect("serialize projection");
    let parsed: ApiProjection = serde_json::from_value(json).expect("deserialize projection");
    assert_eq!(parsed, projection);
    assert!(parsed.ui.version == UI_METADATA_VERSION);
    // Mask policy projection contract is part of the root metadata.
    let mask = ApiMaskPolicyProjection {
        policy_id: "mask.note".to_string(),
        roles: vec!["clerk".to_string()],
        mask: FieldMaskDef::Redact {
            replacement: Some("***".to_string()),
        },
    };
    assert_eq!(serde_json::from_value::<ApiMaskPolicyProjection>(
        serde_json::to_value(mask).unwrap()
    ).unwrap().policy_id, "mask.note");
}
