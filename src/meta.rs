//! Catalog IR：值类型、实体类型建模的元数据面（DESIGN-catalog-statement-ir.md §1/§4）。
//!
//! 本模块只定义**事实与契约**：类型形状、槽位绑定、元数据供给 trait。加载、
//! 合并、内省是消费方（网关 / solum provider 族）的职责——本 crate IO-free
//! 边界不变（R1）。
//!
//! serde 稳定面纪律（设计 §1.1）：只承诺持久化或跨进程传输的东西；新字段
//! 一律 `#[serde(default)]`；带数据变体统一 struct 形态（serde 内部 tag 对
//! tuple 变体运行期报错）；`#[non_exhaustive]` 强制下游 match 带通配臂——
//! 本 crate 内不写通配臂，新增变体时编译失败即检测点。

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Catalog 校验错误（SQLSTATE + message）。dendro-ir 不依赖前端 `SqlError`，
/// 这里保留同形字段；前端可 `From` 转换。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogError {
    pub state: &'static str,
    pub message: String,
}

impl CatalogError {
    pub fn new(state: &'static str, message: impl Into<String>) -> Self {
        Self { state, message: message.into() }
    }
}

impl std::fmt::Display for CatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.state, self.message)
    }
}

impl std::error::Error for CatalogError {}

// ---------------------------------------------------------------------------
// 类型系统
// ---------------------------------------------------------------------------

/// IR 自有列类型。判定标准不是"各方言类型的交集"，是三条（设计 §1.1）：
/// 同方言往返无损 / 足以支撑字面量渲染 / 每个有损映射可指出。
/// `Other` 逃生门承载 inet/xml/point/domain/SQLite 任意类型名——没见过的
/// 类型要么进逃生门，要么被静默归错类；两者只取前者。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum SqlType {
    Bool,
    /// `bits ∈ {8,16,32,64,128}`；`signed=false` 承载 MySQL `bigint unsigned`
    ///（上限超 i64，不可折叠进 i64）
    Int { bits: u8, signed: bool },
    /// `p/s = None` 表示未指定——PG 裸 `numeric` 是最常见金额列类型；
    /// MySQL 不带参数的 `decimal` 默认 (10,0)，语义不同，不可合并。
    /// PG 的 `s` 可为负。
    Decimal { p: Option<u8>, s: Option<i8> },
    Float { bits: u8 },
    /// `padded` = char(n) 的补空格语义
    Text { max: Option<u32>, padded: bool },
    Bytes { max: Option<u32> },
    Date,
    Time { tz: bool },
    /// `instant = true`：PG `timestamptz` / MySQL `TIMESTAMP`（时刻）；
    /// `false`：PG `timestamp` / MySQL `DATETIME`（墙上时间）。两种语义。
    Timestamp { instant: bool, precision: Option<u8> },
    Interval,
    /// `normalized = true`：jsonb / MySQL JSON（决定 JSON 路径抽取能否下推）
    Json { normalized: bool },
    Uuid,
    /// `name`：命名枚举（PG `CREATE TYPE … AS ENUM`）——同方言往返与
    /// 排序语义靠它；`None` = 匿名值集
    Enum { name: Option<String>, values: Vec<String> },
    Vector { dim: Option<u32>, elem: VectorElem },
    Array { elem: Box<SqlType> },
    /// 逃生门：物理类型原文。同方言回放用 `raw` 字段（ColumnDef.raw），
    /// 跨方言发射对 `Other` 必须走 `Unrepresentable` 而非猜映射
    Other { raw: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum VectorElem {
    F32,
    F16,
    Bit,
}

/// 可空三态：`Unknown`（内省失败/权限不可见）**不等于**可空——校验器对
/// Unknown 列跳过非空检查但不声称通过
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Nullable {
    Yes,
    No,
    Unknown,
}

/// 字面量（catalog 层的最小形状：默认值 / 常量槽 / Fixed 约束）。
/// 有意不承载数值语义（decimal 等）——那是执行值模型的事，本 crate 不碰。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Literal {
    Null,
    Bool(bool),
    Int(i64),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum DefaultSpec {
    Literal(Literal),
    Identity,
    AutoIncrement,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ColumnDef {
    pub name: String,
    pub ty: SqlType,
    /// 物理类型原文：同方言回放用，跨方言不用
    pub raw: Option<String>,
    pub nullable: Nullable,
    #[serde(default)]
    pub default: Option<DefaultSpec>,
    /// 生成列不可写——INSERT 校验要用（写入生成列 → 响亮报错）
    #[serde(default)]
    pub generated: bool,
    #[serde(default)]
    pub collation: Option<String>,
}

use crate::channel::Dialect;

/// 索引方法（覆盖常见 PG/MySQL/SQLite/DuckDB 索引类型；未知方法保留原文）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum IndexMethod {
    BTree,
    Hash,
    Fulltext,
    Vector,
    Gin,
    Gist,
    Brin,
    Spatial,
    Bitmap,
    Other { raw: String },
}

/// Trust/provenance class for a constraint or unique index fact used by
/// optimizer rewrite gates.
///
/// Only `PhysicalEnforced` facts (introspected, local, enforced, validated,
/// non-partial, column-only keys) may justify correctness-preserving rewrites
/// such as DISTINCT elimination or unique-key LEFT JOIN elimination.
/// `Inherited` facts come from parent/partition inheritance and are not
/// independently trusted for rewrite; `Logical` covers declarations, file
/// metadata, semantic hints, unverified/invalid/partial indexes and unknowns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstraintProvenance {
    PhysicalEnforced,
    Inherited,
    #[default]
    Logical,
}

impl ConstraintProvenance {
    /// Only physically enforced facts may authorize a correctness rewrite.
    pub fn allows_rewrite(self) -> bool {
        matches!(self, Self::PhysicalEnforced)
    }
}

/// Explicit optimizer rewrite safety gate carrying provenance classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RewriteProvenanceGate {
    pub provenance: ConstraintProvenance,
    pub allows_rewrite: bool,
}

impl RewriteProvenanceGate {
    pub fn new(provenance: ConstraintProvenance) -> Self {
        Self {
            provenance,
            allows_rewrite: provenance.allows_rewrite(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IndexDef {
    pub name: String,
    /// 列名而非序号：外部 provider（information_schema / SHOW INDEX）拿不到
    /// 稳定序号空间；core 适配时 name→u16 映射它本来就有
    pub columns: Vec<String>,
    pub unique: bool,
    pub method: IndexMethod,
    /// Provenance trust class; only `PhysicalEnforced` may authorize rewrites.
    #[serde(default)]
    pub provenance: ConstraintProvenance,
}

// ---------------------------------------------------------------------------
// 值类型（复合语义类型：Money / Address）
// ---------------------------------------------------------------------------

/// 跨列约束：**闭合小代数**，不是任意 SQL 表达式。任意表达式网关没法静态
/// 求值，也没法跨方言发射；闭合代数同时给出"各方言能否真正强制"表
/// （MySQL <8.0.16 解析但忽略 CHECK → ValidateOnly 并上报，不静默丢）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ValueConstraint {
    /// 全空或全非空（amount.currency 非空耦合的声明层形态）
    NullCoupled(Vec<String>),
    /// 金额小数位跟随币种——运行时校验语义，DDL 无法静态表达
    ScaleFollows { amount: String, currency: String },
    /// 字段恒为常量（表级固定币种）
    Fixed { field: String, value: Literal },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ValueField {
    pub name: String,
    pub ty: SqlType,
    pub required: bool,
}

/// 复合值类型逻辑层定义（Money = amount + currency）。约束按**字段名**
/// 声明一次；展开在绑定层。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ValueType {
    pub name: String,
    pub fields: Vec<ValueField>,
    #[serde(default)]
    pub constraints: Vec<ValueConstraint>,
}

/// 槽位引用：字段 → 物理位置。**绑定槽位化**——`prefix` 与 `columns` 两个
/// 事实源会在列重命名后静默失配（fail-open），`table()` 返回前必须归一成
/// 显式槽位映射，匹配精确到"前缀 + 字段名"，缺字段报错。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum SlotRef {
    /// `TableDef.columns` 下标
    Column(u32),
    /// sidecar_jsonb 扩展里的嵌套字段（JSON path）
    Ext { field: u32, path: Vec<String> },
    /// 常量槽：整表单币种等
    Const(Literal),
}

/// 值类型 → 物理槽位的绑定。`value_type` 是 build 期解析完的共享定义
///（IR 不留名字——悬空引用在解析期报错，不在校验期）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValueTypeBinding {
    pub value_type: Arc<ValueType>,
    /// 字段名 → 槽位；允许缺省非 required 字段
    pub slots: Vec<(String, SlotRef)>,
}

impl ValueTypeBinding {
    /// 槽位覆盖校验：required 字段必须有槽、列下标不越界、无未知字段名、
    /// 无重复字段。**校验器的保守合同**：任何槽位不完整 = fail-closed 报错，
    /// 绝不静默跳过（跳过 = 约束检查失效）。
    pub fn validate(&self, columns_len: usize) -> Result<(), CatalogError> {
        let vt = &self.value_type;
        let mut seen = std::collections::BTreeSet::new();
        for (field, slot) in &self.slots {
            if !vt.fields.iter().any(|f| &f.name == field) {
                return Err(CatalogError::new(
                    "42P01",
                    format!("value type {}: 绑定了未定义字段 {field:?}", vt.name),
                ));
            }
            if !seen.insert(field.as_str()) {
                return Err(CatalogError::new(
                    "42701",
                    format!("value type {}: 字段 {field:?} 重复绑定", vt.name),
                ));
            }
            if let SlotRef::Column(i) = slot {
                if *i as usize >= columns_len {
                    return Err(CatalogError::new(
                        "42703",
                        format!(
                            "value type {}: 字段 {field:?} 槽位列下标 {i} 越界（共 {columns_len} 列）",
                            vt.name
                        ),
                    ));
                }
            }
        }
        for f in &vt.fields {
            let bound = self.slots.iter().any(|(n, _)| n == &f.name);
            if f.required && !bound {
                return Err(CatalogError::new(
                    "42703",
                    format!(
                        "value type {}: required 字段 {:?} 缺槽位绑定",
                        vt.name, f.name
                    ),
                ));
            }
        }
        Ok(())
    }

