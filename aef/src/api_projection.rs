//! Neutral API and declarative UI metadata projection contracts.
//!
//! Projections are generated explicitly from an immutable semantic snapshot
//! (never during compile/load/activate) and contain only semantic metadata:
//! no physical relation/column names, no raw SQL and no gateway/wire logic.
//! `dendro-semantic` builds projections and renders OpenAPI 3.1 / UI JSON
//! documents; downstream tools consume the neutral contract types.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::search::SearchLane;
use crate::semantic::{
    FieldConstraint, FieldMaskDef, PolicyEffect, RecordVersioning, RlsLane, SemanticExpr,
    SemanticTypeForm, StateDef, StateTransitionDef,
};

pub const API_PROJECTION_VERSION: &str = "dendro.api-projection/v1";
pub const OPENAPI_VERSION: &str = "3.1.0";
pub const UI_METADATA_VERSION: &str = "dendro.ui-metadata/v1";

fn default_true() -> bool {
    true
}

fn default_api_locale() -> String {
    "en".to_string()
}

fn default_api_route_prefix() -> String {
    "/api".to_string()
}

/// Options controlling explicit API/UI metadata projection generation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiProjectionOptions {
    #[serde(default = "default_api_locale")]
    pub locale: String,
    #[serde(default = "default_api_route_prefix")]
    pub route_prefix: String,
}

impl Default for ApiProjectionOptions {
    fn default() -> Self {
        Self {
            locale: default_api_locale(),
            route_prefix: default_api_route_prefix(),
        }
    }
}

impl ApiProjectionOptions {
    pub fn new(locale: impl Into<String>, route_prefix: impl Into<String>) -> Self {
        Self {
            locale: locale.into(),
            route_prefix: route_prefix.into(),
        }
    }

    pub fn with_locale(mut self, locale: impl Into<String>) -> Self {
        self.locale = locale.into();
        self
    }

    pub fn with_route_prefix(mut self, route_prefix: impl Into<String>) -> Self {
        self.route_prefix = route_prefix.into();
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiResourceKind {
    Entity,
    View,
}

impl ApiResourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Entity => "entity",
            Self::View => "view",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiSchemaKind {
    String,
    Integer,
    Number,
    Boolean,
    Object,
    Array,
    Json,
    Unknown,
}

impl ApiSchemaKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Object => "object",
            Self::Array => "array",
            Self::Json => "json",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiControlKind {
    Text,
    Textarea,
    Number,
    Money,
    Unit,
    Checkbox,
    Date,
    DateTime,
    Time,
    Select,
    Json,
    Object,
    Unknown,
}

impl UiControlKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Textarea => "textarea",
            Self::Number => "number",
            Self::Money => "money",
            Self::Unit => "unit",
            Self::Checkbox => "checkbox",
            Self::Date => "date",
            Self::DateTime => "date_time",
            Self::Time => "time",
            Self::Select => "select",
            Self::Json => "json",
            Self::Object => "object",
            Self::Unknown => "unknown",
        }
    }
}

/// Neutral value schema shared by OpenAPI/JSON metadata and UI projections.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiValueSchema {
    pub kind: ApiSchemaKind,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub type_ref: Option<String>,
    #[serde(default)]
    pub dictionary_id: Option<String>,
    #[serde(default)]
    pub enum_values: Vec<String>,
    #[serde(default)]
    pub nullable: bool,
    #[serde(default)]
    pub max_length: Option<u64>,
    #[serde(default)]
    pub properties: BTreeMap<String, ApiValueSchema>,
    #[serde(default)]
    pub required: Vec<String>,
    #[serde(default)]
    pub items: Option<Box<ApiValueSchema>>,
}