    /// 展开为物理 CHECK（声明层 → 执行层）。NullCoupled → `(f1 IS NULL AND
    /// f2 IS NULL …) OR (f1 IS NOT NULL AND …)`；Fixed(Const/Column) →
    /// `col = literal`。ScaleFollows 是运行时语义，展开为空（由 validate
    /// 阶段消费）。槽位不完整时返回 Err——不生成残缺 CHECK。
    pub fn expanded_checks(&self, table: &str) -> Result<Vec<CheckDef>, CatalogError> {
        self.validate(usize::MAX)?;
        let vt = &self.value_type;
        let column_name = |slot: &SlotRef| -> Option<String> {
            match slot {
                SlotRef::Column(i) => Some(format!("c{}", i)),
                SlotRef::Const(_) => None,
                SlotRef::Ext { .. } => None, // JSON 路径发射是方言层的事
            }
        };
        let mut out = Vec::new();
        for c in &vt.constraints {
            match c {
                ValueConstraint::NullCoupled(fields) => {
                    let mut cols = Vec::new();
                    for f in fields {
                        let (_, slot) = self
                            .slots
                            .iter()
                            .find(|(n, _)| n == f)
                            .ok_or_else(|| {
                                CatalogError::new(
                                    "42703",
                                    format!("value type {}: 约束字段 {f:?} 无槽位", vt.name),
                                )
                            })?;
                        match column_name(slot) {
                            Some(cn) => cols.push(cn),
                            None => return Err(CatalogError::new(
                                "0A000",
                                format!(
                                    "value type {}: NullCoupled 只能展开到物理列，{f:?} 是常量/扩展槽",
                                    vt.name
                                ),
                            )),
                        }
                    }
                    let null_arm = cols
                        .iter()
                        .map(|c| format!("{c} IS NULL"))
                        .collect::<Vec<_>>()
                        .join(" AND ");
                    let not_null_arm = cols
                        .iter()
                        .map(|c| format!("{c} IS NOT NULL"))
                        .collect::<Vec<_>>()
                        .join(" AND ");
                    out.push(CheckDef {
                        name: Some(format!("{}_{}_null_coupled", table, vt.name)),
                        expr: format!("({null_arm}) OR ({not_null_arm})"),
                    });
                }
                ValueConstraint::Fixed { field, value } => {
                    if let Some((_, SlotRef::Column(i))) =
                        self.slots.iter().find(|(n, _)| n == field)
                    {
                        let lit = match value {
                            Literal::Null => "NULL".to_string(),
                            Literal::Bool(b) => b.to_string(),
                            Literal::Int(i) => i.to_string(),
                            Literal::Text(s) => format!("'{}'", s.replace('\'', "''")),
                        };
                        out.push(CheckDef {
                            name: Some(format!("{}_{}_fixed", table, vt.name)),
                            expr: format!("c{i} = {lit}"),
                        });
                    }
                }
                ValueConstraint::ScaleFollows { .. } => {} // validate 阶段运行时语义
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// 扩展字段（planner 元数据——kql loomcatalog 实证）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ExtStrategy {
    /// 统一 EAV+JSONB 侧表 `(base_id, scope, group_name, values JSONB)`
    SidecarJsonb { table: String },
    /// 用户定义扩展表 + 注入 FK
    NewTable { table: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ExtFieldBinding {
    pub name: String,
    pub strategy: ExtStrategy,
    /// sidecar_jsonb 里的 JSON 路径（NewTable 为空）
    #[serde(default)]
    pub json_path: Vec<String>,
}

// ---------------------------------------------------------------------------
// 表与键
// ---------------------------------------------------------------------------

/// 归一化表键。大小写折叠与 schema 限定是方言相关行为——fold 由调用方按
/// 方言档案决定，本类型只存原始事实并给出稳定键。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TableName {
    pub schema: Option<String>,
    pub name: String,
}

impl TableName {
    pub fn simple(name: impl Into<String>) -> Self {
        Self {
            schema: None,
            name: name.into(),
        }
    }

    pub fn qualified(schema: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            schema: Some(schema.into()),
            name: name.into(),
        }
    }

    /// 归一键（cache/map key）。`fold = true` 时小写折叠未限定标识符。
    pub fn fold_key(&self, fold: bool) -> String {
        let f = |s: &str| if fold { s.to_ascii_lowercase() } else { s.to_string() };
        match &self.schema {
            Some(s) => format!("{}.{}", f(s), f(&self.name)),
            None => f(&self.name),
        }
    }
}

/// 作用域。**证据三分**（设计 §2）：CREATE 的 scope 由语法决定（TEMPORARY
/// 关键字 / pg_temp. 前缀，不需要 catalog）；后续引用靠会话登记或 catalog。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Scope {
    Shared,
    SessionLocal,
}

/// 解析期三态："不在 catalog" ≠ "不存在"（search_path / CTE 遮蔽 / 表函数）。
/// 硬错误会把网关可用性绑死在 catalog 完整性上。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ScopeRef {
    Shared,
    SessionLocal,
    Unknown,
}

/// 展开后的物理 CHECK（发射层消费的文本形态）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CheckDef {
    pub name: Option<String>,
    pub expr: String,
}

/// 实体类型物理层定义。业务身份层（primary_table/business_keys/view）是
/// loom `.entity.yaml` / solum BusinessObjectMeta 的事，不进本 crate——
/// 这里只承载影响 SQL 正确性/规划/发射的事实。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableDef {
    pub name: TableName,
    pub scope: Scope,
    pub columns: Vec<ColumnDef>,
    /// Declared constraints; execution uses them for post-write checks and
    /// planners use them for index/join decisions.
    #[serde(default)]
    pub constraints: TableConstraints,
    #[serde(default)]
    pub primary_key: Vec<String>,
    /// Provenance trust class of the primary-key fact.
    #[serde(default)]
    pub primary_key_provenance: ConstraintProvenance,
    #[serde(default)]
    pub indexes: Vec<IndexDef>,
    #[serde(default)]
    pub value_types: Vec<ValueTypeBinding>,
    #[serde(default)]
    pub ext_fields: Vec<ExtFieldBinding>,
    #[serde(default)]
    pub checks: Vec<CheckDef>,
    /// provenance：声明文件（loom/Atlas）vs introspect（库内实际）——
    /// DISTINCT/连接消除等重写只能用 introspect 事实
    #[serde(default)]
    pub sources: Vec<String>,
}

/// Declared table constraints (IR-level metadata).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TableConstraints {
    #[serde(default)]
    pub unique: Vec<UniqueConstraint>,
    #[serde(default)]
    pub foreign_keys: Vec<ForeignKey>,
    #[serde(default)]
    pub checks: Vec<CheckConstraint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniqueConstraint {
    #[serde(default)]
    pub name: Option<String>,
    pub columns: Vec<String>,
    /// Provenance trust class; only `PhysicalEnforced` may authorize rewrites.
    #[serde(default)]
    pub provenance: ConstraintProvenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignKey {
    #[serde(default)]
    pub name: Option<String>,
    pub columns: Vec<String>,
    pub references: TableName,
    pub referenced_columns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckConstraint {
    #[serde(default)]
    pub name: Option<String>,
    /// Expression text as bound by the frontend; the engine decides whether it
    /// can be compiled to a scalar program.
    pub expression: String,
}

impl TableDef {
    /// 列名 → 下标（绑定归一化的查找原语）。重复列名是 schema 构造错误。
    pub fn column_index(&self, name: &str) -> Option<u32> {
        self.columns
            .iter()
            .position(|c| c.name == name)
            .map(|i| i as u32)
    }

    /// Rewrite-safe unique key column sets.  Logical declarations, file
    /// metadata and inherited constraints are deliberately excluded.
    pub fn rewrite_safe_unique_keys(&self) -> Vec<Vec<String>> {
        let mut keys = Vec::new();
        if !self.primary_key.is_empty() && self.primary_key_provenance.allows_rewrite() {
            keys.push(self.primary_key.clone());
        }
        for constraint in &self.constraints.unique {
            if !constraint.columns.is_empty() && constraint.provenance.allows_rewrite() {
                keys.push(constraint.columns.clone());
            }
        }
        for index in &self.indexes {
            if index.unique
                && index.provenance.allows_rewrite()
                && !index.columns.is_empty()
                && index.columns.iter().all(|column| !column.trim().is_empty())
            {
                keys.push(index.columns.clone());
            }
        }
        keys.sort();
        keys.dedup();
        keys
    }

    /// True when any physically enforced unique key covers the supplied
    /// columns (case-insensitive column matching).
    pub fn has_rewrite_safe_unique_key(&self, columns: &[String]) -> bool {
        if columns.is_empty() || columns.iter().any(|column| column.trim().is_empty()) {
            return false;
        }
        self.rewrite_safe_unique_keys().iter().any(|key| {
            key.iter().all(|key_column| {
                columns
                    .iter()
                    .any(|column| column.eq_ignore_ascii_case(key_column))
            })
        })
    }
}

// ---------------------------------------------------------------------------
// 统计 / 函数（可选面；默认 None = 保守）
// ---------------------------------------------------------------------------

/// One histogram bucket: `[lower, upper)` with a row count.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HistogramBucket {
    pub lower: i64,
    pub upper: i64,
    pub count: u64,
}

/// Per-column statistics: min/max for data skipping plus an optional histogram.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ColumnStats {
    pub min: i64,
    pub max: i64,
    #[serde(default)]
    pub buckets: Vec<HistogramBucket>,
}

impl ColumnStats {
    /// Bits needed to encode any value in `[min, max]`; 0 for a constant column.
    pub fn value_bits(&self) -> u32 {
        let span = (self.max as u64).wrapping_sub(self.min as u64);
        64 - span.leading_zeros()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TableStats {
    pub rows: u64,
    /// Distinct values per column, used for selectivity estimates.  Missing
    /// entries fall back to the cost model's default selectivity.
    #[serde(default)]
    pub ndv: BTreeMap<String, u64>,
    /// Column statistics for histograms and min/max skipping.
    #[serde(default)]
    pub columns: BTreeMap<String, ColumnStats>,
}

impl TableStats {
    pub fn new(rows: u64) -> Self {
        Self {
            rows,
            ndv: BTreeMap::new(),
            columns: BTreeMap::new(),
        }
    }

    pub fn with_ndv(mut self, column: impl Into<String>, distinct: u64) -> Self {
        self.ndv.insert(column.into(), distinct.max(1));
        self
    }

    pub fn with_column(mut self, column: impl Into<String>, stats: ColumnStats) -> Self {
        self.columns.insert(column.into(), stats);
        self
    }
}

// ---------------------------------------------------------------------------
// Merge policy catalog
// ---------------------------------------------------------------------------

/// How a merge treats conflicting rows of one table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergePolicy {
    /// Default: any conflict on this table aborts the whole merge.
    #[default]
    Abort,
    /// Keep the target branch's row and record the conflict for `RESOLVE`.
    Record,
    /// Deterministically take the side whose tip commit is newer
    /// (`(at_ms, commit id)`); no conflict is recorded.
    LastWriterWins,
}

/// Persisted per-table merge policy.  An engine stores this alongside the rest
/// of the catalog (the type is serde-serializable); a branch's commits carry
/// `SET MERGE POLICY` deltas, so the snapshot can be rebuilt with
/// `CommitGraph::catalog_at`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergePolicyCatalog {
    #[serde(default)]
    entries: BTreeMap<u32, MergePolicy>,
    /// Policy for *catalog* conflicts (two branches changing the same policy).
    /// Kept separate from row-conflict policies: the table's own policy is the
    /// value being merged, so it cannot arbitrate the merge.
    ///
    /// `None` means "never set" and is distinct from an explicit `Abort`:
    /// three-way merges compare raw values, so explicitly choosing `Abort` is a
    /// real change and can itself conflict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conflict_policy: Option<MergePolicy>,
}

impl MergePolicyCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, table: u32, policy: MergePolicy) {
        self.entries.insert(table, policy);
    }

    /// Remove an explicit entry, restoring the "never set" state.
    pub fn clear(&mut self, table: u32) {
        self.entries.remove(&table);
    }

    pub fn get(&self, table: u32) -> MergePolicy {
        self.raw(table).unwrap_or_default()
    }

    /// Raw value: `None` when the table policy was never set, which is distinct
    /// from an explicit `Abort` in a three-way merge.
    pub fn raw(&self, table: u32) -> Option<MergePolicy> {
        self.entries.get(&table).copied()
    }

    pub fn entries(&self) -> &BTreeMap<u32, MergePolicy> {
        &self.entries
    }

    pub fn set_conflict_policy(&mut self, policy: MergePolicy) {
        self.conflict_policy = Some(policy);
    }

    pub fn clear_conflict_policy(&mut self) {
        self.conflict_policy = None;
    }

    /// Effective policy (`Abort` when unset).
    pub fn conflict_policy(&self) -> MergePolicy {
        self.conflict_policy.unwrap_or_default()
    }

    /// Raw value: `None` when the policy was never set.
    pub fn conflict_policy_raw(&self) -> Option<MergePolicy> {
        self.conflict_policy
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Table statistics plus a monotonic version.
///
/// `ANALYZE` (or any engine-side refresh) writes through [`Self::upsert`], which
/// bumps [`Self::version`].  Sessions pin that version in their `PlanKey`, so a
/// plan costed with stale statistics can never be reused: the key stops
/// matching and the cache misses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatsCatalog {
    version: u64,
    tables: BTreeMap<u32, TableStats>,
}

impl StatsCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Current statistics version; 0 means "no statistics collected yet".
    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn get(&self, table: u32) -> Option<&TableStats> {
        self.tables.get(&table)
    }

    pub fn len(&self) -> usize {
        self.tables.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tables.is_empty()
    }

    /// Store fresh statistics for `table` and bump the version.
    pub fn upsert(&mut self, table: u32, stats: TableStats) -> u64 {
        self.tables.insert(table, stats);
        self.version = self.version.wrapping_add(1);
        self.version
    }

    /// Drop statistics for `table` (also a version bump: plans must re-cost).
    pub fn remove(&mut self, table: u32) -> Option<TableStats> {
        let removed = self.tables.remove(&table);
        if removed.is_some() {
            self.version = self.version.wrapping_add(1);
        }
        removed
    }

    pub fn iter(&self) -> impl Iterator<Item = (u32, &TableStats)> {
        self.tables.iter().map(|(table, stats)| (*table, stats))
    }
}

/// 函数挥发性：重写链判断表达式可否复制/下推的依据。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FunctionMeta {
    pub name: String,
    pub volatile: bool,
}

/// Full function contract: argument/result types plus pushdown capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionSignature {
    pub name: String,
    #[serde(default)]
    pub args: Vec<SqlType>,
    pub result: SqlType,
    #[serde(default)]
    pub volatile: bool,
    /// Whether the planner may push the function below a scan/exchange.
    #[serde(default)]
    pub pushdown: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FunctionRegistry {
    signatures: BTreeMap<String, FunctionSignature>,
}

impl FunctionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, signature: FunctionSignature) {
        self.signatures.insert(signature.name.clone(), signature);
    }

    pub fn lookup(&self, name: &str) -> Option<&FunctionSignature> {
        self.signatures.get(name)
    }

    pub fn len(&self) -> usize {
        self.signatures.len()
    }

    pub fn is_empty(&self) -> bool {
        self.signatures.is_empty()
    }
}

// ---------------------------------------------------------------------------
// MetaProvider trait（骨架一次定好，内容按阶段加）
// ---------------------------------------------------------------------------

/// catalog 不可用（区别于"表不存在"——`Option` 把两者混起来 = 意外 fail-open：
/// 所有校验静默跳过）。
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct MetaError {
    pub message: String,
}

impl MetaError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

pub type MetaResult<T> = Result<T, MetaError>;

/// 元数据供给契约。**骨架现在定死**（改一次所有实现方都要跟着改）；内容
/// 方法带默认实现按阶段加。实现方合同：
/// - 同一条语句的各阶段必须看同一 `epoch` 快照（计划缓存键带 epoch）；
/// - 返回 `Arc<TableDef>`：查询热路径免克隆，Arc 即快照身份；
/// - 会话 temp 登记（写操作）不进本 trait——由网关侧 overlay 组合实现，
///   在 DDL 执行成功后才登记。
pub trait MetaProvider: Send + Sync {
    /// catalog 快照版本（内容变更时递增）
    fn epoch(&self) -> u64;

    /// 大小写折叠行为由实现方按方言档案决定（fold_key）
    fn table(&self, name: &TableName) -> MetaResult<Option<Arc<TableDef>>>;

    /// 批量接口：提供方背后是远程 IO 时，逐表查有延迟悬崖
    fn tables(&self, names: &[TableName]) -> MetaResult<Vec<Option<Arc<TableDef>>>> {
        names.iter().map(|n| self.table(n)).collect()
    }

    /// 值类型定义（Binding 归一化的解析源）。默认 None = 未建模
    fn value_type(&self, name: &str) -> MetaResult<Option<Arc<ValueType>>> {
        let _ = name;
        Ok(None)
    }

    /// 统计（join reorder / 代价估计输入）。默认 None = 保守
    fn stats(&self, name: &TableName) -> MetaResult<Option<TableStats>> {
        let _ = name;
        Ok(None)
    }

    /// Rich relation metadata when the provider has it (indexes with validity,
    /// partial predicates, expressions and provenance).  Providers backed only
    /// by compact [`TableDef`] may return `None`; consumers then fall back to
    /// `table` + `IndexDef.provenance`.
    fn relation_metadata(&self, name: &TableName) -> MetaResult<Option<Arc<RelationMetadata>>> {
        let _ = name;
        Ok(None)
    }

    /// 函数挥发性（重写下推判断）。默认 None = 未知 → 保守处理
    fn function(&self, name: &str) -> MetaResult<Option<FunctionMeta>> {
        let _ = name;
        Ok(None)
    }
}

// ---------------------------------------------------------------------------
// InMemoryCatalog：参考实现（测试 + 网关内存 overlay 的基底）
// ---------------------------------------------------------------------------

/// 内存 catalog。键 = `TableName::fold_key(fold)`。
#[derive(Debug, Default)]
pub struct InMemoryCatalog {
    tables: HashMap<String, Arc<TableDef>>,
    value_types: HashMap<String, Arc<ValueType>>,
    functions: HashMap<String, FunctionMeta>,
    fold: bool,
    epoch: u64,
}

impl InMemoryCatalog {
    pub fn new(fold: bool) -> Self {
        Self {
            fold,
            ..Self::default()
        }
    }

    pub fn put_table(&mut self, def: TableDef) {
        let key = def.name.fold_key(self.fold);
        self.tables.insert(key, Arc::new(def));
        self.epoch += 1;
    }

    pub fn remove_table(&mut self, name: &TableName) -> Option<Arc<TableDef>> {
        let removed = self.tables.remove(&name.fold_key(self.fold));
        if removed.is_some() {
            self.epoch += 1;
        }
        removed
    }

    pub fn put_value_type(&mut self, vt: ValueType) {
        self.value_types.insert(vt.name.clone(), Arc::new(vt));
        self.epoch += 1;
    }

    pub fn put_function(&mut self, meta: FunctionMeta) {
        self.functions.insert(meta.name.clone(), meta);
        self.epoch += 1;
    }
}

impl MetaProvider for InMemoryCatalog {
    fn epoch(&self) -> u64 {
        self.epoch
    }

    fn table(&self, name: &TableName) -> MetaResult<Option<Arc<TableDef>>> {
        Ok(self.tables.get(&name.fold_key(self.fold)).cloned())
    }

    fn value_type(&self, name: &str) -> MetaResult<Option<Arc<ValueType>>> {
        Ok(self.value_types.get(name).cloned())
    }

    fn function(&self, name: &str) -> MetaResult<Option<FunctionMeta>> {
        Ok(self.functions.get(name).cloned())
    }
}


// ===========================================================================
// Rich unified metadata contract (PG / MySQL / SQLite / DuckDB)
// ===========================================================================
//
// The existing `TableDef`/`ColumnDef`/`IndexDef` remain the compact rewrite/
// validation view.  The types below are the rich metadata surface needed for
// query validation, rewrite and optimization across all four dialects:
// catalog/schema/relation details, column details, full constraints, full
// indexes (expressions/order/nulls/include/predicate/opclass/options) and
// statistics.

/// Fully qualified metadata object name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
pub struct ObjectName {
    #[serde(default)]
    pub catalog: Option<String>,
    #[serde(default)]
    pub schema: Option<String>,
    pub name: String,
}

impl ObjectName {
    pub fn simple(name: impl Into<String>) -> Self {
        Self {
            catalog: None,
            schema: None,
            name: name.into(),
        }
    }

    pub fn qualified(schema: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            catalog: None,
            schema: Some(schema.into()),
            name: name.into(),
        }
    }

    pub fn full(
        catalog: Option<impl Into<String>>,
        schema: Option<impl Into<String>>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            catalog: catalog.map(Into::into),
            schema: schema.map(Into::into),
            name: name.into(),
        }
    }

    pub fn from_table_name(name: &TableName) -> Self {
        Self {
            catalog: None,
            schema: name.schema.clone(),
            name: name.name.clone(),
        }
    }

    pub fn to_table_name(&self) -> TableName {
        TableName {
            schema: self.schema.clone(),
            name: self.name.clone(),
        }
    }

    pub fn fold_key(&self, fold: bool) -> String {
        let f = |s: &str| if fold { s.to_ascii_lowercase() } else { s.to_string() };
        let cat = self.catalog.as_deref().map(|c| format!("{}.", f(c))).unwrap_or_default();
        let sch = self.schema.as_deref().map(|x| format!("{}.", f(x))).unwrap_or_default();
        format!("{cat}{sch}{}", f(&self.name))
    }
}

/// Relation kind (table / view / materialized view / foreign / virtual / temp).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RelationKind {
    Table,
    PartitionedTable,
    View,
    MaterializedView,
    ForeignTable,
    VirtualTable,
    TemporaryTable,
    Other { raw: String },
}

impl Default for RelationKind {
    fn default() -> Self {
        RelationKind::Table
    }
}