impl Default for ApiValueSchema {
    fn default() -> Self {
        Self {
            kind: ApiSchemaKind::Unknown,
            format: None,
            type_ref: None,
            dictionary_id: None,
            enum_values: Vec::new(),
            nullable: false,
            max_length: None,
            properties: BTreeMap::new(),
            required: Vec::new(),
            items: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiMaskPolicyProjection {
    pub policy_id: String,
    #[serde(default)]
    pub roles: Vec<String>,
    pub mask: FieldMaskDef,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiFieldAccessProjection {
    #[serde(default)]
    pub policy_ids: Vec<String>,
    #[serde(default)]
    pub allow_policy_ids: Vec<String>,
    #[serde(default)]
    pub deny_policy_ids: Vec<String>,
    #[serde(default)]
    pub masks: Vec<ApiMaskPolicyProjection>,
}

impl Default for ApiFieldAccessProjection {
    fn default() -> Self {
        Self {
            policy_ids: Vec::new(),
            allow_policy_ids: Vec::new(),
            deny_policy_ids: Vec::new(),
            masks: Vec::new(),
        }
    }
}

/// One projected resource field (entity field, view expanded/derived field or
/// collection member field metadata).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiFieldProjection {
    pub field_id: String,
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub type_name: String,
    pub schema: ApiValueSchema,
    #[serde(default)]
    pub nullable: bool,
    #[serde(default)]
    pub writable: bool,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default)]
    pub deprecated: bool,
    #[serde(default)]
    pub derived: bool,
    #[serde(default)]
    pub extension_id: Option<String>,
    #[serde(default)]
    pub field_group_id: Option<String>,
    #[serde(default)]
    pub constraints: Vec<FieldConstraint>,
    #[serde(default)]
    pub annotations: BTreeMap<String, String>,
    #[serde(default)]
    pub access: ApiFieldAccessProjection,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiFieldGroupProjection {
    pub id: String,
    #[serde(default)]
    pub extension_id: Option<String>,
    #[serde(default)]
    pub fields: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiCollectionFieldProjection {
    pub field_id: String,
    pub member_field_id: String,
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    pub type_name: String,
    pub schema: ApiValueSchema,
    #[serde(default)]
    pub nullable: bool,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default)]
    pub deprecated: bool,
    #[serde(default)]
    pub extension_id: Option<String>,
    #[serde(default)]
    pub constraints: Vec<FieldConstraint>,
    #[serde(default)]
    pub access: ApiFieldAccessProjection,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiCollectionProjection {
    pub name: String,
    pub member_entity: String,
    #[serde(default)]
    pub alias: Option<String>,
    #[serde(default)]
    pub fields: Vec<ApiCollectionFieldProjection>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiPolicyProjection {
    pub id: String,
    pub resource: String,
    #[serde(default)]
    pub fields: Vec<String>,
    #[serde(default)]
    pub actions: Vec<String>,
    pub effect: PolicyEffect,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub condition: Option<SemanticExpr>,
    #[serde(default)]
    pub mask: Option<FieldMaskDef>,
    #[serde(default)]
    pub lane: Option<RlsLane>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiQueryCapabilities {
    #[serde(default)]
    pub odata: bool,
    #[serde(default)]
    pub filter: bool,
    #[serde(default)]
    pub search: bool,
    #[serde(default)]
    pub select: bool,
    #[serde(default)]
    pub expand: bool,
    #[serde(default)]
    pub orderby: bool,
    #[serde(default)]
    pub top: bool,
    #[serde(default)]
    pub skip: bool,
    #[serde(default = "default_true")]
    pub skiptoken: bool,
    #[serde(default)]
    pub count: bool,
    #[serde(default)]
    pub search_index_ids: Vec<String>,
    #[serde(default)]
    pub supported_parameters: Vec<String>,
}

impl Default for ApiQueryCapabilities {
    fn default() -> Self {
        Self {
            odata: true,
            filter: true,
            search: false,
            select: true,
            expand: false,
            orderby: true,
            top: true,
            skip: true,
            skiptoken: true,
            count: true,
            search_index_ids: Vec::new(),
            supported_parameters: vec![
                "$filter".to_string(),
                "$select".to_string(),
                "$orderby".to_string(),
                "$top".to_string(),
                "$skip".to_string(),
                "$skiptoken".to_string(),
                "$count".to_string(),
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiResourceProjection {
    pub object_id: String,
    pub kind: ApiResourceKind,
    pub id: String,
    pub schema_name: String,
    pub operation_id: String,
    pub route: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    pub versioning: RecordVersioning,
    #[serde(default)]
    pub fields: Vec<ApiFieldProjection>,
    #[serde(default)]
    pub key_fields: Vec<String>,
    #[serde(default)]
    pub collections: Vec<ApiCollectionProjection>,
    #[serde(default)]
    pub field_groups: Vec<ApiFieldGroupProjection>,
    #[serde(default)]
    pub policies: Vec<ApiPolicyProjection>,
    pub query: ApiQueryCapabilities,
    #[serde(default)]
    pub writable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiTypeFieldProjection {
    pub id: String,
    pub type_name: String,
    #[serde(default)]
    pub nullable: bool,
    pub schema: ApiValueSchema,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiTypeProjection {
    pub id: String,
    pub schema_name: String,
    pub form: SemanticTypeForm,
    #[serde(default)]
    pub fields: Vec<ApiTypeFieldProjection>,
    #[serde(default)]
    pub variants: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiDictionaryItemProjection {
    pub code: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub attributes: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiDictionaryProjection {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub items: Vec<ApiDictionaryItemProjection>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiStateMachineProjection {
    pub id: String,
    pub target: String,
    pub field: String,
    pub initial: String,
    #[serde(default)]
    pub states: Vec<StateDef>,
    #[serde(default)]
    pub transitions: Vec<StateTransitionDef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiSearchIndexProjection {
    pub id: String,
    pub target: String,
    #[serde(default)]
    pub fields: Vec<String>,
    pub lane: SearchLane,
    #[serde(default)]
    pub provider: Option<String>,
    pub language: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiOptionProjection {
    pub value: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub parent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiFieldProjection {
    pub field_id: String,
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    pub control: UiControlKind,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub nullable: bool,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default)]
    pub masked: bool,
    #[serde(default)]
    pub deprecated: bool,
    #[serde(default)]
    pub field_group_id: Option<String>,
    #[serde(default)]
    pub extension_id: Option<String>,
    #[serde(default)]
    pub dictionary_id: Option<String>,
    #[serde(default)]
    pub options: Vec<UiOptionProjection>,
    #[serde(default)]
    pub constraints: Vec<FieldConstraint>,
    #[serde(default)]
    pub annotations: BTreeMap<String, String>,
    #[serde(default)]
    pub searchable: bool,
    #[serde(default)]
    pub state_machine_id: Option<String>,
    #[serde(default)]
    pub policy_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiSectionProjection {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub extension_id: Option<String>,
    #[serde(default)]
    pub field_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiCollectionProjection {
    pub name: String,
    pub member_entity: String,
    #[serde(default)]
    pub fields: Vec<UiFieldProjection>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiResourceProjection {
    pub object_id: String,
    pub route: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub fields: Vec<UiFieldProjection>,
    #[serde(default)]
    pub sections: Vec<UiSectionProjection>,
    #[serde(default)]
    pub collections: Vec<UiCollectionProjection>,
    pub query: ApiQueryCapabilities,
    #[serde(default)]
    pub writable: bool,
    #[serde(default)]
    pub policy_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiMetadataProjection {
    pub version: String,
    pub locale: String,
    #[serde(default)]
    pub resources: Vec<UiResourceProjection>,
    #[serde(default)]
    pub dictionaries: Vec<ApiDictionaryProjection>,
    #[serde(default)]
    pub state_machines: Vec<ApiStateMachineProjection>,
    #[serde(default)]
    pub search_indexes: Vec<ApiSearchIndexProjection>,
}

impl Default for UiMetadataProjection {
    fn default() -> Self {
        Self {
            version: UI_METADATA_VERSION.to_string(),
            locale: default_api_locale(),
            resources: Vec::new(),
            dictionaries: Vec::new(),
            state_machines: Vec::new(),
            search_indexes: Vec::new(),
        }
    }
}

/// Content-addressed explicit API/UI metadata projection of one semantic
/// snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiProjection {
    pub projection_version: String,
    pub projection_id: String,
    pub projection_hash: String,
    pub openapi_version: String,
    pub ui_version: String,
    pub snapshot_id: String,
    pub content_hash: String,
    #[serde(default)]
    pub scope: String,
    pub locale: String,
    pub route_prefix: String,
    #[serde(default)]
    pub resources: Vec<ApiResourceProjection>,
    #[serde(default)]
    pub types: Vec<ApiTypeProjection>,
    #[serde(default)]
    pub dictionaries: Vec<ApiDictionaryProjection>,
    #[serde(default)]
    pub state_machines: Vec<ApiStateMachineProjection>,
    #[serde(default)]
    pub search_indexes: Vec<ApiSearchIndexProjection>,
    pub ui: UiMetadataProjection,
}