// ---------------------------------------------------------------------------
// Dialect-owned metric attributes (MLIR-style core + dialect extension)
// ---------------------------------------------------------------------------
//
// Core fields above are normalized across PG/MySQL/SQLite/DuckDB whenever
// their semantics align.  Anything that is dialect-owned (storage options,
// raw catalog codes, engine/index implementation details, stat1/histogram
// shapes, ...) lives in these typed dialect extensions instead of being
// forced into core fields or parsed out of free-form strings.  `Other` keeps
// an open namespace escape hatch; `options`/`extra` on the core structs stay
// as overflow for unknown future attributes only.

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PgSchemaAttrs {}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MysqlSchemaAttrs {}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SqliteSchemaAttrs {
    #[serde(default)]
    pub file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DuckdbSchemaAttrs {
    #[serde(default)]
    pub sql: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "dialect", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SchemaDialectAttrs {
    Pg(PgSchemaAttrs),
    Mysql(MysqlSchemaAttrs),
    Sqlite(SqliteSchemaAttrs),
    Duckdb(DuckdbSchemaAttrs),
    Other {
        namespace: String,
        attrs: BTreeMap<String, String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PgRelationAttrs {
    #[serde(default)]
    pub reloptions: Option<String>,
    #[serde(default)]
    pub replica_identity: Option<String>,
    #[serde(default)]
    pub is_partition: Option<bool>,
    #[serde(default)]
    pub row_security_enabled: Option<bool>,
    /// `pg_class.relforcerowsecurity`
    #[serde(default)]
    pub force_row_security: Option<bool>,
    /// `pg_class.relispopulated`
    #[serde(default)]
    pub is_populated: Option<bool>,
    /// `pg_class.relhasindex`
    #[serde(default)]
    pub has_index: Option<bool>,
    /// `pg_class.relisshared`
    #[serde(default)]
    pub is_shared: Option<bool>,
    /// `pg_class.relhastriggers`
    #[serde(default)]
    pub has_triggers: Option<bool>,
    /// `pg_class.relhassubclass`
    #[serde(default)]
    pub has_subclass: Option<bool>,
    /// `pg_class.relallvisible`
    #[serde(default)]
    pub all_visible: Option<u64>,
    /// `pg_class.relnatts`
    #[serde(default)]
    pub natts: Option<u32>,
    /// `pg_class.relchecks`
    #[serde(default)]
    pub checks: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MysqlRelationAttrs {
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub row_format: Option<String>,
    #[serde(default)]
    pub auto_increment: Option<u64>,
    #[serde(default)]
    pub version: Option<u64>,
    #[serde(default)]
    pub checksum: Option<u64>,
    #[serde(default)]
    pub create_options: Option<String>,
    #[serde(default)]
    pub table_collation: Option<String>,
    #[serde(default)]
    pub data_free: Option<u64>,
    #[serde(default)]
    pub max_data_length: Option<u64>,
    #[serde(default)]
    pub max_index_length: Option<u64>,
    #[serde(default)]
    pub check_time: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub view_check_option: Option<String>,
    #[serde(default)]
    pub view_is_updatable: Option<String>,
    #[serde(default)]
    pub view_definer: Option<String>,
    #[serde(default)]
    pub view_security_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SqliteRelationAttrs {
    #[serde(default)]
    pub sql: Option<String>,
    #[serde(default)]
    pub without_rowid: Option<bool>,
    #[serde(default)]
    pub strict: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DuckdbRelationAttrs {
    #[serde(default)]
    pub sql: Option<String>,
    #[serde(default)]
    pub internal: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "dialect", rename_all = "snake_case")]
#[non_exhaustive]
pub enum RelationDialectAttrs {
    Pg(PgRelationAttrs),
    Mysql(MysqlRelationAttrs),
    Sqlite(SqliteRelationAttrs),
    Duckdb(DuckdbRelationAttrs),
    Other {
        namespace: String,
        attrs: BTreeMap<String, String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PgColumnAttrs {
    #[serde(default)]
    pub attgenerated_code: Option<String>,
    #[serde(default)]
    pub attidentity_code: Option<String>,
    #[serde(default)]
    pub attstorage: Option<String>,
    #[serde(default)]
    pub attcompression: Option<String>,
    #[serde(default)]
    pub attstattarget: Option<i32>,
    #[serde(default)]
    pub attndims: Option<i32>,
    #[serde(default)]
    pub attbyval: Option<bool>,
    #[serde(default)]
    pub attalign: Option<String>,
    #[serde(default)]
    pub attlen: Option<i32>,
    #[serde(default)]
    pub atttypmod: Option<i32>,
    #[serde(default)]
    pub atthasmissing: Option<bool>,
    #[serde(default)]
    pub attislocal: Option<bool>,
    #[serde(default)]
    pub attinhcount: Option<i32>,
    #[serde(default)]
    pub attoptions: Option<String>,
    #[serde(default)]
    pub attfdwoptions: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MysqlColumnAttrs {
    #[serde(default)]
    pub data_type: Option<String>,
    #[serde(default)]
    pub column_key: Option<String>,
    #[serde(default)]
    pub extra: Option<String>,
    #[serde(default)]
    pub numeric_precision: Option<u64>,
    #[serde(default)]
    pub numeric_scale: Option<i64>,
    #[serde(default)]
    pub character_max_length: Option<u64>,
    #[serde(default)]
    pub character_octet_length: Option<u64>,
    #[serde(default)]
    pub datetime_precision: Option<u64>,
    #[serde(default)]
    pub privileges: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SqliteColumnAttrs {
    #[serde(default)]
    pub hidden_code: Option<i64>,
    #[serde(default)]
    pub pk_position: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DuckdbColumnAttrs {
    #[serde(default)]
    pub internal: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "dialect", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ColumnDialectAttrs {
    Pg(PgColumnAttrs),
    Mysql(MysqlColumnAttrs),
    Sqlite(SqliteColumnAttrs),
    Duckdb(DuckdbColumnAttrs),
    Other {
        namespace: String,
        attrs: BTreeMap<String, String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PgIndexAttrs {
    #[serde(default)]
    pub key_count: Option<u32>,
    #[serde(default)]
    pub is_clustered: Option<bool>,
    #[serde(default)]
    pub is_replident: Option<bool>,
    #[serde(default)]
    pub is_immediate: Option<bool>,
    #[serde(default)]
    pub is_exclusion: Option<bool>,
    #[serde(default)]
    pub is_live: Option<bool>,
    #[serde(default)]
    pub check_xmin: Option<bool>,
    /// `pg_index.indnullsnotdistinct` (UNIQUE NULLS NOT DISTINCT)
    #[serde(default)]
    pub nulls_not_distinct: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MysqlIndexAttrs {
    #[serde(default)]
    pub is_visible: Option<bool>,
    #[serde(default)]
    pub cardinality: Option<u64>,
    #[serde(default)]
    pub nullable: Option<bool>,
    #[serde(default)]
    pub packed: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SqliteIndexAttrs {
    #[serde(default)]
    pub seq: Option<u64>,
    #[serde(default)]
    pub partial: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DuckdbIndexAttrs {
    #[serde(default)]
    pub database_oid: Option<u64>,
    #[serde(default)]
    pub schema_oid: Option<u64>,
    #[serde(default)]
    pub table_oid: Option<u64>,
    #[serde(default)]
    pub index_oid: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "dialect", rename_all = "snake_case")]
#[non_exhaustive]
pub enum IndexDialectAttrs {
    Pg(PgIndexAttrs),
    Mysql(MysqlIndexAttrs),
    Sqlite(SqliteIndexAttrs),
    Duckdb(DuckdbIndexAttrs),
    Other {
        namespace: String,
        attrs: BTreeMap<String, String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PgConstraintAttrs {
    #[serde(default)]
    pub definition: Option<String>,
    #[serde(default)]
    pub match_type: Option<String>,
    #[serde(default)]
    pub no_inherit: Option<bool>,
    #[serde(default)]
    pub is_local: Option<bool>,
    #[serde(default)]
    pub inh_count: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MysqlConstraintAttrs {
    #[serde(default)]
    pub enforced_raw: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SqliteConstraintAttrs {
    #[serde(default)]
    pub pragma_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DuckdbConstraintAttrs {
    #[serde(default)]
    pub constraint_index: Option<u64>,
    #[serde(default)]
    pub constraint_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "dialect", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConstraintDialectAttrs {
    Pg(PgConstraintAttrs),
    Mysql(MysqlConstraintAttrs),
    Sqlite(SqliteConstraintAttrs),
    Duckdb(DuckdbConstraintAttrs),
    Other {
        namespace: String,
        attrs: BTreeMap<String, String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PgTriggerAttrs {
    #[serde(default)]
    pub enabled_code: Option<String>,
    #[serde(default)]
    pub tgtype: Option<i64>,
    #[serde(default)]
    pub is_row: Option<bool>,
    #[serde(default)]
    pub is_internal: Option<bool>,
    #[serde(default)]
    pub deferrable: Option<bool>,
    #[serde(default)]
    pub initially_deferred: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MysqlTriggerAttrs {
    #[serde(default)]
    pub orientation: Option<String>,
    #[serde(default)]
    pub action_order: Option<u64>,
    #[serde(default)]
    pub action_condition: Option<String>,
    #[serde(default)]
    pub action_reference_old_table: Option<String>,
    #[serde(default)]
    pub action_reference_new_table: Option<String>,
    #[serde(default)]
    pub action_reference_old_row: Option<String>,
    #[serde(default)]
    pub action_reference_new_row: Option<String>,
    #[serde(default)]
    pub created: Option<String>,
    #[serde(default)]
    pub sql_mode: Option<String>,
    #[serde(default)]
    pub definer: Option<String>,
    #[serde(default)]
    pub character_set_client: Option<String>,
    #[serde(default)]
    pub collation_connection: Option<String>,
    #[serde(default)]
    pub database_collation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SqliteTriggerAttrs {}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DuckdbTriggerAttrs {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "dialect", rename_all = "snake_case")]
#[non_exhaustive]
pub enum TriggerDialectAttrs {
    Pg(PgTriggerAttrs),
    Mysql(MysqlTriggerAttrs),
    Sqlite(SqliteTriggerAttrs),
    Duckdb(DuckdbTriggerAttrs),
    Other {
        namespace: String,
        attrs: BTreeMap<String, String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PgRelationStatsAttrs {
    #[serde(default)]
    pub last_autoanalyze: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MysqlRelationStatsAttrs {
    #[serde(default)]
    pub data_length: Option<u64>,
    #[serde(default)]
    pub index_length: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SqliteStat1Entry {
    #[serde(default)]
    pub index: Option<String>,
    #[serde(default)]
    pub stat: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SqliteRelationStatsAttrs {
    #[serde(default)]
    pub sqlite_stat1: Vec<SqliteStat1Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DuckdbRelationStatsAttrs {
    #[serde(default)]
    pub estimated_size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "dialect", rename_all = "snake_case")]
#[non_exhaustive]
pub enum RelationStatisticsDialectAttrs {
    Pg(PgRelationStatsAttrs),
    Mysql(MysqlRelationStatsAttrs),
    Sqlite(SqliteRelationStatsAttrs),
    Duckdb(DuckdbRelationStatsAttrs),
    Other {
        namespace: String,
        attrs: BTreeMap<String, String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PgColumnStatsAttrs {
    #[serde(default)]
    pub n_distinct_raw: Option<String>,
    #[serde(default)]
    pub most_common_vals: Vec<String>,
    #[serde(default)]
    pub most_common_freqs: Vec<String>,
    #[serde(default)]
    pub histogram_bounds: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MysqlColumnStatsAttrs {
    #[serde(default)]
    pub histogram_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SqliteColumnStatsAttrs {}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DuckdbColumnStatsAttrs {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "dialect", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ColumnStatisticsDialectAttrs {
    Pg(PgColumnStatsAttrs),
    Mysql(MysqlColumnStatsAttrs),
    Sqlite(SqliteColumnStatsAttrs),
    Duckdb(DuckdbColumnStatsAttrs),
    Other {
        namespace: String,
        attrs: BTreeMap<String, String>,
    },
}

/// Dialect-owned metadata attributes must be addressable with a namespace
/// prefix (`pg.reloptions`, `mysql.engine`, `sqlite.strict`, ...), mirroring
/// MLIR dialect attribute names.
pub trait DialectMetadataAttrs {
    /// Namespace prefix of this attribute block.
    fn namespace(&self) -> &str;

    /// Qualified key `<namespace>.<local>` for a dialect-owned attribute.
    fn qualified_key(&self, local: &str) -> String {
        format!("{}.{}", self.namespace(), local)
    }
}

macro_rules! impl_dialect_metadata_attrs {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl DialectMetadataAttrs for $ty {
                fn namespace(&self) -> &str {
                    match self {
                        Self::Pg(_) => "pg",
                        Self::Mysql(_) => "mysql",
                        Self::Sqlite(_) => "sqlite",
                        Self::Duckdb(_) => "duckdb",
                        Self::Other { namespace, .. } => namespace.as_str(),
                    }
                }
            }
        )+
    };
}

impl_dialect_metadata_attrs!(
    SchemaDialectAttrs,
    RelationDialectAttrs,
    ColumnDialectAttrs,
    IndexDialectAttrs,
    ConstraintDialectAttrs,
    TriggerDialectAttrs,
    RelationStatisticsDialectAttrs,
    ColumnStatisticsDialectAttrs,
);

/// Database schema metadata.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SchemaMeta {
    #[serde(default)]
    pub catalog: Option<String>,
    pub name: String,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub default_charset: Option<String>,
    #[serde(default)]
    pub default_collation: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub is_system: bool,
    #[serde(default)]
    pub dialect: Option<SchemaDialectAttrs>,
    /// Open overflow for unknown dialect attributes (known ones live in
    /// `dialect`).
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

/// Relation-level metadata (without columns/constraints/indexes).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RelationMeta {
    #[serde(default)]
    pub name: ObjectName,
    #[serde(default)]
    pub kind: RelationKind,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub view_definition: Option<String>,
    #[serde(default)]
    pub row_count_estimate: Option<u64>,
    #[serde(default)]
    pub page_count: Option<u64>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub avg_row_length: Option<u64>,
    #[serde(default)]
    pub tablespace: Option<String>,
    #[serde(default)]
    pub persistence: Option<String>,
    #[serde(default)]
    pub dialect: Option<RelationDialectAttrs>,
    /// Open overflow for unknown dialect attributes.
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityGeneration {
    Always,
    ByDefault,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IdentitySpec {
    pub generation: IdentityGeneration,
    #[serde(default)]
    pub start: Option<i64>,
    #[serde(default)]
    pub increment: Option<i64>,
    #[serde(default)]
    pub min: Option<i64>,
    #[serde(default)]
    pub max: Option<i64>,
    #[serde(default)]
    pub cycle: bool,
}

/// Full column metadata (SQLite `table_xinfo`, MySQL `COLUMNS`, PG
/// `pg_attribute`, DuckDB `duckdb_columns()`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnMetadata {
    pub name: String,
    /// 0-based ordinal position.
    pub ordinal: u32,
    pub data_type: SqlType,
    #[serde(default)]
    pub raw_type: String,
    pub nullable: Nullable,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub generated: bool,
    #[serde(default)]
    pub generation_expression: Option<String>,
    #[serde(default)]
    pub identity: Option<IdentitySpec>,
    #[serde(default)]
    pub auto_increment: bool,
    #[serde(default)]
    pub collation: Option<String>,
    #[serde(default)]
    pub charset: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub primary_key: bool,
    #[serde(default)]
    pub dialect: Option<ColumnDialectAttrs>,
    /// Open overflow for unknown dialect attributes.
    #[serde(default)]
    pub extra: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    Asc,
    Desc,
    #[default]
    Default,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NullsOrder {
    First,
    Last,
    #[default]
    Default,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexColumnMetadata {
    /// 0-based position in the index key/include list.
    pub ordinal: u32,
    #[serde(default)]
    pub column: Option<String>,
    #[serde(default)]
    pub expression: Option<String>,
    #[serde(default)]
    pub order: SortOrder,
    #[serde(default)]
    pub nulls: NullsOrder,
    #[serde(default)]
    pub collation: Option<String>,
    #[serde(default)]
    pub opclass: Option<String>,
    #[serde(default)]
    pub prefix_length: Option<u32>,
    #[serde(default)]
    pub included: bool,
    #[serde(default)]
    pub extra: BTreeMap<String, String>,
}

/// Full index metadata: key columns/expressions, order, nulls, collation,
/// opclass, prefix lengths, included columns, partial predicate, tablespace,
/// validity/readiness, origin and dialect-specific options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexMetadata {
    pub name: String,
    #[serde(default)]
    pub relation: ObjectName,
    pub method: IndexMethod,
    #[serde(default)]
    pub unique: bool,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub columns: Vec<IndexColumnMetadata>,
    #[serde(default)]
    pub include_columns: Vec<String>,
    #[serde(default)]
    pub predicate: Option<String>,
    #[serde(default)]
    pub tablespace: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default = "default_true")]
    pub valid: bool,
    #[serde(default = "default_true")]
    pub ready: bool,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub definition: Option<String>,
    #[serde(default)]
    pub dialect: Option<IndexDialectAttrs>,
    /// Open overflow for unknown dialect attributes.
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferentialAction {
    #[default]
    NoAction,
    Restrict,
    Cascade,
    SetNull,
    SetDefault,
}

impl ReferentialAction {
    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "cascade" => ReferentialAction::Cascade,
            "restrict" => ReferentialAction::Restrict,
            "set null" | "set_null" => ReferentialAction::SetNull,
            "set default" | "set_default" => ReferentialAction::SetDefault,
            _ => ReferentialAction::NoAction,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignKeyMetadata {
    #[serde(default)]
    pub name: Option<String>,
    pub columns: Vec<String>,
    pub referenced_relation: ObjectName,
    pub referenced_columns: Vec<String>,
    #[serde(default)]
    pub on_update: ReferentialAction,
    #[serde(default)]
    pub on_delete: ReferentialAction,
    #[serde(default)]
    pub match_type: Option<String>,
    #[serde(default)]
    pub deferrable: bool,
    #[serde(default)]
    pub initially_deferred: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConstraintKind {
    PrimaryKey,
    Unique,
    ForeignKey,
    Check,
    NotNull,
    Exclusion,
    Other { raw: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConstraintMetadata {
    #[serde(default)]
    pub name: Option<String>,
    pub kind: ConstraintKind,
    #[serde(default)]
    pub columns: Vec<String>,
    #[serde(default)]
    pub referenced: Option<ForeignKeyMetadata>,
    #[serde(default)]
    pub expression: Option<String>,
    #[serde(default)]
    pub deferrable: bool,
    #[serde(default)]
    pub initially_deferred: bool,
    #[serde(default)]
    pub enforced: Option<bool>,
    #[serde(default)]
    pub validated: Option<bool>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub dialect: Option<ConstraintDialectAttrs>,
    /// Open overflow for unknown dialect attributes.
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerMetadata {
    pub name: String,
    #[serde(default)]
    pub relation: ObjectName,
    #[serde(default)]
    pub timing: Option<String>,
    #[serde(default)]
    pub events: Vec<String>,
    pub definition: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub dialect: Option<TriggerDialectAttrs>,
    /// Open overflow for unknown dialect attributes.
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

/// Per-column statistics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ColumnStatistics {
    #[serde(default)]
    pub null_fraction: Option<f64>,
    #[serde(default)]
    pub distinct_count: Option<u64>,
    #[serde(default)]
    pub average_width: Option<u32>,
    #[serde(default)]
    pub min_value: Option<String>,
    #[serde(default)]
    pub max_value: Option<String>,
    #[serde(default)]
    pub most_common: Vec<(String, u64)>,
    #[serde(default)]
    pub histogram_buckets: Vec<HistogramBucket>,
    #[serde(default)]
    pub correlation: Option<f64>,
    #[serde(default)]
    pub dialect: Option<ColumnStatisticsDialectAttrs>,
    /// Open overflow for unknown dialect attributes.
    #[serde(default)]
    pub extra: BTreeMap<String, String>,
}

/// Relation-level statistics (optimizer input).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RelationStatistics {
    #[serde(default)]
    pub row_count: Option<u64>,
    #[serde(default)]
    pub page_count: Option<u64>,
    #[serde(default)]
    pub avg_row_length: Option<u64>,
    #[serde(default)]
    pub total_bytes: Option<u64>,
    #[serde(default)]
    pub last_analyzed: Option<String>,
    #[serde(default)]
    pub columns: BTreeMap<String, ColumnStatistics>,
    #[serde(default)]
    pub dialect: Option<RelationStatisticsDialectAttrs>,
    /// Open overflow for unknown dialect attributes.
    #[serde(default)]
    pub extra: BTreeMap<String, String>,
}

/// Complete metadata record for one relation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelationMetadata {
    pub relation: RelationMeta,
    #[serde(default)]
    pub columns: Vec<ColumnMetadata>,
    #[serde(default)]
    pub constraints: Vec<ConstraintMetadata>,
    #[serde(default)]
    pub indexes: Vec<IndexMetadata>,
    #[serde(default)]
    pub triggers: Vec<TriggerMetadata>,
    #[serde(default)]
    pub statistics: Option<RelationStatistics>,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

impl RelationMetadata {
    pub fn primary_key(&self) -> Vec<String> {
        if let Some(c) = self
            .constraints
            .iter()
            .find(|c| matches!(c.kind, ConstraintKind::PrimaryKey))
        {
            return c.columns.clone();
        }
        self.columns
            .iter()
            .filter(|c| c.primary_key)
            .map(|c| c.name.clone())
            .collect()
    }

    pub fn column_index(&self, name: &str) -> Option<u32> {
        self.columns
            .iter()
            .position(|c| c.name == name)
            .map(|i| i as u32)
    }

    /// True when this relation carries at least one physical-introspection
    /// source.  File/semantic overlays never qualify on their own.
    pub fn has_physical_source(&self) -> bool {
        self.sources
            .iter()
            .any(|source| source == "introspect" || source.starts_with("introspect:"))
    }

    fn constraint_is_inherited(constraint: &ConstraintMetadata) -> bool {
        match &constraint.dialect {
            Some(ConstraintDialectAttrs::Pg(attrs)) => {
                attrs.is_local == Some(false) || attrs.inh_count.unwrap_or(0) > 0
            }
            _ => false,
        }
    }

    /// Classify one rich constraint metadata record for rewrite safety.
    pub fn constraint_provenance(
        &self,
        constraint: &ConstraintMetadata,
    ) -> ConstraintProvenance {
        if !self.has_physical_source() {
            return ConstraintProvenance::Logical;
        }
        if Self::constraint_is_inherited(constraint) {
            return ConstraintProvenance::Inherited;
        }
        if constraint.enforced == Some(true) && constraint.validated != Some(false) {
            ConstraintProvenance::PhysicalEnforced
        } else {
            ConstraintProvenance::Logical
        }
    }

    /// Classify one rich index metadata record for rewrite safety.
    pub fn index_provenance(&self, index: &IndexMetadata) -> ConstraintProvenance {
        if !self.has_physical_source() {
            return ConstraintProvenance::Logical;
        }
        let key_columns: Vec<&IndexColumnMetadata> = index
            .columns
            .iter()
            .filter(|column| !column.included)
            .collect();
        let column_only_keys = !key_columns.is_empty()
            && key_columns.iter().all(|column| {
                column
                    .column
                    .as_deref()
                    .is_some_and(|name| !name.trim().is_empty())
                    && column.expression.is_none()
            });
        if index.valid && index.ready && index.predicate.is_none() && column_only_keys {
            ConstraintProvenance::PhysicalEnforced
        } else {
            ConstraintProvenance::Logical
        }
    }

    /// Convert to the compact `TableDef` consumed by existing validation and
    /// rewrite (DISTINCT/JOIN elimination etc.).
    pub fn to_table_def(&self, scope: Scope) -> TableDef {
        let columns = self
            .columns
            .iter()
            .map(|c| ColumnDef {
                name: c.name.clone(),
                ty: c.data_type.clone(),
                raw: if c.raw_type.is_empty() {
                    None
                } else {
                    Some(c.raw_type.clone())
                },
                nullable: c.nullable,
                default: match (&c.identity, &c.default) {
                    (Some(_), _) => Some(DefaultSpec::Identity),
                    (None, Some(d)) => Some(DefaultSpec::Literal(Literal::Text(d.clone()))),
                    (None, None) if c.auto_increment => Some(DefaultSpec::AutoIncrement),
                    (None, None) => None,
                },
                generated: c.generated,
                collation: c.collation.clone(),
            })
            .collect();
        let mut unique = Vec::new();
        let mut foreign_keys = Vec::new();
        let mut checks = Vec::new();
        let mut index_defs = Vec::new();
        let mut primary_key_provenance = if self.has_physical_source()
            && self
                .columns
                .iter()
                .filter(|column| column.primary_key)
                .count()
                > 0
        {
            ConstraintProvenance::PhysicalEnforced
        } else {
            ConstraintProvenance::Logical
        };
        for c in &self.constraints {
            match &c.kind {
                ConstraintKind::Unique => unique.push(UniqueConstraint {
                    name: c.name.clone(),
                    columns: c.columns.clone(),
                    provenance: self.constraint_provenance(c),
                }),
                ConstraintKind::PrimaryKey => {
                    primary_key_provenance = self.constraint_provenance(c);
                }
                ConstraintKind::ForeignKey => {
                    if let Some(fk) = &c.referenced {
                        foreign_keys.push(ForeignKey {
                            name: c.name.clone().or_else(|| fk.name.clone()),
                            columns: fk.columns.clone(),
                            references: fk.referenced_relation.to_table_name(),
                            referenced_columns: fk.referenced_columns.clone(),
                        });
                    }
                }
                ConstraintKind::Check => {
                    if let Some(expr) = &c.expression {
                        checks.push(CheckConstraint {
                            name: c.name.clone(),
                            expression: expr.clone(),
                        });
                    }
                }
                ConstraintKind::Exclusion => {
                    if let Some(expr) = &c.expression {
                        checks.push(CheckConstraint {
                            name: c.name.clone(),
                            expression: expr.clone(),
                        });
                    }
                }
                _ => {}
            }
        }
        for idx in &self.indexes {
            let columns: Vec<String> = idx
                .columns
                .iter()
                .filter(|c| !c.included)
                .map(|c| {
                    c.column
                        .clone()
                        .or_else(|| c.expression.clone())
                        .unwrap_or_default()
                })
                .filter(|s| !s.is_empty())
                .collect();
            index_defs.push(IndexDef {
                name: idx.name.clone(),
                columns,
                unique: idx.unique,
                method: idx.method.clone(),
                provenance: self.index_provenance(idx),
            });
        }
        let table_checks: Vec<CheckDef> = self
            .constraints
            .iter()
            .filter(|c| matches!(c.kind, ConstraintKind::Check))
            .filter_map(|c| {
                c.expression.as_ref().map(|expr| CheckDef {
                    name: c.name.clone(),
                    expr: expr.clone(),
                })
            })
            .collect();

        TableDef {
            name: self.relation.name.to_table_name(),
            scope,
            columns,
            constraints: TableConstraints {
                unique,
                foreign_keys,
                checks,
            },
            primary_key: self.primary_key(),
            primary_key_provenance,
            indexes: index_defs,
            value_types: Vec::new(),
            ext_fields: Vec::new(),
            checks: table_checks,
            sources: self.sources.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Comprehensive catalog objects and namespaced extension attributes
// ---------------------------------------------------------------------------

/// Typed values for namespaced dialect extension attributes.  Core fields stay
/// typed/normalized; every key in `dialect_attrs` MUST carry its dialect
/// namespace prefix (`pg.*`, `mysql.*`, `sqlite.*`, `duckdb.*`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
#[non_exhaustive]
pub enum MetaValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    List(Vec<MetaValue>),
    Map(BTreeMap<String, MetaValue>),
}

impl MetaValue {
    pub fn as_text(&self) -> Option<&str> {
        match self {
            MetaValue::Text(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            MetaValue::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            MetaValue::Int(value) => Some(*value),
            _ => None,
        }
    }
}

/// Build a namespace-prefixed dialect attribute key (`pg.reloptions`).  Keys
/// already carrying a namespace prefix are preserved.
pub fn namespaced_attr_key(namespace: &str, key: &str) -> String {
    if key.contains('.') {
        key.to_string()
    } else {
        format!("{}.{}", namespace, key)
    }
}

/// Insert a dialect-owned attribute with an enforced namespace prefix.
pub fn insert_dialect_attr(
    attrs: &mut BTreeMap<String, MetaValue>,
    namespace: &str,
    key: &str,
    value: MetaValue,
) {
    attrs.insert(namespaced_attr_key(namespace, key), value);
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TypeObjectKind {
    Base,
    Composite,
    Domain,
    Enum,
    Range,
    Multirange,
    Alias,
    Other { raw: String },
}

impl Default for TypeObjectKind {
    fn default() -> Self {
        TypeObjectKind::Base
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SequenceMetadata {
    #[serde(default)]
    pub name: ObjectName,
    #[serde(default = "default_sequence_sql_type")]
    pub data_type: SqlType,
    #[serde(default)]
    pub raw_type: String,
    #[serde(default)]
    pub start: Option<i64>,
    #[serde(default)]
    pub increment: Option<i64>,
    #[serde(default)]
    pub min: Option<i64>,
    #[serde(default)]
    pub max: Option<i64>,
    #[serde(default)]
    pub cache: Option<i64>,
    #[serde(default)]
    pub cycle: bool,
    #[serde(default)]
    pub owned_by: Option<ObjectName>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub dialect_attrs: BTreeMap<String, MetaValue>,
}

fn default_sequence_sql_type() -> SqlType {
    SqlType::Int {
        bits: 64,
        signed: true,
    }
}

impl Default for SequenceMetadata {
    fn default() -> Self {
        Self {
            name: ObjectName::default(),
            data_type: default_sequence_sql_type(),
            raw_type: String::new(),
            start: None,
            increment: None,
            min: None,
            max: None,
            cache: None,
            cycle: false,
            owned_by: None,
            comment: None,
            dialect_attrs: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TypeMetadata {
    #[serde(default)]
    pub name: ObjectName,
    #[serde(default)]
    pub kind: TypeObjectKind,
    #[serde(default)]
    pub raw_type: Option<String>,
    #[serde(default)]
    pub base_type: Option<SqlType>,
    #[serde(default)]
    pub enum_values: Vec<String>,
    #[serde(default)]
    pub domain_constraints: Vec<ConstraintMetadata>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub dialect_attrs: BTreeMap<String, MetaValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RoutineKind {
    Function,
    Procedure,
    Aggregate,
    Window,
    Macro,
    Other { raw: String },
}

impl Default for RoutineKind {
    fn default() -> Self {
        RoutineKind::Function
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RoutineMetadata {
    #[serde(default)]
    pub name: ObjectName,
    #[serde(default)]
    pub kind: RoutineKind,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub arguments: Option<String>,
    #[serde(default)]
    pub arg_types: Vec<String>,
    #[serde(default)]
    pub return_type: Option<String>,
    #[serde(default)]
    pub returns_set: bool,
    #[serde(default)]
    pub volatility: Option<String>,
    #[serde(default)]
    pub deterministic: Option<bool>,
    #[serde(default)]
    pub strict: Option<bool>,
    #[serde(default)]
    pub security_definer: Option<bool>,
    #[serde(default)]
    pub definition: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub dialect_attrs: BTreeMap<String, MetaValue>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ExtensionMetadata {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub schema: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub relocatable: Option<bool>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub dialect_attrs: BTreeMap<String, MetaValue>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PolicyMetadata {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub relation: ObjectName,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub permissive: Option<bool>,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub using_expression: Option<String>,
    #[serde(default)]
    pub with_check_expression: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub dialect_attrs: BTreeMap<String, MetaValue>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PartitionMetadata {
    #[serde(default)]
    pub parent: ObjectName,
    #[serde(default)]
    pub child: ObjectName,
    #[serde(default)]
    pub strategy: Option<String>,
    #[serde(default)]
    pub expression: Option<String>,
    #[serde(default)]
    pub bound: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub position: Option<u32>,
    #[serde(default)]
    pub tablespace: Option<String>,
    #[serde(default)]
    pub dialect_attrs: BTreeMap<String, MetaValue>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PrivilegeMetadata {
    #[serde(default)]
    pub grantor: Option<String>,
    #[serde(default)]
    pub grantee: Option<String>,
    #[serde(default)]
    pub object: ObjectName,
    #[serde(default)]
    pub object_kind: Option<String>,
    #[serde(default)]
    pub privilege: String,
    #[serde(default)]
    pub grantable: Option<bool>,
    #[serde(default)]
    pub dialect_attrs: BTreeMap<String, MetaValue>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TablespaceMetadata {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub dialect_attrs: BTreeMap<String, MetaValue>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ExtendedStatisticsMetadata {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub relation: ObjectName,
    #[serde(default)]
    pub kinds: Vec<String>,
    #[serde(default)]
    pub expressions: Vec<String>,
    #[serde(default)]
    pub definition: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub dialect_attrs: BTreeMap<String, MetaValue>,
}

/// Generic catch-all for remaining dialect catalog objects (operators, casts,
/// foreign wrappers/servers, publications/subscriptions, events, rules, etc.).
/// `attributes` holds namespaced facts and preserves source columns not yet
/// promoted to a common typed field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CatalogObjectMetadata {
    /// Owning catalog namespace (`pg`, `mysql`, `sqlite`, `duckdb`).
    #[serde(default)]
    pub namespace: String,
    /// Local object kind, e.g. `operator`, `cast`, `event`, `publication`.
    pub kind: String,
    #[serde(default)]
    pub name: ObjectName,
    #[serde(default)]
    pub parent: Option<ObjectName>,
    #[serde(default)]
    pub definition: Option<String>,
    #[serde(default)]
    pub attributes: BTreeMap<String, MetaValue>,
}

impl CatalogObjectMetadata {
    pub fn insert_attr(&mut self, key: &str, value: MetaValue) {
        let namespace = self.namespace.clone();
        insert_dialect_attr(&mut self.attributes, &namespace, key, value);
    }
}

/// Complete metadata snapshot for a database/dialect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetadataSnapshot {
    pub dialect: Dialect,
    #[serde(default)]
    pub schemas: Vec<SchemaMeta>,
    #[serde(default)]
    pub relations: Vec<RelationMetadata>,
    #[serde(default)]
    pub sequences: Vec<SequenceMetadata>,
    #[serde(default)]
    pub types: Vec<TypeMetadata>,
    #[serde(default)]
    pub routines: Vec<RoutineMetadata>,
    #[serde(default)]
    pub extensions: Vec<ExtensionMetadata>,
    #[serde(default)]
    pub policies: Vec<PolicyMetadata>,
    #[serde(default)]
    pub partitions: Vec<PartitionMetadata>,
    #[serde(default)]
    pub privileges: Vec<PrivilegeMetadata>,
    #[serde(default)]
    pub tablespaces: Vec<TablespaceMetadata>,
    #[serde(default)]
    pub extended_statistics: Vec<ExtendedStatisticsMetadata>,
    #[serde(default)]
    pub catalog_objects: Vec<CatalogObjectMetadata>,
    #[serde(default)]
    pub dialect_attributes: Vec<CatalogObjectMetadata>,
    #[serde(default)]
    pub sources: Vec<String>,
}

impl MetadataSnapshot {
    pub fn new(dialect: Dialect) -> Self {
        Self {
            dialect,
            schemas: Vec::new(),
            relations: Vec::new(),
            sequences: Vec::new(),
            types: Vec::new(),
            routines: Vec::new(),
            extensions: Vec::new(),
            policies: Vec::new(),
            partitions: Vec::new(),
            privileges: Vec::new(),
            tablespaces: Vec::new(),
            extended_statistics: Vec::new(),
            catalog_objects: Vec::new(),
            dialect_attributes: Vec::new(),
            sources: Vec::new(),
        }
    }
}

/// Unified metadata provider interface (PG / MySQL / SQLite / DuckDB).
///
/// Consumers performing query validation, rewriting and optimization should
/// depend on this trait (or on [`MetaProvider`] via [`InMemoryMetadataCatalog`]).
pub trait MetadataProvider: Send + Sync {
    fn dialect(&self) -> Dialect;
    fn epoch(&self) -> u64;
    fn schemas(&self) -> MetaResult<Vec<SchemaMeta>>;
    fn relations(&self, schema: Option<&str>) -> MetaResult<Vec<RelationMeta>>;
    fn relation(&self, name: &ObjectName) -> MetaResult<Option<Arc<RelationMetadata>>>;

    fn indexes(&self, name: &ObjectName) -> MetaResult<Vec<IndexMetadata>> {
        Ok(self
            .relation(name)?
            .map(|r| r.indexes.clone())
            .unwrap_or_default())
    }

    fn constraints(&self, name: &ObjectName) -> MetaResult<Vec<ConstraintMetadata>> {
        Ok(self
            .relation(name)?
            .map(|r| r.constraints.clone())
            .unwrap_or_default())
    }

    fn statistics(&self, name: &ObjectName) -> MetaResult<Option<RelationStatistics>> {
        Ok(self.relation(name)?.and_then(|r| r.statistics.clone()))
    }

    /// Adapter to the compact rewrite/validation provider.
    fn table_def(&self, name: &ObjectName) -> MetaResult<Option<Arc<TableDef>>> {
        Ok(self
            .relation(name)?
            .map(|rel| Arc::new(rel.to_table_def(Scope::Shared))))
    }
}

/// In-memory rich metadata catalog (reference provider; also implements
/// [`MetaProvider`] for existing rewrite/validation consumers).
#[derive(Debug, Clone)]
pub struct InMemoryMetadataCatalog {
    dialect: Dialect,
    fold: bool,
    epoch: u64,
    schemas: Vec<SchemaMeta>,
    relations: Vec<Arc<RelationMetadata>>,
    sequences: Vec<SequenceMetadata>,
    types: Vec<TypeMetadata>,
    routines: Vec<RoutineMetadata>,
    extensions: Vec<ExtensionMetadata>,
    policies: Vec<PolicyMetadata>,
    partitions: Vec<PartitionMetadata>,
    privileges: Vec<PrivilegeMetadata>,
    tablespaces: Vec<TablespaceMetadata>,
    extended_statistics: Vec<ExtendedStatisticsMetadata>,
    catalog_objects: Vec<CatalogObjectMetadata>,
    dialect_attributes: Vec<CatalogObjectMetadata>,
}

impl InMemoryMetadataCatalog {
    pub fn new(dialect: Dialect) -> Self {
        Self {
            dialect,
            fold: true,
            epoch: 0,
            schemas: Vec::new(),
            relations: Vec::new(),
            sequences: Vec::new(),
            types: Vec::new(),
            routines: Vec::new(),
            extensions: Vec::new(),
            policies: Vec::new(),
            partitions: Vec::new(),
            privileges: Vec::new(),
            tablespaces: Vec::new(),
            extended_statistics: Vec::new(),
            catalog_objects: Vec::new(),
            dialect_attributes: Vec::new(),
        }
    }

    pub fn with_fold(mut self, fold: bool) -> Self {
        self.fold = fold;
        self
    }

    pub fn from_snapshot(snapshot: MetadataSnapshot) -> Self {
        let mut cat = Self::new(snapshot.dialect);
        cat.schemas = snapshot.schemas;
        cat.relations = snapshot.relations.into_iter().map(Arc::new).collect();
        cat.sequences = snapshot.sequences;
        cat.types = snapshot.types;
        cat.routines = snapshot.routines;
        cat.extensions = snapshot.extensions;
        cat.policies = snapshot.policies;
        cat.partitions = snapshot.partitions;
        cat.privileges = snapshot.privileges;
        cat.tablespaces = snapshot.tablespaces;
        cat.extended_statistics = snapshot.extended_statistics;
        cat.catalog_objects = snapshot.catalog_objects;
        cat.dialect_attributes = snapshot.dialect_attributes;
        if !snapshot.sources.is_empty() {
            cat.epoch = cat.epoch.saturating_add(1);
        }
        cat
    }

    pub fn snapshot(&self) -> MetadataSnapshot {
        MetadataSnapshot {
            dialect: self.dialect,
            schemas: self.schemas.clone(),
            relations: self.relations.iter().map(|r| (**r).clone()).collect(),
            sequences: self.sequences.clone(),
            types: self.types.clone(),
            routines: self.routines.clone(),
            extensions: self.extensions.clone(),
            policies: self.policies.clone(),
            partitions: self.partitions.clone(),
            privileges: self.privileges.clone(),
            tablespaces: self.tablespaces.clone(),
            extended_statistics: self.extended_statistics.clone(),
            catalog_objects: self.catalog_objects.clone(),
            dialect_attributes: self.dialect_attributes.clone(),
            sources: self
                .relations
                .iter()
                .flat_map(|r| r.sources.iter().cloned())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect(),
        }
    }

    pub fn put_schema(&mut self, schema: SchemaMeta) {
        if let Some(slot) = self.schemas.iter_mut().find(|s| {
            let eq = |a: &str, b: Option<&str>| match b {
                Some(b) if self.fold => a.eq_ignore_ascii_case(b),
                Some(b) => a == b,
                None => true,
            };
            eq(&s.name, Some(&schema.name))
                && match (&s.catalog, &schema.catalog) {
                    (Some(a), Some(b)) if self.fold => a.eq_ignore_ascii_case(b),
                    (Some(a), Some(b)) => a == b,
                    (None, None) => true,
                    _ => false,
                }
        }) {
            *slot = schema;
        } else {
            self.schemas.push(schema);
        }
        self.epoch = self.epoch.saturating_add(1);
    }

    pub fn put_relation(&mut self, relation: RelationMetadata) {
        let key = relation.relation.name.fold_key(self.fold);
        if let Some(slot) = self
            .relations
            .iter_mut()
            .find(|r| r.relation.name.fold_key(self.fold) == key)
        {
            *slot = Arc::new(relation);
        } else {
            self.relations.push(Arc::new(relation));
        }
        self.epoch = self.epoch.saturating_add(1);
    }

    pub fn remove_relation(&mut self, name: &ObjectName) -> bool {
        let key = name.fold_key(self.fold);
        let before = self.relations.len();
        self.relations
            .retain(|r| r.relation.name.fold_key(self.fold) != key);
        if self.relations.len() != before {
            self.epoch = self.epoch.saturating_add(1);
            true
        } else {
            false
        }
    }

    pub fn update_statistics(
        &mut self,
        name: &ObjectName,
        statistics: RelationStatistics,
    ) -> bool {
        let Some(index) = self.find_relation_index(name) else {
            return false;
        };
        let mut next = (*self.relations[index]).clone();
        next.statistics = Some(statistics);
        self.relations[index] = Arc::new(next);
        self.epoch = self.epoch.saturating_add(1);
        true
    }

    fn name_eq(&self, a: &str, b: &str) -> bool {
        if self.fold {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    }

    fn opt_eq(&self, stored: &Option<String>, wanted: &Option<String>) -> bool {
        match wanted {
            Some(w) => stored.as_deref().is_some_and(|s| self.name_eq(s, w)),
            None => true,
        }
    }

    fn find_relation_index(&self, wanted: &ObjectName) -> Option<usize> {
        self.relations.iter().position(|r| {
            self.opt_eq(&r.relation.name.catalog, &wanted.catalog)
                && self.opt_eq(&r.relation.name.schema, &wanted.schema)
                && self.name_eq(&r.relation.name.name, &wanted.name)
        })
    }
}

impl MetadataProvider for InMemoryMetadataCatalog {
    fn dialect(&self) -> Dialect {
        self.dialect
    }

    fn epoch(&self) -> u64 {
        self.epoch
    }

    fn schemas(&self) -> MetaResult<Vec<SchemaMeta>> {
        Ok(self.schemas.clone())
    }

    fn relations(&self, schema: Option<&str>) -> MetaResult<Vec<RelationMeta>> {
        Ok(self
            .relations
            .iter()
            .filter(|r| {
                schema.is_none_or(|wanted| {
                    r.relation
                        .name
                        .schema
                        .as_deref()
                        .is_some_and(|s| self.name_eq(s, wanted))
                })
            })
            .map(|r| r.relation.clone())
            .collect())
    }

    fn relation(&self, name: &ObjectName) -> MetaResult<Option<Arc<RelationMetadata>>> {
        Ok(self.find_relation_index(name).map(|i| self.relations[i].clone()))
    }
}

impl MetaProvider for InMemoryMetadataCatalog {
    fn epoch(&self) -> u64 {
        self.epoch
    }

    fn table(&self, name: &TableName) -> MetaResult<Option<Arc<TableDef>>> {
        self.table_def(&ObjectName::from_table_name(name))
    }

    fn relation_metadata(&self, name: &TableName) -> MetaResult<Option<Arc<RelationMetadata>>> {
        MetadataProvider::relation(self, &ObjectName::from_table_name(name))
    }

    fn stats(&self, name: &TableName) -> MetaResult<Option<TableStats>> {
        let Some(rel) = self.relation(&ObjectName::from_table_name(name))? else {
            return Ok(None);
        };
        let Some(stats) = &rel.statistics else {
            return Ok(None);
        };
        let rows = stats.row_count.unwrap_or(0);
        let mut out = TableStats::new(rows);
        if let Some(s) = &rel.statistics {
            for (col, cs) in &s.columns {
                if let Some(ndv) = cs.distinct_count {
                    out.ndv.insert(col.clone(), ndv.max(1));
                }
                let min = cs.min_value.as_deref().and_then(|v| v.parse::<i64>().ok());
                let max = cs.max_value.as_deref().and_then(|v| v.parse::<i64>().ok());
                if let (Some(min), Some(max)) = (min, max) {
                    out.columns.insert(
                        col.clone(),
                        ColumnStats {
                            min,
                            max,
                            buckets: cs.histogram_buckets.clone(),
                        },
                    );
                }
            }
        }
        Ok(Some(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn money_type() -> ValueType {
        ValueType {
            name: "Money".into(),
            fields: vec![
                ValueField {
                    name: "amount".into(),
                    ty: SqlType::Decimal {
                        p: Some(18),
                        s: Some(4),
                    },
                    required: true,
                },
                ValueField {
                    name: "currency".into(),
                    ty: SqlType::Text {
                        max: Some(3),
                        padded: false,
                    },
                    required: true,
                },
            ],
            constraints: vec![
                ValueConstraint::NullCoupled(vec!["amount".into(), "currency".into()]),
                ValueConstraint::ScaleFollows {
                    amount: "amount".into(),
                    currency: "currency".into(),
                },
            ],
        }
    }

    /// serde round-trip byte-equal（稳定面承诺的最低形式；扩展字段一律
    /// serde(default) 保证旧 JSON 仍可读）
    #[test]
    fn sql_type_serde_roundtrip_byte_equal() {
        let cases: Vec<SqlType> = vec![
            SqlType::Bool,
            SqlType::Int {
                bits: 64,
                signed: false,
            },
            SqlType::Decimal {
                p: None,
                s: None,
            },
            SqlType::Decimal {
                p: Some(18),
                s: Some(-2),
            },
            SqlType::Text {
                max: None,
                padded: true,
            },
            SqlType::Timestamp {
                instant: true,
                precision: Some(6),
            },
            SqlType::Json { normalized: true },
            SqlType::Enum {
                name: Some("mood".into()),
                values: vec!["ok".into(), "sad".into()],
            },
            SqlType::Vector {
                dim: Some(1536),
                elem: VectorElem::F32,
            },
            SqlType::Array {
                elem: Box::new(SqlType::Int {
                    bits: 32,
                    signed: true,
                }),
            },
            SqlType::Other {
                raw: "inet".into(),
            },
        ];
        for ty in cases {
            let json = serde_json::to_string(&ty).unwrap();
            let back: SqlType = serde_json::from_str(&json).unwrap();
            assert_eq!(back, ty, "{json}");
            let json2 = serde_json::to_string(&back).unwrap();
            assert_eq!(json, json2, "序列化不稳定: {json} vs {json2}");
        }
    }

    /// 绑定校验：缺 required 槽 / 越界 / 未知字段 / 重复绑定——fail-closed
    #[test]
    fn binding_validation_fail_closed() {
        let vt = Arc::new(money_type());
        let ok = ValueTypeBinding {
            value_type: vt.clone(),
            slots: vec![
                ("amount".into(), SlotRef::Column(0)),
                ("currency".into(), SlotRef::Column(1)),
            ],
        };
        assert!(ok.validate(2).is_ok());
        assert!(ok.validate(2).is_ok());

        // 缺 currency 槽（required）
        let missing = ValueTypeBinding {
            value_type: vt.clone(),
            slots: vec![("amount".into(), SlotRef::Column(0))],
        };
        assert!(missing.validate(2).is_err());

        // 列下标越界
        let oob = ValueTypeBinding {
            value_type: vt.clone(),
            slots: vec![
                ("amount".into(), SlotRef::Column(0)),
                ("currency".into(), SlotRef::Column(7)),
            ],
        };
        assert!(oob.validate(2).is_err());

        // 未知字段名（精确匹配，防前缀静默失配）
        let unknown = ValueTypeBinding {
            value_type: vt.clone(),
            slots: vec![
                ("amount".into(), SlotRef::Column(0)),
                ("curr".into(), SlotRef::Column(1)),
            ],
        };
        assert!(unknown.validate(2).is_err());

        // 常量槽合法（整表单币种）
        let const_slot = ValueTypeBinding {
            value_type: vt,
            slots: vec![
                ("amount".into(), SlotRef::Column(0)),
                ("currency".into(), SlotRef::Const(Literal::Text("CNY".into()))),
            ],
        };
        assert!(const_slot.validate(1).is_ok());
    }

    /// NullCoupled 展开：物理列 → CHECK 文本；Const 槽 → Fixed 展开；
    /// ScaleFollows 不展开（运行时语义）
    #[test]
    fn expanded_checks_shapes() {
        let vt = Arc::new(money_type());
        let binding = ValueTypeBinding {
            value_type: vt,
            slots: vec![
                ("amount".into(), SlotRef::Column(2)),
                ("currency".into(), SlotRef::Column(3)),
            ],
        };
        let checks = binding.expanded_checks("orders").unwrap();
        assert_eq!(checks.len(), 1, "{checks:?}");
        assert_eq!(checks[0].name.as_deref(), Some("orders_Money_null_coupled"));
        assert_eq!(
            checks[0].expr,
            "(c2 IS NULL AND c3 IS NULL) OR (c2 IS NOT NULL AND c3 IS NOT NULL)"
        );

        // Const 槽上的 NullCoupled → 拒绝展开（诚实边界，不静默）
        let binding = ValueTypeBinding {
            value_type: Arc::new(money_type()),
            slots: vec![
                ("amount".into(), SlotRef::Column(2)),
                ("currency".into(), SlotRef::Const(Literal::Text("CNY".into()))),
            ],
        };
        assert!(binding.expanded_checks("orders").is_err());
    }

    /// InMemoryCatalog：存在/不存在/catalog 不可用三态分离；epoch 快照
    #[test]
    fn in_memory_catalog_tri_state() {
        let mut cat = InMemoryCatalog::new(true);
        assert_eq!(cat.epoch(), 0);
        cat.put_table(TableDef {
            name: TableName::simple("Orders"),
            scope: Scope::Shared,
            columns: vec![ColumnDef {
                name: "id".into(),
                ty: SqlType::Uuid,
                raw: Some("uuid".into()),
                nullable: Nullable::No,
                default: None,
                generated: false,
                collation: None,
            }],
            constraints: TableConstraints::default(),
            primary_key: vec!["id".into()],
            primary_key_provenance: ConstraintProvenance::Logical,
            indexes: vec![],
            value_types: vec![],
            ext_fields: vec![],
            checks: vec![],
            sources: vec!["loom:sys.shop.Order".into()],
        });
        let e0 = cat.epoch();
        assert!(e0 > 0);

        // 大小写折叠键命中
        let hit = cat.table(&TableName::simple("orders")).unwrap();
        assert!(hit.is_some());
        assert_eq!(hit.unwrap().columns.len(), 1);
        // 不存在 ≠ 不可用：Ok(None)
        assert!(cat.table(&TableName::simple("nope")).unwrap().is_none());
        // schema 限定与折叠键区分
        assert!(cat
            .table(&TableName::qualified("other", "orders"))
            .unwrap()
            .is_none());

        cat.put_value_type(money_type());
        assert!(cat.value_type("Money").unwrap().is_some());
        cat.put_function(FunctionMeta {
            name: "random".into(),
            volatile: true,
        });
        assert!(cat.function("random").unwrap().unwrap().volatile);
        assert!(cat.epoch() > e0);
    }

    /// TableName 归一键：fold 开关与 schema 限定
    #[test]
    fn table_name_fold_keys() {
        let t = TableName::simple("MixedCase");
        assert_eq!(t.fold_key(true), "mixedcase");
        assert_eq!(t.fold_key(false), "MixedCase");
        let q = TableName::qualified("PG_Catalog", "Tables");
        assert_eq!(q.fold_key(true), "pg_catalog.tables");
    }

    #[test]
    fn rich_metadata_contract_roundtrips_and_provides_compact_views() {
        let snapshot = MetadataSnapshot {
            dialect: Dialect::Pg,
            schemas: vec![SchemaMeta {
                catalog: Some("app".into()),
                name: "public".into(),
                ..Default::default()
            }],
            relations: vec![RelationMetadata {
                relation: RelationMeta {
                    name: ObjectName::full(Some("app"), Some("public"), "orders"),
                    kind: RelationKind::Table,
                    dialect: Some(RelationDialectAttrs::Pg(PgRelationAttrs {
                        reloptions: Some("fillfactor=90".into()),
                        ..Default::default()
                    })),
                    ..Default::default()
                },
                columns: vec![ColumnMetadata {
                    name: "id".into(),
                    ordinal: 0,
                    data_type: SqlType::Int {
                        bits: 64,
                        signed: true,
                    },
                    raw_type: "bigint".into(),
                    nullable: Nullable::No,
                    default: None,
                    generated: false,
                    generation_expression: None,
                    identity: Some(IdentitySpec {
                        generation: IdentityGeneration::ByDefault,
                        start: None,
                        increment: None,
                        min: None,
                        max: None,
                        cycle: false,
                    }),
                    auto_increment: true,
                    collation: None,
                    charset: None,
                    comment: None,
                    hidden: false,
                    primary_key: true,
                    dialect: Some(ColumnDialectAttrs::Pg(PgColumnAttrs {
                        attidentity_code: Some("d".into()),
                        ..Default::default()
                    })),
                    extra: BTreeMap::new(),
                }],
                constraints: vec![ConstraintMetadata {
                    name: Some("orders_pkey".into()),
                    kind: ConstraintKind::PrimaryKey,
                    columns: vec!["id".into()],
                    referenced: None,
                    expression: None,
                    deferrable: false,
                    initially_deferred: false,
                    enforced: Some(true),
                    validated: Some(true),
                    comment: None,
                    dialect: Some(ConstraintDialectAttrs::Pg(PgConstraintAttrs {
                        definition: Some("PRIMARY KEY (id)".into()),
                        ..Default::default()
                    })),
                    options: BTreeMap::new(),
                }],
                indexes: vec![IndexMetadata {
                    name: "orders_pkey".into(),
                    relation: ObjectName::full(Some("app"), Some("public"), "orders"),
                    method: IndexMethod::BTree,
                    unique: true,
                    primary: true,
                    columns: vec![IndexColumnMetadata {
                        ordinal: 0,
                        column: Some("id".into()),
                        expression: None,
                        order: SortOrder::Asc,
                        nulls: NullsOrder::Last,
                        collation: None,
                        opclass: Some("int8_ops".into()),
                        prefix_length: None,
                        included: false,
                        extra: BTreeMap::new(),
                    }],
                    include_columns: Vec::new(),
                    predicate: None,
                    tablespace: None,
                    comment: None,
                    valid: true,
                    ready: true,
                    origin: None,
                    definition: None,
                    dialect: Some(IndexDialectAttrs::Pg(PgIndexAttrs {
                        key_count: Some(1),
                        ..Default::default()
                    })),
                    options: BTreeMap::new(),
                }],
                triggers: Vec::new(),
                statistics: Some(RelationStatistics {
                    row_count: Some(42),
                    columns: BTreeMap::from([(
                        "id".into(),
                        ColumnStatistics {
                            distinct_count: Some(42),
                            min_value: Some("1".into()),
                            max_value: Some("42".into()),
                            ..Default::default()
                        },
                    )]),
                    ..Default::default()
                }),
                sources: vec!["introspect:pg".into()],
                options: BTreeMap::new(),
            }],
            sequences: Vec::new(),
            types: Vec::new(),
            routines: Vec::new(),
            extensions: Vec::new(),
            policies: Vec::new(),
            partitions: Vec::new(),
            privileges: Vec::new(),
            tablespaces: Vec::new(),
            extended_statistics: Vec::new(),
            catalog_objects: Vec::new(),
            dialect_attributes: Vec::new(),
            sources: Vec::new(),
        };
        let encoded = serde_json::to_string(&snapshot).unwrap();
        let decoded: MetadataSnapshot = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, snapshot);

        let catalog = InMemoryMetadataCatalog::from_snapshot(snapshot);
        let rel = MetadataProvider::relation(
            &catalog,
            &ObjectName::full(Some("app"), Some("public"), "orders"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(rel.primary_key(), vec!["id".to_string()]);
        let def = MetadataProvider::table_def(
            &catalog,
            &ObjectName::full(Some("app"), Some("public"), "orders"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(def.name, TableName::qualified("public", "orders"));
        assert_eq!(def.primary_key, vec!["id".to_string()]);
        let stats = MetaProvider::stats(
            &catalog,
            &TableName::qualified("public", "orders"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(stats.rows, 42);

        let mut catalog = catalog;
        assert!(catalog.update_statistics(
            &ObjectName::full(Some("app"), Some("public"), "orders"),
            RelationStatistics {
                row_count: Some(100),
                ..Default::default()
            },
        ));
        assert_eq!(
            catalog
                .statistics(&ObjectName::full(Some("app"), Some("public"), "orders"))
                .unwrap()
                .unwrap()
                .row_count,
            Some(100)
        );
    }
}
