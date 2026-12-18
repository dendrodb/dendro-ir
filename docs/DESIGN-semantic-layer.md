# 设计：Semantic Layer —— 实体、聚合、视图、扩展字段与记录版本化

> 状态：关键设计草案（2026-12-17）
>
> 范围：`dendro_ir::semantic` 的语义层契约、语义声明的文本权威源、Aggregate
> （root 由 `Aggregate.root` 指向 Entity，不单设 AggregateRoot 对象）、
> RecordVersioning（`latest | pinned | inherit`）、实体视图 / BO View、扩展字段规范、
> 绑定边界与生效规则。
>
> 非范围：具体 Rust 类型字段命名（除契约边界外保持可调整）、物理 catalog
> introspection 查询（继续归 `dendro_ir::meta`）、SQL/OQL 语法、执行器实现、
> 数据迁移工具实现、数据库 meta schema 的物理表结构。
>
> 与现有文档的关系：物理元数据契约继续以 `spec/metadata.allium` 与
> `docs/DESIGN-*` 为准；语义层不改变 `MetadataSnapshot` / `MetadataProvider` /
> `RelationKind` 的物理含义。

## 0. 结论摘要

1. **语义关系由文本声明定义，不由 Rust struct 定义。** `AggregateDef`、`EntityDef`、
   `AggregateMember` 等 Rust 类型只是声明经解析、链接、校验后得到的编译表示。
   聚合根、成员归属、join、版本继承、扩展点、字段权限、视图投影必须以文本声明为准；
   不能从物理外键、表名、列名或 Rust 类型布局自动推导，也不能把 Rust 类型当外部契约。
2. **语义层是独立于物理 catalog 的 IR 层。** 物理层回答“数据库实际存在什么”；语义层
   回答“业务模型暴露什么、如何绑定到物理层”。不增加 `RelationKind::Entity`，不把实体
   写入 `MetadataSnapshot.relations`。
3. **Entity、Aggregate 是不同概念；root 是 Aggregate 内的角色，不是独立对象：**
   - Entity：概念表，拥有稳定身份、字段、键、语义类型和版本化策略；
   - Aggregate：通过 `root: entity:<id>` 指定唯一根 Entity，并显式声明 owned 成员
     （child / extension / detail）及其 join、基数、集合名；
   - root：只是 `Aggregate.root` 指向的 Entity 角色（聚合实例的入口/版本锚点），
     不设独立 `AggregateRoot` 身份、`kind` 或元数据对象；owned 成员默认且只能
     `inherit` root 的版本。
4. **RecordVersioning 是三态能力**：`latest`、`pinned`、`inherit`。
   - 独立 Entity / root Entity：`latest`（默认，指当前 scope 的活动 catalog snapshot）
     或 `pinned`；root 不能 `inherit`。
   - owned 成员：必须 `inherit`；一个聚合实例只有一份版本，挂在 root/聚合实例上。
   - 物理承载不在契约中写死，由 Binding / Provider 决定；默认加载语义元数据不执行任何
     物理 DDL。
5. **扩展字段规范采用“受控开放 + 强追加 + 显式绑定”**：
   - 目标必须声明对应 `extensible` 能力；
   - 扩展只能追加字段、视图字段或聚合成员，不能修改/删除 base 字段、键、root 或既有
     成员；
   - 字段有稳定身份、命名空间、类型、空值/默认/计算/写能力、字段级策略和索引 hint；
   - 同名字段冲突硬错误，不做静默覆盖；
   - 扩展字段的具体存储方式不进入核心枚举，由 Binding/Provider 的通用 IR 关系计划表达；
     编译/加载扩展不自动执行 DDL。
6. **文本表达式一律落到 `dendro-ir` IR，不使用 raw SQL。** 绑定计划、派生表达式、
   默认值、行/字段条件最终都是 IR（或引用 IR 值）；SQL/OQL 解析仍归 `dendro-parse`。
7. **活跃快照、记录快照与当前授权正交。** 旧快照只解释数据当时的结构与语义，永远不能
   绕过当前快照的字段/行权限；`pinned` 引用的快照不可被回收。

## 1. 分层与身份边界

```text
Semantic 文本声明（权威输入）
  Entity / Aggregate / View / Extension / Binding / Policy / Type
        │  parse / link / validate / compile（未来：dendro-parse 或独立 loader）
        ▼
SemanticCatalogSnapshot（编译后的语义 IR，不可变、内容寻址）
  ├── 解析语义名 / 视图展开 / 字段权限 / 版本策略
  ├── FieldBinding → 关系计划与 IR 表达式
  └── 扩展来源 / provenance / snapshot id
        │  bind + rewrite
        ▼
PhysicalCatalog (MetadataSnapshot) + RewriteContext + Observability
        │  dialect lower + emit
        ▼
方言 SQL / OQL 执行（不产生隐式 DDL）
```

### 1.1 两套目录，两个身份空间

| 层 | 对象 | 身份 | 来源 |
|---|---|---|---|
| Physical | schema / relation / column / index / constraint / trigger / stats | `ObjectName`、物理关系/列/索引标识 | 数据库 introspection（`dendro_ir::meta`） |
| Semantic | Entity / Aggregate / View / Extension / Type / Policy / Binding | 语义稳定 ID（`entity:...`、`aggregate:...`、`view:...`、`extension:...#...`） | 文本声明 + 编译快照 |

- `MetadataProvider` 与 `MetadataSnapshot` 只表示物理对象；语义目录通过独立的
  `SemanticProvider` / `SemanticCatalog` 提供。
- Binder 解析名字时显式区分 `ResolvedSource::Entity` / `ResolvedSource::View` /
  `ResolvedSource::Physical`；同名实体与物理表不是同一个身份，不能静默互相覆盖。
- 语义层的绑定可以引用物理 relation/column，但物理层不反推语义关系。
  **数据库 FK、唯一约束、列名、表名都只是绑定/校验输入，不能自动成为聚合成员关系、
  扩展字段或字段权限。**

### 1.2 语义层职责边界

- 与物理 introspection 解耦：物理 schema 变化不一定改变语义定义；语义定义变化也
  不要求物理 DDL。
- 与查询前端解耦：语义文本声明定义“是什么、关系是什么、如何约束”；SQL/OQL 的解析、
  名称绑定、计划展开和最终 emit 仍由 `dendro-parse` 及其 IR 管线负责。
- 与 gateway 解耦：`dendro-gateway` 仍是 wire 协议层，不承载语义解析/绑定，也不因此
  增加 SQLite/DuckDB 支持。
- 语义目录不隐式执行 DDL、不创建视图/表/索引；需要物化或投影时由独立的部署/导出
  步骤显式完成。

## 2. 文本声明格式（权威源）

### 2.1 顶层 kind 及其职责

`kind` 是声明文件的路由标签，不代表它们都是同类“业务对象”。只有 Entity / Aggregate /
View 是查询和 API 可见的语义对象：

| kind | 角色 | 是什么 | 不是什么 |
|---|---|---|---|
| `Entity` | 语义对象 | 概念表的身份、字段、键、语义类型、扩展点、`versioning` | 不是物理表、不是 `MetadataSnapshot.relations` 元素 |
| `Aggregate` | 语义对象 / 关系容器 | 以 `root`（Entity 引用）为根的 owned 成员归属、parent/join、collection、cardinality；root 只是此对象内的角色 | 不设 `AggregateRoot` 独立对象/ID；不从物理 FK 推导 |
| `View` | 语义对象 | 对 Entity/Aggregate 的只读逻辑投影、collection 展开、视图自有只读字段、暴露与权限面（BO View） | 不是 SQL VIEW、不自动物化、不是存储 |
| `Extension` | 增量层声明 | 针对开启 `extensible` 的 Entity/View/Aggregate 做受控强追加：扩展字段、视图字段/暴露、owned 成员；带稳定扩展 ID/version/namespace | 不是独立查询实体（扩展字段归属目标对象稳定 ID）；不修改 base，不执行 DDL |
| `Type` | 类型词汇 | 可复用的逻辑类型定义（struct/composite/enum/标量别名等） | 不是表、不是物理列类型，不产生数据库类型 DDL |
| `Binding` | 实现契约 | 将语义字段/对象映射到物理 relation/column、IR 关系计划、读写表达式，按 scope/dialect/deployment 选择 | 不是语义身份/业务关系，不决定聚合或字段语义，不执行 DDL |
| `Policy` | 安全契约 | 带稳定 ID 的 action / field / row 访问策略，条件为 IR 表达式 | 不是物理 RLS/GRANT DDL，不能绕过当前快照策略 |

- 查询层只解析 Entity / View（以及其字段）；Aggregate 是约束/展开/版本边界；Extension
  的字段在编译后归属目标 Entity/View 的字段集合；Type 为字段类型引用；Binding 是
  物理实现；Policy 在 bind/plan 阶段执行。
- 扩展字段不会成为一个独立“扩展表实体”供 SQL 直接查询；它由稳定字段 ID
  `extension:<id>#<field>` 暴露在目标对象上，具体物理计划归 Binding。
- `Binding` 是物理实现契约，可由单独的 provider/绑定文件产出，不必与语义业务声明同批
  编辑；但激活快照前必须为该 scope 下每个需要取值的字段解析成功。`Policy` 也可以由
  独立的策略来源提供，但仍作为不可变快照的一部分生效。

### 2.2 文件与文档约定

- 文件编码 UTF-8；支持 YAML 1.2 与 JSON。一个 YAML 文件可用 `---` 包含多个文档；
  JSON 文件包含单个文档或顶层声明数组（由 loader 规定，默认单个文档）。
- 每份声明必须有：

  ```yaml
  apiVersion: dendro.semantic/v1
  kind: Entity | Aggregate | View | Extension | Binding | Policy | Type
  id: <stable-id>
  ```

- **严格模式**：未知顶层或嵌套字段在对应 `apiVersion` 下是错误，不忽略；枚举/状态值
  未知是错误。未来添加字段必须提升 `apiVersion` 或进入 namespaced `annotations`。
- 声明文件内容修改不直接写数据库；同步/发布流程编译出不可变
  `SemanticCatalogSnapshot` 后才可激活。
- 声明之间不依赖文件顺序或扩展注册顺序；解析、链接、校验的集合结果必须确定。
  `provenance` 记录每个声明/字段的来源文件、来源层和内容摘要。

### 2.3 稳定 ID、引用与名称

- 语义对象 ID 形如 `<scope>.<name>`（小写标识符段，全局唯一；一经发布不得复用其
  语义）。类型化引用带 kind 前缀：

  ```text
  entity:sales.order
  aggregate:sales.order
  view:sales.order.form
  extension:acme.esg
  type:common.Money
  policy:finance.read_credit_limit
  binding:prod.pg.sales.order
  ```

- 字段的全局身份：
  - base 字段：`entity:<entity-id>#<field-id>`
  - 扩展字段：`extension:<extension-id>#<field-id>`
  - 视图字段：`view:<view-id>#<field-id>`
- `field-id` 在所属 Entity/Extension/View 内稳定、不可变；`name` 是暴露名称，可省略
  （默认等于 `field-id`）。重命名改变 `name` 或视图 `as`，不改变 `id`；
  旧名称通过 `aliases` 保留并在新名称生效时校验唯一性。删除后不得复用字段 ID。
- 文本中可以引用完整字段 ID（推荐用于跨对象、扩展和视图），或在同一对象内用裸
  `field-id`。无法消歧的短名必须报歧义错误，不允许猜。
- `id` 与 `name` 均需满足声明格式约束；显示标签放 `label` / `description`，不参与
  身份。

### 2.4 逻辑类型与表达式

- 语义层使用**逻辑类型**，与物理 `SqlType` 分离：
  - 内置逻辑标量：`boolean`、`integer`、`decimal(p,s)`、`string(max?)`、`text`、
    `uuid`、`date`、`time`、`timestamp`、`binary`、`json` 等；
  - `enum(a,b,...)` 或 `ref` 到 `Type` 声明；
  - 复合类型：`ref` 到一个 `form: struct` 的 `Type`（如 `Money`、`Address`），拥有
    稳定子字段 ID；逻辑上一个字段，物理展开由 Binding 负责；字段类型必须是内置
    逻辑类型、已声明 Type 或 `type:<id>`，Type 成员引用需解析且无环；复合字段支持
    Binding JSON 列/`column + jsonPath`、多列物理展开（`members` 递归映射每个子成员
    到独立物理列/JSON 路径/join），以及嵌套 struct 成员（`member` 可嵌套表达式或
    点分成员路径，lowering 沿 `ResolvedCompositeMember` 树解析到叶子物理源并合并
    JSON 路径，一次提取）；叶子成员必须为纯物理列/JSON/join 或显式失败关闭；
  - 关联/引用类型必须显式声明，不把物理外键当作类型语义。
- `kind: Type` 的声明示例：

  ```yaml
  apiVersion: dendro.semantic/v1
  kind: Type
  id: common.Money
  form: struct
  fields:
    - { id: amount, type: decimal(18,2), nullable: false }
    - { id: currency, type: string(3), nullable: false }
  ```

- **表达式字段**（`derived`、`default`、条件、binding 表达式）必须是
  `dendro-ir` 表达式/计划的结构化文本或 canonical IR 形式，或由 `dendro-parse`
  在编译期解析为 IR 的表达式源文本；**不允许解释为 raw SQL 字符串，也不得在最终
  SQL 中原样回放输入文本**。当前 v1 支持结构化对象 `{op, ...}`：`literal`、`field`、
  `add/sub/mul/div/mod`、`concat`、`eq/ne/lt/le/gt/ge`、`and/or/not`、
  `upper/lower/abs/coalesce/cast`、`count/input collection`（仅 view 字段）以及
  Binding 写计划 `BindingWritePlan { steps: [{ op: insert|update|delete|upsert|merge, relation?, keys, conflict_keys?, assignments? }] }`（兼容单步简写 `{op: update, relation, keys}`）；编译期做严格 key/arity schema、
  作用域字段引用、粗粒度类型与派生/Binding 环校验。编译快照保存表达式值和解析出的
  字段类型，lowering 将标量表达式展开为 `dendro-ir` 标准 op；方言差异由 emitter 处理。
- 表达式引用的字段必须已解析且类型兼容；类型转换必须显式写在 IR 表达式中，不做隐式
  语义猜测。方言专有函数/属性必须带命名空间（如 `pg.*`），且需要 capability 校验。

## 3. Entity（概念实体）

Entity 是概念表的稳定身份和字段契约，**不内嵌物理表名**。字段值来自哪里由 Binding
决定；同一个 Entity 可以有按 scope/dialect/deployment 选择的不同 Binding。

```yaml
apiVersion: dendro.semantic/v1
kind: Entity
id: sales.order
label: Sales Order
versioning: latest       # latest | pinned | inherit
extensible:
  fields: true                  # 允许 Extension 追加字段
  fieldPolicies: false          # 允许扩展声明自己字段的策略（见 §7.6）
  indexHints: true              # 允许扩展声明逻辑索引 hint
keys:
  - fields: [id]
    primary: true
fields:
  - id: id
    type: uuid
    nullable: false
    writable: false             # 由持久化/生成器提供
  - id: order_no
    type: string(32)
    nullable: false
    writable: true
    unique: true
  - id: subtotal
    type: decimal(18,2)
    nullable: false
    writable: true
  - id: tax
    type: decimal(18,2)
    nullable: false
    writable: true
  - id: total_with_tax
    type: decimal(18,2)
    nullable: false
    writable: false
    derived:
      op: add
      args:
        - { op: field, ref: "entity:sales.order#subtotal" }
        - { op: field, ref: "entity:sales.order#tax" }
  - id: state
    type: enum(draft, confirmed, done, cancelled)
    nullable: false
    default: { op: literal, value: draft }
    writable: true
```

### 3.1 字段属性规范

| 属性 | 含义与约束 |
|---|---|
| `id` | 必填；Entity 内稳定、不可复用 |
| `name` / `aliases` | 暴露名及旧名；同 Entity 内不得冲突 |
| `type` | 必填逻辑类型或 `Type` 引用 |
| `nullable` | 默认 `true`；`false` 表示非空约束 |
| `key` / `keys` | 由 Entity 级 `keys` 声明；扩展不能修改键 |
| `default` | 缺失写入/解析时的 IR 值表达式；不得是 raw SQL |
| `derived` | 只读计算表达式；与持久化声明互斥；出现在查询/视图中按当前快照求值 |
| `writable` | 默认 `false`；只有可写字段可出现在写计划/扩展写入 |
| `sensitive` | 默认 `false`；敏感字段受更严格的当前字段策略约束 |
| `binding` | 可选引用 `binding:<id>`；最终快照必须为每个需要取值的字段解析出恰好一个有效绑定，或由 `derived` 提供值 |
| `unique` | 逻辑唯一性声明；不等于数据库已验证唯一约束，详见 §8 |
| `annotations` | 仅 namespaced 扩展属性（如 `acme.esg.*`），不参与身份和基本语义 |

### 3.2 Entity 版本化声明

- `versioning: latest`（默认）：按当前活动快照解释记录，不要求记录携带版本。
- `versioning: pinned`：Entity 作为独立记录或 root Entity 时，逻辑记录绑定写入时的
  `snapshotId`，之后按该不可变快照解释，或通过显式适配读取当前快照。
- `versioning: inherit`：仅在 Entity 是且只能是一个 Aggregate 的 owned 成员时有效；
  独立解析该 Entity 必须失败除非带有聚合上下文。
- 作为 Aggregate root 的 Entity 不能声明 `inherit`。`inherit` 实体不能同时是任何聚合
  的 root，也不能被第二个聚合 owned（见 §5）。
- 从 `latest` 切换为 `pinned` 或反之，不是追溯性开关：历史记录没有
  版本标记时必须有显式 legacy baseline / 迁移计划，否则激活失败。

### 3.3 Entity 扩展点声明

`extensible` 是受控开放世界的能力集，默认全为 `false`：

- `fields`：允许 Extension 向本 Entity 追加字段；
- `fieldPolicies`：允许 Extension 为自己新增的字段声明策略（默认由核心/当前策略治理）；
- `indexHints`：允许 Extension 声明逻辑索引 hint（非强制物理索引）。

认证/治理层可以拒绝为目标 Entity 打开某能力；扩展尝试使用未声明能力必须报错。

## 4. Aggregate（聚合）与 root 角色

**Aggregate root 不是独立概念/对象**：`Aggregate.root` 字段指向一个 Entity，该 Entity
在聚合内承担 root 角色（聚合入口、owned 成员挂载点、版本锚点）。不创建
`AggregateRoot` 种类、稳定 ID 或独立 Rust 对象；聚合行为均从 `Aggregate` 及其 `root`
引用推导。

**聚合关系必须由文本显式声明。** 物理 FK 可用于验证 join 字段是否存在于物理绑定，
但不能自动生成 `Aggregate`、成员角色、collection、级联归属或版本继承。

```yaml
apiVersion: dendro.semantic/v1
kind: Aggregate
id: sales.order
label: Sales Order Aggregate
root: entity:sales.order
extensible:
  members: true
members:
  - entity: entity:sales.order_line
    role: child
    parent: entity:sales.order
    ownership: owned
    collection: lines
    cardinality: many
    versioning: inherit
    join:
      member_fields: [entity:sales.order_line#order_id]
      parent_fields: [entity:sales.order#id]
  - entity: entity:sales.order_loyalty
    role: extension
    parent: entity:sales.order
    ownership: owned
    collection: loyalty
    cardinality: one
    versioning: inherit
    join:
      member_fields: [entity:sales.order_loyalty#order_id]
      parent_fields: [entity:sales.order#id]
```

对应 owned 成员 Entity 的声明必须包含 `versioning: inherit`：

```yaml
apiVersion: dendro.semantic/v1
kind: Entity
id: sales.order_line
versioning: inherit
keys:
  - fields: [id]
    primary: true
fields:
  - { id: id, type: uuid, nullable: false, writable: false }
  - { id: order_id, type: uuid, nullable: false, writable: true }
  - { id: line_no, type: integer, nullable: false, writable: true }
  - { id: qty, type: integer, nullable: false, writable: true }
```

### 4.1 成员与关系规则

- 一个 Aggregate 有且只有一个 `root`，root 必须是已声明 Entity；
- 成员仅支持 `ownership: owned`；owned 成员只能是 child / extension / detail 等聚合
  所有物；
- `parent` 必须是 root 或同聚合的 owned 成员；成员关系构成有向无环图；
- `join` 必须显式列出成员侧字段和父侧字段；字段引用必须存在于对应 Entity，类型可
  比较，方向符合成员→父；不能使用裸 SQL 或按列名猜测；
- `collection` 名称在聚合内唯一，用于视图/API 展开；
- 每个 owned 成员 Entity 只能属于一个 Aggregate；非 owned 的跨聚合引用不属于
  Aggregate，必须通过独立的关联声明，**不得声明 `inherit`**；
- `cardinality: one | many` 是声明语义；物理唯一索引/约束是否存在由元数据验证，不能
  用物理索引替代声明；
- 删除/级联、事务边界、draft、API 展开等属于 Aggregate 运行时策略，后续章节可扩展；
  但版本语义以本节和 §5 为准。

### 4.2 聚合版本锚点

- root Entity 的 `versioning` 决定聚合实例的版本策略（`latest` 或
  `pinned`；不允许 `inherit`）；
- 所有 owned 成员的 `versioning` 必须为 `inherit`，其锚点**统一是 Aggregate.root
  指向的 root Entity**，不支持任意 parent 链式继承；
- 一个聚合实例只有一份版本决策：
  - `latest` 聚合：整个聚合按当前活动快照解释；
  - `pinned` 聚合：根实例记录的 `snapshotId` 是整个聚合的唯一版本；
- 成员物理行不要求各自持有独立版本标记。需要按成员直接查询时，由绑定/计划通过
  归属键定位根/聚合实例版本载体；找不到聚合上下文必须 fail-closed，不能假设成员有
  独立版本。

## 5. RecordVersioning 与数据解释

### 5.1 三态枚举

```rust
// 编译后的语义 IR 表示；权威行为由文本声明及本节规则定义
pub enum RecordVersioning {
    Latest,
    Pinned,
    Inherit,
}
```

| 文本值 | 编译 IR | 允许位置 | 记录版本来源 | 数据解释 |
|---|---|---|---|---|
| `latest` | `Latest` | 独立 Entity、root Entity | 无记录级版本标记 | 当前 scope 活动 `snapshotId`；变更需兼容或迁移 |
| `pinned` | `Pinned` | 独立 Entity、root Entity | 逻辑记录/聚合实例绑定写入时 `snapshotId` | 该 `snapshotId`（或显式 upcast 到当前快照） |
| `inherit` | `Inherit` | 仅 owned 成员 Entity 与 Aggregate member | 所属 Aggregate 实例的 root 版本 | 与 root 同一快照；无聚合上下文时拒绝独立解析 |

命名说明：文本契约统一使用 `latest | pinned | inherit`。`latest` 始终指**当前 scope
的 active catalog snapshot**，不指某个 Entity/字段的“最新编辑版本”；`pinned` 指记录
绑定写入时的不可变 snapshot；`inherit` 固定继承所属聚合 root 实例的版本。

### 5.2 聚合实例的读写事务语义

- **新建聚合**：root 与所有 owned 成员在一个逻辑事务中创建，统一绑定当前活动
  `snapshotId`；如果 root 是 `pinned`，该 `snapshotId` 固化到聚合实例的
  版本载体。
- **读取聚合**：先从 root/聚合实例的版本载体解析版本；owned 成员通过 `inherit` 共享。
  `pinned` 读取默认按写入快照解释；只有显式 upcaster/读取模式才转换到当前
  快照。
- **修改聚合**：整个聚合的 root、owned 子实体、扩展成员在同一事务、同一解析版本下
  处理。对 `pinned` 的旧聚合，若要使用新元数据，必须执行显式的
  **aggregate upgrade**（整聚合转换/验证到目标快照）；不允许隐式把 root 升到新快照
  而成员仍停在旧快照。
- **删除策略**：`AggregateDef` 与 `AggregateMemberDef` 声明 `deletePolicy ∈ {cascade,
  restrict, softDelete}`；`cascade` 为默认（物理删除 root，成员按各自
  cascade/restrict 处理）；`restrict` 在存在 owned 成员行时以受控错误拒绝删除；
  `softDelete` 保留聚合记录并把配置的 `softDeleteField` 设为 `softDeleteValue`
  （默认 `true`），成员 `softDelete` 需聚合同为 `softDelete` 且声明各自标记字段。
  软删除标记写入仍受字段/行 write 策略约束；删除/软删除结果与 outbox 事件在单原子
  提交点生效并记录 `delete_mode`。
- **查询固定快照**：一次查询/事务在开始时解析并固定 `snapshotId`；快照激活切换只影响
  之后开始的事务。
- **版本载体**：根/聚合实例的逻辑版本标记由 Binding/Provider 决定物理承载（系统字段、
  旁路版本表、文档 envelope 等）；不要求修改所有既有业务表结构，也不把具体承载写进
  Entity 语义。IR 契约 `PinnedRecordVersion { object_id, record_key, snapshot_id,
  content_hash, pinned_at? }` 描述一条不可变 pin（`object_id` 为 `entity:<id>` 或
  `aggregate:<id>`，缺字段/错误 typed ref fail-closed）；`RecordVersionCarrier` trait
  （`pin_record`/`record_version`/`record_versions`/`unpin_record`）供引擎注入旁路
  载体。读取 pinned 对象经 `SemanticProvider::resolve_relation_at_snapshot`：历史
  快照提供结构/绑定，`PinnedResolution { object_id, snapshot_id,
  current_policies_only: true }` 与 `resolve_relation_with_policy_snapshot` 强制附加
  当前 active 快照策略；历史快照缺失必须 fail-closed。

- **写入契约**：`AggregateMutationKind { upsert, delete }`、
  `AggregateWriteRequest { aggregate_id, root_record_key, expected_revision?,
  idempotency_key?, kind, root, members }`、`AggregateWriteReceipt { aggregate_id,
  root_record_key, kind, snapshot_id, revision, previous_revision?, replayed,
  idempotency_key?, outbox_event_ids, request_digest }` 与 `OutboxEvent { id,
  aggregate_id, root_record_key, event_type, revision, snapshot_id, payload }`
  构成 aggregate 级原子写入/乐观并发/幂等/outbox 的 IR 契约：写入在单原子提交点
  前校验 owned member 边界、join 一致性、字段/行策略与必填约束；`expected_revision`
  与当前 revision 严格相等才允许更新/删除，新建默认 revision 1；相同 idempotency
  key+请求 digest 重放返回原 receipt 且不重复产生业务效果/事件，不同 digest
  fail-closed；成功写入与 outbox event 同事务提交，失败不留部分状态。
  `RecordVersionCarrier` 的持久化由运行时注入的旁路实现提供（如文件 sidecar
  适配器），不改变 Entity/业务表结构。

- 事务固定快照：`TransactionSnapshotPin { snapshot_id, content_hash, epoch }` 由
  事务/会话开始时捕获并固定；事务内查询、写入、pinned 历史记录读取的当前策略覆层与
  scope 解析都绑定该 pin，不随后续 active snapshot 激活切换改变；多语义 Provider
  组合的事务 pin 固定每个层的快照。

- 持久化 DraftStore 契约：`DraftStoreStatus` 描述 `snapshot_id/store_revision/
  active_draft_count/terminal_draft_count/committed_aggregate_count`；
  `DraftStoreRecoveryPolicy { fail_on_snapshot_mismatch,
  discard_incompatible_drafts }` 决定打开快照不匹配的持久化状态时 fail-closed 或显式
  放弃旧快照的非终态 draft；`DraftStoreRecoveryReport` 记录恢复后的 revision/draft/
  committed 计数、清理的临时文件数、恢复的 stale lock 与放弃数。持久化状态绑定
  `store_revision` 支持乐观 CAS，draft 提交同时对聚合 committed revision 做 CAS。

### 5.2.1 BO View draft 与聚合实例事务边界

- `DraftStatus` 生命周期：`Open → Validated → Committed` 或 `Open/Validated → Discarded`；
  `Committed`/`Discarded` 为终态，只有 `Open` 可变更字段/成员，`Validated` 只可
  commit 或 discard，非法转换 fail-closed。
- `DraftTransactionBoundary { draft_id, aggregate_id, root_entity, root_record_key,
  snapshot_id, base_revision, member_entities, status }`：一份 draft 固定一个聚合
  实例（root 记录键）和写入时 snapshot；`member_entities` 是 root 与全部 owned 成员
  （含扩展追加成员，`aggregate_member_defs`/`draft_boundary_entities`）；同一实例同时
  只允许一个未终结 draft；写入跨越 aggregate/root 记录之外或成员 join 字段与 root
  父字段不一致时 fail-closed。`Validated` draft commit 原子替换整个聚合实例
  （root + owned members）并递增 revision，discard 不改变 committed 状态。
- 权限/行策略闭合：draft 字段写入先检查 `writable`/非 derived 与 write 字段策略
  （deny 优先、sensitive 需显式 allow），再以候选行评估 write 行策略条件；验证/提交
  时对全部 dirty 字段与最终行重新执行策略。BO View 读（draft overlay 或 committed）
  以 read 字段策略检查所选字段（敏感/拒绝 fail-closed）并以 read 行策略过滤行；
  行不可见返回空，字段不可见失败关闭。

### 5.3 激活与兼容性

- `latest` 实体/聚合的快照激活必须通过兼容性检查：
  - 兼容变更示例：追加带默认值/可空/可计算字段、追加不冲突的视图字段、扩大可空性等；
  - 破坏性变更示例：删除字段、改变类型语义、改变绑定的键语义、更改计算语义、扩大
    必填性、删除/替换既有字段、改变 root/成员 join：必须伴随显式迁移或拒绝激活。
- `pinned` 数据可在新快照下继续按旧快照解释；需要支持历史快照保留和显式
  upcast 链。旧快照只提供结构/值语义，**当前安全策略始终覆盖历史读取**。
- 回落/关闭版本化能力前必须完成数据迁移或显式归档；不能直接丢弃仍被引用的快照。

## 6. View（实体视图 / BO View）

View 是语义层的只读投影/暴露面，独立于数据库 SQL VIEW。它不拥有物理对象，默认不生成
DDL。

```yaml
apiVersion: dendro.semantic/v1
kind: View
id: sales.order.form
label: Sales Order Form
target: aggregate:sales.order
select:
  - "*"                                  # 目标 root/聚合可见字段
  - "lines.*"                            # owned collection 展开
  - field: "extension:acme.esg#eco_level"
    as: eco_level
exclude:
  - "entity:sales.order#notes"
fields:
  - id: line_count
    type: integer
    nullable: false
    derived:
      op: count
      input: { op: collection, ref: "lines" }
persistence: inline                        # inline（默认）| runtime-cte
extensible:
  fields: false
```

### 6.1 视图语义

- `target` 必须是一个 Entity 或 Aggregate 引用；不是物理 relation。
- `select`：
  - `"*"` 展开目标（root/entity）当前快照中可见字段，包括匹配的扩展字段（受当前字段
    策略和扩展可见性约束）；
  - `"<collection>.*"` 展开 owned 成员字段；`<collection>.<field>` 选择单个字段；
  - 显式字段 ref 只暴露指定字段；引用不存在的字段（例如未安装的扩展字段）在编译
    快照时报错；
  - `as` 只改变视图输出名，不改变字段稳定 ID；
  - 字段名冲突在展开后必须报错（需显式 `as` 或 `exclude` 解决）。
- `exclude` 在 `select` 展开后移除字段；不能移除视图显式自有字段的必需部分。
- `fields` 是视图自有字段，必须是 `derived` 且只读；表达式只能引用目标/已选字段及
  允许的 IR 表达式；视图自有字段没有存储绑定。
- View 自有字段的 collection aggregate（`count`/`sum`/`avg`/`min`/`max`/
  `count_distinct`，其中 `sum`/`avg`/`min`/`max` 可选 `distinct: true`）在快照解析时
  绑定目标 aggregate member：
  resolver 通过 member entity 的 dialect binding 解析物理 relation 与 join 侧物理列，
  并将 `ResolvedSemanticCollection { name, member_entity, binding_id, physical_relation,
  member_columns, parent_fields, parent_columns, hops, columns }` 写入
  `ResolvedSemanticRelation.collections`；支持嵌套 parent member：
  `ResolvedCollectionHop { collection, member_entity, binding_id, physical_relation,
  member_columns, parent_fields, parent_columns }` 按 root→member 顺序记录完整多跳
  路径（hop0 parent 为 root，后续 hop parent 为前一 member entity），parent 字段必须
  属于对应 parent entity（缺失 member binding、join 字段 expr/json/不可解析、非成员
  parent 或环均 fail-closed）。lowering 将 `count(input: collection(ref))` 展开为
  `std.collection_count` 标准 op（单跳保持旧 relation/alias/member 属性；多跳携带
  root→member hop 关系/别名/成员列/父子列属性），emitter 按目标方言生成多跳
  `JOIN` 链 correlated `(SELECT COUNT(*) FROM hop0 JOIN hop1 ... WHERE root keys)`；
  表达式校验仍禁止在其他作用域使用 collection。`sum`/`avg`/`min`/`max`/
  `count_distinct` 要求 `field` 为成员实体（或其 Extension）的标量字段（`sum`/`avg`
  仅数值、`min`/`max` 数值/文本、`count_distinct` 排除 collection）并 lower 为
  `std.collection_aggregate`（function/field/distinct + hop 属性），emitter 发射
  correlated 聚合子查询；多对多根字段投影由 `semantic.dedup` 触发 DISTINCT 去重，
  大结果集（分页或 rows>=1000 统计）下 `std.collection_count`/`std.collection_aggregate`
  可优化为 `std.derived_aggregate` + `LEFT JOIN (SELECT ... GROUP BY ...)` 分组
  派生表（`cost.aggregate_pushdown.*` provenance），不满足条件时保留 correlated 形式。
- View collection 字段展开/交叉集合：`ResolvedSemanticCollection` 记录
  `parent_columns`（root/final 物理 join 列，与 `member_columns` 对齐）、`hops`
  （root→member 多跳路径）及 `columns`
  （`ResolvedSemanticCollectionColumn { field_id, logical_name, physical_column,
  type_name, nullable, sensitive, writable, extension_id }`）；
  `select: ["<collection>.*"]` / `["<collection>.<field>"]` 在目标为 aggregate 时展开为
  view 的 `ResolvedSemanticColumn`（`kind: Collection`、`join_chain` 记录多跳
  `ResolvedColumnJoin { join_id: "collection:<hop-name>", parent: previous join id,
  relation, kind: left, on: parent_columns = member_columns }`，`join` 指向 final
  hop）；`as` 在 `collection.*` 上作为 `<alias>_<field>` 前缀、在单字段选择上作为
  输出名；`exclude: ["<collection>.<field>"]` 或 `<collection>.*` 移除展开字段；
  展开后逻辑名与已有 root/view/其他 collection 输出名冲突时直接失败关闭（需 `as`
  或 `exclude` 解决）；多个 collection 同时选择时生成确定性 `LEFT JOIN` 链，支持
  嵌套 aggregate member 多跳链，lowering 复用通用 join 插入，形成交叉集合查询行展开，
  `count` 可同时引用多个 collection 生成多个 correlated 聚合。
- View 的版本语义解析自 target：
  - target 为 `latest` Entity：按当前活动快照；
  - target 为 `pinned` Entity 或 pinned 聚合：默认按记录/聚合实例快照；
  - 基于 `inherit` 成员建视图必须把聚合上下文加入解析；缺少聚合上下文 fail-closed。
- `persistence: runtime-cte` 仅指示查询展开策略；`inline` 为默认。**`materialized` /
  物理 VIEW / 物化表不是加载 View 的副作用**；如需要，由独立部署投影器生成并记录
  provenance，不能反过来改变语义 View 身份。
- View 的扩展点（`extensible.fields`）默认关闭；开启后 Extension 只能追加视图字段或
  显式暴露可解析字段，不能修改既有选择/排除/自有字段（详见 §7.8）。

## 7. 扩展字段规范（Extension）

### 7.1 扩展的定位与硬约束

扩展是对既有语义对象的**声明式增量**，不是对物理表结构的修改：

1. **受控开放**：目标必须显式开启对应 `extensible` 能力；
2. **强追加**：只能新增元素；不能替换、删除或修改 base 字段、键、root、已有成员、
   既有视图字段或 base 策略；
3. **无隐式 DDL**：编译/加载/激活扩展不产生 `ALTER TABLE`、`CREATE VIEW`、`CREATE
   INDEX` 等物理变更；需要物理落地时由独立部署/投影步骤显式完成；
4. **无 raw SQL**：扩展表达式、默认值、绑定计划全部使用 IR 表示；
5. **确定性与冲突失败**：不按加载顺序覆盖；同名字段、同 ID 扩展、同集合名等冲突
   直接报错；
6. **当前安全策略优先**：扩展不能扩大目标已有权限；历史快照不能绕过当前策略。

### 7.2 扩展声明格式

```yaml
apiVersion: dendro.semantic/v1
kind: Extension
id: acme.esg
version: "1.0.0"
namespace: acme
owner: "ACME Industry Team"
target: entity:sales.order
fields:
  - id: eco_level
    name: eco_level
    type: string(1)
    nullable: true
    default: { op: literal, value: "B" }
    writable: true
    sensitive: false
    binding: binding:acme.esg.sales_order_eco_level
    indexHints:
      - id: ix_sales_order_eco_level
        fields: [entity:sales.order#eco_level]
        unique: false
```

- `id`：扩展全局稳定 ID，建议带提供方命名空间（如 `acme.esg`）；同一快照内唯一，
  不得复用为不同语义；
- `version`：扩展版本字符串，仅作发布/审计/兼容识别；运行语义以快照内容与稳定 ID
  为准；
- `namespace` / `owner`：治理和 provenance 信息；不自动授予权限；
- `target`：必须是已存在的 Entity / View / Aggregate；跨目标扩展应拆分为多份声明；
- 扩展字段的全局身份是 `extension:<extension-id>#<field-id>`，不因 `name` 或显示
  label 改变而改变。
- 生命周期与 tombstone：Extension 与扩展字段支持 `lifecycle: active|deprecated|
  tombstoned`；deprecated 保留解析与绑定，`ResolvedSemanticColumn.deprecated=true`；
  tombstoned 字段从编译后活动 `fields` 移除并保留 `ExtensionFieldLifecycle
  { field_id, lifecycle, replaced_by?, reason? }` provenance；扩展级 tombstoned 清空
  活动 fields/expose/members/fieldGroups 并跳过内嵌 policies，历史 pinned 快照继续按
  当时快照解释旧数据；兼容性将 deprecated 记为 compatible、tombstoned 记为 breaking
  并要求显式迁移，tombstoned 扩展不可直接 reactivate；
- 字段组：`fieldGroups: [{ id, fields[] }]` 是扩展字段的逻辑分组（非物理对象），
  组 id 唯一、成员非空且只引用活动/已弃用字段，每个字段最多属于一个组；解析结果通过
  `ResolvedSemanticRelation.field_groups: Vec<ResolvedFieldGroup { extension_id, id,
  fields, binding_id?, column?, json_path?, join? }>` 暴露给 provider/lowering。
  组级物理映射位于 Binding `fieldGroups`（`BindingFieldGroupDef { extension_id,
  group_id, column?, json_path?, join?, fields }`）：共享物理列/JSON path 模式（组
  `column` + 可选基路径 `json_path`，成员相对 JSON path 经 IR `combine_json_paths`
  规范化为完整路径），或扩展表列模式（无组 `column`、要求 `join`，成员各自映射
  joined relation 直接物理列）。编译期将成员展开为与 per-field 等价的
  `BindingFieldDef` 并保留 `ResolvedSemanticColumn.field_group_id/
  field_group_extension_id` provenance；字段同时被 per-field 与组映射、组重复映射、
  未知扩展/组/成员、漏成员、模式混用或非法 JSON path 均 fail-closed。

### 7.3 扩展字段属性规范

除具备 §3.1 base 字段的语义属性外，扩展字段还必须满足：

| 属性 | 规则 |
|---|---|
| `id` | 扩展内稳定唯一；不得复用旧字段 ID 表达不同语义 |
| `name` | 可选暴露名，默认 `id`；与目标 Entity 当前字段名冲突必须报错 |
| `type` | 必填逻辑类型/`Type` 引用；必须经类型检查 |
| `nullable` | 追加到已有数据的 latest 目标时，默认必须可空或提供 `default`/`derived`，否则激活失败 |
| `default` | 可选 IR 值表达式；用于缺失写入/缺失存储值时的语义；不接受 raw SQL |
| `derived` | 只读计算表达式；不得同时要求可写或物理绑定写计划 |
| `writable` | 默认 `false`；为 `true` 时必须存在可解析写绑定（或由 provider 提供写计划） |
| `binding` | 引用 `binding:<id>` 或由 target/provider 解析；最终快照必须为每个非 `derived` 字段解析出恰好一个有效值绑定 |
| `sensitive` | 默认 `false`；`true` 时无显式字段授权则读脱敏/拒绝、写拒绝（按当前策略） |
| `indexHints` | 仅逻辑访问路径 hint；`unique: true` 也不是物理强制约束，不能作为正确性改写依据 |
| `annotations` | 必须 namespaced（如 `acme.esg.*`），只影响可观测/展示/治理，不改变核心身份 |

**值来源唯一性**：一个扩展字段要么由 `derived` 给出，要么由恰好一个绑定给出值；
两者同时存在或同时缺失（且非只读派生）均报错。

### 7.4 扩展字段与物理存储（无固定 storage 枚举）

不把 JSONB / sidecar / 扩展表等存储形态写入核心 `FieldStorage` 枚举。扩展字段值由
`Binding` / Provider 通过通用关系计划与 IR 表达式提供：

- 扩展字段可以映射到既有物理列、既有 JSON 路径、扩展表 join、计算表达式或 provider
  实现的任意计划；
- 具体存储方式属于 deployment/scope 的绑定选择，不是 Entity 的身份或扩展语义；
- 扩展声明可以引用 `binding:<id>`，也可以提供厂商定义的默认绑定策略，但激活前必须
  解析并验证；
- 任何写映射都必须声明 key-preserving/可逆性；不可写字段尝试写入必须失败。

v1 Binding 形态（具体完整关系计划/写映射语法后续扩展；当前字段映射已实现，所有表达式
仍是结构化 IR，不是 raw SQL）：

```yaml
apiVersion: dendro.semantic/v1
kind: Binding
id: prod.pg.sales_order
target: entity:sales.order
scope:
  dialect: pg
  deployment: prod
relation: public.orders
joins:
  - id: esg
    relation: public.order_esg
    kind: left                 # left（默认）| inner
    on:
      - { left: id, right: order_id }
      - { left: tenant_id, right: tenant_id }
fields:
  id: id
  order_no: order_number
  # 组级映射成员由 fieldGroups 展开，不得在 fields 中重复映射
fieldGroups:
  - extension: acme.esg             # Extension ID
    group: extmap                   # Extension 声明的 fieldGroup ID
    column: extmap                  # 共享物理列（extmap JSON）
    jsonPath: esg                   # 可选组级基路径
    fields:
      eco_level: eco                # 相对路径 => esg.eco
      carbon_score: { jsonPath: metrics.carbon }  # => esg.metrics.carbon
  - extension: acme.esg
    group: esg_table
    join: esg                       # 扩展表列模式：无 column，要求 join
    fields:
      esg_order_id: order_id
      esg_note: { column: note }
write:
  # 可选；缺失时 binding 映射的可写字段激活失败（字段默认 writable=false）
  # 单步简写或完整 steps 计划；多表写按 steps 顺序执行
  steps:
    - op: upsert
      relation: public.orders          # 省略时默认 binding.relation
      keys: [id]
      conflict_keys: [id]              # 省略时默认 keys
      assignments: [order_no, eco_level]  # 可选写字段 allowlist
    - op: update
      relation: public.order_esg       # 必须是 binding.relation 或 joins.*.relation
      keys: [id]
      assignments: [eco_level]
```
- 写计划契约 `BindingWritePlan`/`BindingWriteStep`/`BindingWriteOp` 与结构化请求
  `BindingWriteRequest { target, binding_id?, key, values }` 是 IR 唯一写计划源：
  `insert` 不允许 keys/conflict；`update`/`delete`/`upsert`/`merge` 要求 keys；
  `delete` 不允许 assignments；`upsert`/`merge` 的 conflict_keys 必须非空且为 keys
  子集；`update`/`upsert`/`merge` 的 assignments 不能包含 key/conflict 字段。字段
  必须直接映射（不可为 expr/json/members）到该 step 的目标 relation；目标 relation
  必须是 binding base relation 或声明 join relation。`upsert` 与 `merge` 均 lower 到
  `std.upsert` 并保留原 op provenance；不支持形态显式 fail-closed。

- `target` 是实体引用；扩展字段通过目标实体的 Binding 覆盖（扩展字段的字段 ID/name
  也在 `fields` 中映射），不单独创建物理实体。
- `fields` 的值可为物理列名，或 `{ column: <列> }` / `{ expr: <结构化 IR 对象> }`
  / `{ column: <列>, jsonPath: <结构化 JSON 路径> }` / `{ join: <join-id>, column:
  <列>, jsonPath?: <路径> }`，复合 struct 字段还可使用递归
  `{ members: { <member-id>: <binding-field> | { members: ... } } }`：
  - `members` 仅允许用于声明为 `form: struct` 的逻辑类型，必须按 Type 成员完整覆盖
    （未知/缺失成员 fail-closed），与同层 `column/expr/jsonPath/join` 互斥；叶子成员
    可使用物理列/JSON 路径/join，嵌套 struct 成员可继续 `members` 或单列 JSON 绑定；
  - 解析结果在 `ResolvedSemanticColumn.members: ResolvedCompositeMember[]` 递归记录
    `field_id/type_name/nullable/physical_column/json_path/join`；JSON/direct 列绑定
    自动推导嵌套成员完整路径（如 `addr.geo.lat`）；多列展开的成员各自指向物理列，
    lowering 通过 `member` 链直接选择叶子列，无需猜测；
  - `jsonPath` 必须伴随物理列且不能与 `expr` 组合，编译为
    `ResolvedSemanticColumn.json_path` 并通过 `std.json_get` lowering（按目标方言发射
    JSON 提取）；JSON 路径 grammar 由 IR `parse_json_path` 统一解析为
    `JsonPathSegment::{Key, Index}`：支持标识符、`items.0` 旧式数组下标、`items[0]`、
    `meta["display name"]` / `meta['a.b']` 带引号 key（JSON 风格转义与 `\uXXXX`），
    可选 `$` 前缀；PG 数组路径按键/索引逐个转义，MySQL/SQLite/DuckDB JSONPath 对特殊
    key 使用 quoted member；非 `derived` 字段必须在每个有效 Binding 中恰有一个值来源。
- `joins` 是 Binding 内的可复用结构化物理关系计划：`id` 唯一、可选 `parent`
  （默认 null=base relation，否则引用同 Binding 的前序 join id，构成多跳链）、
  `relation` 只在此处引用物理 relation、`kind ∈ {left, inner}`（默认 left）、`on`
  为非空且不重复的 `{ left: parent-relation-column, right: joined-column }` 物理列
  等值对；`parent` 必须存在、不能自引用且无环（compile 校验 parent cycle/unknown
  parent）。join 字段要求 `column` 且不能与 `expr` 组合；解析结果记录在
  `ResolvedColumnJoin { join_id, parent, relation, kind, on }`。lowering 仅对查询
  实际引用的 join 计划懒展开，并沿 `parent` 递归补齐祖先 join，按确定性拓扑序
  （父先于子，同层按 join id）构造 joined `std.scan`、`std.compare`/`std.logic` ON
  条件与 `std.join(kind)`：parent 为 null 时 left 列以 base scan prefix 限定，
  parent 为某 join 时以该 parent join alias 限定；同一 join 多字段共享一次，生成
  alias 避开已有 qualifier；`std.join` 结果替换原 scan 使用以保持 SSA dominance，
  emitter 生成标准 JOIN 链。未使用的 join 不发射。
- Binding 是唯一允许出现 `relation`/物理列名/写计划的位置；Entity/Extension 文本
  不包含物理表名。
- 对已有表默认不要求新增物理列；若部署把某字段绑定到真实列/扩展表/索引，由部署
  绑定与迁移负责，并记录变更，不改变 Entity/Field 逻辑身份。
- 绑定表达式中的物理 relation/column 只作为 Binding 的输入；表示式必须是
  `dendro-ir` 结构化表达式（顶层带 `op`），不接受 raw SQL 字符串。

### 7.5 命名、冲突与版本生命周期

- 同一 Extension 内字段 ID 唯一；同一快照内 Extension ID 唯一。
- 扩展字段 `name` 与目标 Entity 已有字段/其他扩展暴露字段冲突 → 编译错误；可在 View
  中用 `as` 显式重命名，不能静默覆盖。
- 多个扩展之间无优先级合并；所有扩展作为集合按稳定 ID 处理，出现任何语义冲突直接
  拒绝快照，不依赖文件加载顺序。
- 字段 ID 语义终身稳定、不可复用；删除扩展字段必须通过新快照显式移除，并在历史
  快照/迁移中保留 tombstone；旧 `pinned` 记录仍引用旧快照时，新扩展不得复用
  其字段 ID。
- 扩展卸载等于生成没有该扩展的新快照，不是原地删除历史定义；对 latest 目标
  移除字段是破坏性变更，需要兼容性检查/迁移；对 pinned 数据至少保留旧快照可解析。

### 7.6 扩展字段权限

- 扩展不能放宽目标 Entity/View 的既有权限；目标实体/操作被拒时，扩展字段也不可见/
  不可写。
- 扩展新增字段默认继承目标对象在对应动作上的既有权限上限，但受当前快照的字段策略
  约束；`sensitive: true` 字段默认读脱敏/不可读、不可写，除非当前快照的字段策略显式
  授权。
- 仅当目标 `extensible.fieldPolicies: true` 时，扩展才可为自己新增的字段追加
  `Policy` 声明；扩展不得修改 base 字段或 base 策略。Extension 文本通过 `policies:`
  内嵌声明（`id` 全局唯一、`fields` 仅解析本扩展字段并规范化为
  `extension:<ext>#<field>`、`effect` 必须为 `deny`、`condition` 为结构化布尔 IR），
  编译后的 `PolicyDef.extension_id` 记录归属扩展作为 provenance；扩展策略只能是追加
  限制，不能放宽既有权限。
- 运行期授权始终使用当前有效策略；`pinned` 的旧策略只作审计，不能作为访问
  绕过。

### 7.7 扩展的索引与统计

- `indexHints` 是模型建议；默认不声明物理强制。物理索引是否存在、是否唯一，仍以
  `MetadataSnapshot` 和 Binding 链接为准。
- 只有物理已强制/已验证的索引才能用于 DISTINCT/JOIN 消除等正确性改写；逻辑
  `unique: true` hint 只可用于代价优化提示，不能改变结果正确性。`meta::ConstraintProvenance`
  分三档：`PhysicalEnforced`（introspect 来源、本地、enforced+validated、非 partial、
  仅列键）/ `Inherited`（父表/分区继承的约束）/ `Logical`（文件/语义声明、未验证、
  invalid/partial/表达式索引、未知）；`RewriteProvenanceGate` 仅允许
  `PhysicalEnforced`，`RelationMetadata::{constraint_provenance,index_provenance}` 与
  `TableDef::{rewrite_safe_unique_keys,has_rewrite_safe_unique_key}` 是统一门禁。
  `RelationMetadata::to_table_def` 将 rich 元数据按上述规则降级分类，旧序列化缺省为
  `Logical` 以 fail-closed。
- `resolve_index_hints(snapshot, dialect, MetadataSnapshot)` 与
  `resolve_index_hints_from_provider(snapshot, dialect, MetaProvider)` 将 hint 字段经
  binding 映射为物理列并匹配物理索引，返回 `IndexHintProvenance`（含匹配索引
  origin/definition/relation sources/valid/ready/provenance/`allows_rewrite` 等物理
  provenance）；类型与解析逻辑统一位于 `dendro_ir::semantic`/`semantic_index`，
  `MetaProvider::relation_metadata` 优先提供 rich `RelationMetadata`，缺失时回退
  compact `TableDef.indexes` 并按 `IndexDef.provenance` 分类；
  `physical_unique_enforced` 仅在 valid+ready 非 partial 物理唯一索引精确覆盖时
  成立，逻辑 unique 永不冒充强制约束。
- 查询 lowering/optimizer 消费 `IndexHintProvenance` 做代价索引选择：只考虑
  `allows_rewrite && valid && ready && !partial && expression_keys.is_empty()` 的
  候选索引，按查询谓词（AND 合取等值/范围/IN/BETWEEN）匹配键列前缀，以 `CostModel`
  （`TableStats` NDV/histogram 选择率、`index_scan_cost` vs `scan_cost`）选最低成本并
  记录确定性 `cost.index.*` provenance；MySQL/SQLite 分别下推 `USE INDEX`/
  `INDEXED BY`，PG/DuckDB 仅保留 IR annotation；逻辑/未验证/partial/表达式索引与
  OR 谓词不驱动选择或下推。
- 扩展字段统计/观测与 base 字段一样来自当前快照/观测 provider；模型声明与运行时事实
  必须可区分。
- Entity/View 运行时统计由 `ResolvedSemanticRelation::statistics(observability,
  threshold)`（或 `SemanticCatalogSnapshot::resolve_relation_statistics`) 从独立
  `ObservabilityProvider` 关系观测读取并返回 `ResolvedSemanticStatistics { snapshot_id,
  object_id, object_kind, logical_name, physical_relation, observability_epoch,
  estimated_rows, live_rows, stats_freshness, stale, usable, source }`；缺失观测
  `usable=false` 且 `source=None`；陈旧度优先使用 `RelationObservation.stats_freshness`，
  否则由 estimated/live rows + `RewriteContext.stats_staleness_threshold`（默认 0.25）
  计算；无 schema 物理绑定可匹配唯一 `schema.table` 观测（如 embed `main.orders`）。
- 最小代价感知改写 `decide_inner_join_swap(...)` 输出 `CostAwareRewriteDecision`：
  仅当两侧统计 `usable`、非 stale、同一 observability epoch 且均有行估计、右表估计
  严格更小时，将两个 scan 输入的内连接交换为更小关系在左；其他情况保持原顺序并记录
  确定性 reason（`statistics_stale`/`statistics_unavailable`/
  `observability_epoch_mismatch`/`rows_unavailable`/`equal_row_estimates`/
  `current_order_not_worse`）。

### 7.8 扩展 View（视图字段）

当 Extension 的 `target` 是 View 且该 View `extensible.fields: true`：

- 扩展可以追加**视图自有字段**（必须 `derived` 且只读），或 `expose` 目标中可解析
  的实体/扩展字段并指定 `as`；
- 不能修改 View 的 `target`、`select`、`exclude`、已有字段、持久化策略或 base 权限；
- 视图扩展字段不创建物理列，不引入存储绑定；若底层需要持久化字段，应另行对 Entity
  声明 Extension 并由 View 选择暴露；
- 视图扩展字段与已有输出名冲突必须报错（或由扩展显式 `as` 解决）。

示例：

```yaml
apiVersion: dendro.semantic/v1
kind: Extension
id: acme.esg.form
version: "1.0.0"
target: view:sales.order.form
fields:
  - id: eco_level_display
    name: eco_level_display
    type: string(1)
    nullable: true
    derived:
      op: field
      ref: "extension:acme.esg#eco_level"
```

### 7.9 扩展 Aggregate（聚合成员）

当 Extension 的 `target` 是 Aggregate 且该 Aggregate `extensible.members: true`：

- 只能追加新的 owned 成员实体（必须已在同一快照声明或由同一扩展包提供；
  不在其他聚合已 owned）；不能修改 root、已有成员、collection 或 join；
- 新成员必须满足 §4 全部约束，特别是 `versioning: inherit`、显式 join 字段、唯一
  collection、无环归属；
- 新成员 Entity 若需扩展字段，应针对该 Entity 声明 Extension 或使用扩展包内定义的
  Entity 字段；
- 移除/替换成员不是扩展能力，只能通过新快照的显式破坏性变更/迁移完成。

```yaml
apiVersion: dendro.semantic/v1
kind: Extension
id: acme.esg.aggregate
version: "1.0.0"
target: aggregate:sales.order
members:
  - entity: entity:acme.esg.sales_order_esg
    role: extension
    parent: entity:sales.order
    ownership: owned
    collection: esg
    cardinality: one
    versioning: inherit
    join:
      member_fields: [entity:acme.esg.sales_order_esg#order_id]
      parent_fields: [entity:sales.order#id]
```

### 7.10 业务对象 / 扩展包（Package）层

- `PackageDef { id, version?, namespace?, label?, description?, dependencies[],
  extensions, views, bindings, policies, types, extensionTables, rules, actions,
  provenance }` 是模型驱动的包清单：只引用稳定语义对象 ID 与包内声明的
  `ExtensionTableDef`/`SemanticRuleDef`/`SemanticActionDef`，不持有物理 DDL/raw SQL；
  每个对象至多归属一个 package，依赖包必须存在且版本匹配，声明冲突/重复归属编译期
  失败关闭。
- `ExtensionTableDef { id, label?, fields: SemanticFieldDef[], provenance }` 表示扩展表
  逻辑 schema；不隐式创建物理表。物理映射只能经 Binding `target:
  extension_table:<id>` 选择；`SemanticCatalogSnapshot::resolve_extension_table(table,
  dialect)` 返回 `ResolvedExtensionTable { id, binding_id?, physical_relation?,
  columns[] , provenance }`（`ResolvedExtensionTableColumn` 含字段/列/type/nullable/
  writable/sensitive）；无对应 binding 时保留逻辑 schema（physical/binding 为空）。
- `SemanticRuleDef { id, target, when?, condition, phase?: pre_write|post_write|invariant,
  message?, actions[], provenance }`：target 指向 Entity/Aggregate/View；`when` 可选
  过滤，`condition` 是必须为真的结构化布尔 IR 表达式（false 为 violation），违反时
  按声明顺序触发 `actions`。
- `StateMachineDef { id, target, field, initial, states: StateDef[], transitions:
  StateTransitionDef[], provenance }` 声明 BO 状态机/审批流：`StateDef { name, terminal }`，
  `StateTransitionDef { id, from, to, guard?, actions, approval? }`，
  `StateApprovalDef { roles, approvals_required, reject_to? }`；guard 为结构化
  `SemanticExpr`，actions 引用同目标 action；运行时转换校验状态/guard/终态，审批流
  支持角色授权、重复审批拒绝、阈值通过后原子更新状态字段与拒绝转入 reject_to，
  并生成审计事件；不产生物理 DDL。
- **字典 BO 与多语言标签**：`DictionaryDef { id, label?, labels, items,
  provenance }`，`DictionaryItemDef { code, label?, labels, enabled, sort_order,
  parent?, attributes }`；`EntityDef`/`SemanticFieldDef` 增加 `labels` 多语言映射
  （`resolve_localized_label` 确定性回退：精确 locale → 基础语言 → fallback →
  en → 首个排序 locale）；字段类型 `dictionary:<id>` 引用字典，版本化快照内编译校验
  并供运行时 `DictionaryRuntime` 解析 code/启用状态/层级/localized label。
- **值类型约束**：`SemanticFieldDef.constraints: FieldConstraint[]`（`enum`
  值域、`range` 上下界/开闭、`currency` precision/scale/currencies/currency_field、
  `unit` allowed_units/unit_field），`EntityDef.constraints:
  CrossFieldConstraint[] { id, condition, message?, code? }`；编译期校验结构/引用/
  表达式作用域与 bool 类型；运行时 `ValueConstraintValidator` 校验字段值、字典 code、
  货币精度/币种、单位与跨字段条件，违规返回可审计 `ConstraintViolation`（不隐式
  DDL/物理 CHECK）。
- `SemanticActionDef { id, target, when?, effect, provenance }`，`ActionEffect` 闭合（`reject` / `set_field` / `emit_event` / `invoke_handler`）。`invoke_handler`
  经结构化 `ActionHandlerInvocation { action_id, handler, target, object_id, input,
  record }` 调用运行时注入的 `ActionHandlerProvider`，返回
  `ActionHandlerOutcome { fields, events, message?, payload }`；未注入 provider 或未知
  handler/未知/派生/不可写字段 patch 均 fail-closed，不允许 raw SQL/核心硬编码业务逻辑。
  为 `reject { message? }` / `set_field { field, value }` / `emit_event { event,
  payload: map<string, SemanticExpr> }`；动作只产生结构化结果（拒绝/字段赋值/事件
  载荷），不执行 raw SQL 或任意副作用。表达式经 catalog expr 校验（引用作用域、
  布尔条件、SetField 类型可赋值）；规则引用的 action 必须存在且 target 兼容。
- Package/扩展表/Rule/Action 参与内容寻址、兼容性检查、版本化 meta schema 发布与
  运行时 `PackageRuntime` 求值；扩展包字段/视图仍由 Extension/View 声明表达并由
  Package 引用分组与版本化。

- 字段脱敏/掩码：`PolicyDef.mask: Option<FieldMaskDef>`（`redact{replacement?}` 或
  `partial{keep_prefix,keep_suffix,replacement?}`）仅附着于 allow read 字段策略；
  `FieldMaskApplication { field_id, policy_id, kind }` 记录实际应用 provenance，掩码在
  读投影/BO View 输出执行，不改变 WHERE/行过滤条件语义；`DraftViewRow.masks` 返回
  掩码应用列表。
- RLS 车道矩阵：`rls_lane_matrix()` 给出每方言 `RlsLaneCapability { dialect,
  native_row_security, native_column_privileges, semantic_filter, default_lane }`：
  PG 为唯一 `native_row_security=true`，MySQL 支持列权限，SQLite/DuckDB 仅语义过滤；
  `PolicyDef.lane: Option<RlsLane>`（`semantic_filter|native_rls`）经
  `resolve_rls_lane(dialect, requested, native_attested)` 解析，native 车道必须显式
  `native_attested=true` 且方言支持，否则 fail-closed 回退/报错，不静默假装已由数据库
  执行。
- 原生 RLS attestation 契约：`NativeRlsAttestation { dialect, policies, relations?,
  provenance? }` 由运行时/部署显式提供，绝不由 Policy 声明自动推断（`policies` 必须
  非空并逐项命名被 attest 的 policy id；可选 `relations` 白名单大小写不敏感精确匹配
  物理关系，空集合表示该方言下命名 policy 覆盖其解析到的全部物理关系）。
  `resolve_policy_rls_lane(dialect, policy, physical_relation, attestation)` 校验：
  非 PG 方言的 `native_rls` 请求先以 unsupported fail-closed（无论是否提供 attestation）；
  PG 必须提供 attestation，其 dialect 必须等于输出 dialect，且 policy id 与物理关系
  必须被覆盖；语义过滤车道不受 attestation 影响。`RewriteContext` 新增
  `native_rls_attestation: Option<&NativeRlsAttestation>` 与
  `with_native_rls_attestation` builder；`resolve_policy_rls_lane_report` 返回
  `RlsLaneResolution { dialect, policy_id, physical_relation, requested_lane, attested,
  policy_covered, relation_covered, resolved_lane, fail_closed }` 审计记录；parser
  lowering 对已 attest 的 PG 原生化策略跳过语义 `std.filter` 合成并在 scan/DML 节点
  记录 `pg.rls.*` provenance（原生 RLS 由数据库执行），其余情况 fail-closed。
- Policy 审计矩阵：`build_policy_audit_matrix(snapshot, dialect, attestation)` 返回
  `PolicyAuditMatrix { snapshot_id, dialect, entries: PolicyAuditEntry[], counts,
  lanes }`；每条 policy 记录 resource/effect/actions/roles/fields、condition/mask、
  requested/effective lane、attested、fail_closed/reason 与 provenance；native_rls
  按目标 dialect 能力与显式 attestation（含绑定物理关系）解析，无法解析时记入
  `fail_closed_count` 并保留原因（不静默降级为 semantic_filter）。
- 数据库原生 RLS 部署 DDL 投影：`RlsDeploymentPlan { snapshot_id, dialect, tables:
  RlsDeploymentTable[], statements: RlsDeploymentStatement[], source_policy_ids }`
  把 `lane: native_rls` 行策略显式投影为结构化部署计划（`RlsDeploymentCommand =
  all|select|insert|update|delete`，`RlsDeploymentMode = permissive|restrictive`，
  语句携带 policy_name/entity_id/physical relation/roles/using_predicate/
  check_predicate/source_policy_id；谓词保持结构化 `SemanticExpr`）。计划由调用方
  显式请求生成（非 sync/activation 副作用）；PG 之外方言 fail-closed；语义 AND 组合
  映射为每 relation 一条 permissive `TRUE` baseline + 每条 policy 的 restrictive
  policy（allow 条件 C / deny 条件 NOT(C)，write 动作展开 insert/update/delete），
  semantic roles 直接映射 PG role（空为 PUBLIC）。DDL SQL lowering 由 dendro-parse
  渲染，执行经显式 executor 契约完成，不执行隐式 DDL。
- 显式物化/导出投影契约：`SemanticMaterializationPlan { plan_version, plan_id,
  plan_hash, snapshot_id, content_hash, dialect, target: MaterializationTarget
  (entity|view|extension_table|field), physical_relation?, format:
  MaterializationFormat (table|json|csv), refresh_policy:
  MaterializationRefreshPolicy (manual|snapshot), columns: MaterializationColumn[],
  query: MaterializationQuery, row_policies: MaterializationRowPolicy[],
  snapshot_marker: MaterializationSnapshotMarker, audit: MaterializationAudit }`。
  `plan_version = "dendro.materialization/v1"`，`plan_id = "mat_<plan_hash>"`，
  plan hash 为排除 plan_id/plan_hash 后的 canonical JSON SHA-256；列记录
  field_id/output_name/type/nullable/sensitive 与脱敏 provenance（masked/
  mask_policy_id/mask: FieldMaskDef）；row_policies 携带适用 read 行策略 id/effect/
  结构化 condition；snapshot_marker 固定 `__dendro_snapshot_id`/
  `__dendro_content_hash` 标记列；audit 记录 roles/applied policy ids/mask policy
  ids/source_relation。构建计划（`plan_materialization`）显式评估字段可见性、
  sensitive allow、脱敏与行策略，native_rls 策略在无 SQL attestation 的通用物化中
  fail-closed；计划生成/渲染/执行均非 sync/activate 副作用，只经显式 executor 执行
  （SQL table 投影经 `SemanticTransaction` 包裹显式 DDL/DML；JSON/CSV 导出经显式
  文件 executor 输出 artifact、`.meta.json` sidecar 与 `.audit.jsonl` 审计，支持
  同 plan hash/snapshot 幂等重放与备份回滚）。

- **全文搜索契约**：`SearchIndexDef { id, target, fields, lane, provider?,
  language, provenance }` 声明在 Entity/View 上的语义全文索引，`target` 必须是
  `entity:<id>` 或 `view:<id>`，`fields` 是目标上的规范字段 id；`lane` 为
  `db_native`（要求 `provider = null`）或 `external`（必须有非空 `provider`）。
  `SemanticCatalogSnapshot.search_indexes` 保存编译后的索引并提供
  `search_index(reference)` / `search_indexes_for_target(target)` 查询。
  方言能力矩阵 `search_capability_matrix()` 明确 PG/MySQL 支持 native full-text，
  SQLite/DuckDB 仅支持 external provider；`resolve_search_lane(dialect, requested,
  external_provider_available)` 对不支持组合 fail-closed。外部 provider 契约
  `SearchProvider` 只返回 `SearchHit { record_key, score }`，不返回业务字段；
  `SearchRequest` 携带 index/target/query/fields/language/limit/offset/roles/tenant/
  deployment/provider，供 provider 执行租户/部署隔离与排序；最终数据读取仍由语义
  查询按当前快照的字段/行策略、脱敏、tenant 绑定与版本语义执行，避免绕过策略。
  native lane 在 IR 中以 `std.search(fields..., query, language?) -> !bool` 表达，
  只为 PG（`to_tsvector @@ plainto_tsquery`）与 MySQL（`MATCH ... AGAINST`）发射
  canonical SQL，其他方言 fail-closed；external lane 由 lowering 注入 provider 返回
  主键集合作为语义键过滤，不把 provider 字段值直接拼入查询。索引同步运维契约：
  `SearchSyncDocument { record_key, fields, tenant?, deployment? }`、
  `SearchSyncBatch { index_id, batch_id, documents, deleted_keys }`（非空 batch_id/
  唯一 key/无文档与删除冲突）、canonical SHA-256 `search_sync_batch_hash`、
  `SearchSyncReceipt { index_id, provider, batch_id, plan_hash, indexed, deleted,
  dry_run, replayed }`、`SearchIndexEnsureReceipt { created, existing }` 与
  `SearchIndexHealth { reachable, status, document_count? }`，用于真实外挂搜索引擎
  适配器的显式索引建表/批量同步/幂等重放/健康检查。

- **API / UI 元数据投影契约**（`dendro_ir::api_projection`）：显式从语义快照
  生成的中立元数据投影（非 compile/sync/activate 副作用，不含物理 relation/column
  名、raw SQL 或 gateway 逻辑）。`ApiProjection` 携带 content-addressed
  `projection_id`/`projection_hash`、snapshot/content hash、locale/route_prefix、
  `resources`（Entity/View 的字段、键、字段组、集合展开、字段级策略/脱敏 provenance、
  行策略/结构化条件、OData/搜索能力与稳定 route/schema/operationId）、`types`
  （声明 struct/enum 类型 schema）、`dictionaries`、`state_machines`、
  `search_indexes` 与 `ui`（`UiMetadataProjection`：表单字段控件/选项/只读/必填/
  敏感/脱敏/约束/字典控件/状态机引用/搜索标记及分组 sections/collections）。
  `ApiValueSchema` 描述 string/integer/number/boolean/object/array/json 值的
  format/type_ref/dictionary_id/enum/nullability/属性/required/长度；`dendro-semantic`
  的 `build_api_projection` 负责快照投影和 OpenAPI 3.1 / UI JSON 渲染与校验。

## 8. Policy 与字段/行权限

Policy 是语义快照的一部分，文本声明必须以稳定 ID 和显式作用域表示；条件表达式使用
IR，不存 raw SQL。

```yaml
apiVersion: dendro.semantic/v1
kind: Policy
id: finance.read_credit_limit
resource: entity:sales.order
fields: [entity:sales.order#credit_limit]
actions: [read]
effect: allow
roles: [finance.reader]
# condition: <IR 表达式，可选；行级过滤/字段级判定>
```

规则摘要（v1 运行时 lowering 已实现）：

- 当前 `SemanticAccessContext { roles, principal? }` 由 `RewriteContext.access` 注入
  （`with_access_context`）；lowering 动作为 `read`；`actions` 为空或含 `read` 且
  `roles` 为空或与 access roles 匹配的策略适用；
- 字段级：`fields` 非空（或 fields 为空且无 condition）的适用策略控制字段可见性，
  `deny` 永远优先于 `allow`；非敏感字段默认可读；`sensitive: true` 字段默认拒绝，
  需匹配的 allow 字段策略授权；引用被拒绝字段（含 derived/表达式/别名间接引用）在
  binder/lowering 阶段直接失败关闭并报告 policy id；受 policy 保护或含敏感字段的
  semantic scan 禁止 wildcard projection，避免先展开再裁剪；
- 行级：适用策略的 `condition` 作为结构化 IR 谓词下推——allow 生成 `WHERE cond`，
  deny 生成 `WHERE NOT(cond)`，多个条件 AND 组合；注入 `std.filter` 位于扩展表 join
  之上、用户 projection/filter 之下（替换 scan 使用保持 SSA dominance），condition
  可引用 join/derived/JSON-path 字段且其内部引用不受字段可见性限制；
- 扩展只能追加对自有字段的限制性策略（需 target 开启 `fieldPolicies`），不能创建
  放宽 base 的策略；扩展内嵌 deny policy 在运行时参与字段拒绝与行过滤；
- 旧 `pinned` 快照中的权限记录不得用于绕过当前快照策略（provider 只附加当前快照
  的 Policy）；
- 物理行级 RLS 仍由数据库元数据/执行层能力决定，语义层策略不等于自动物理 RLS；
  若无法在下层执行，必须按既有安全边界降级或拒绝，不能假装已下推；写入/DML 权限、
  字段掩码/脱敏与数据库原生 RLS 车道矩阵属于后续阶段。

## 9. Binding 契约（物理落地边界）

Binding 是语义字段与物理关系/表达式之间的显式实现映射；其具体文件/存储形态可由
provider 或后续 binding 规范实现，但必须满足：

1. **引用物理对象**：只能通过物理 `ObjectName` / relation / column / IR scan 等明确
   引用物理 catalog；引用必须由当前 `MetadataSnapshot` 验证存在；
2. **作用域**：`scope` 至少包含 dialect 与部署/租户上下文（可选字段由 provider 定义）；
   同一 scope 内同一目标只能解析出恰好一个有效 binding，缺失/歧义 fail-closed；
3. **输出契约**：projection 输出的字段集合/类型必须覆盖目标字段（base 或扩展）；
   不能输出未声明字段作为目标字段；
v1 已实现字段级 `fields`（物理列或结构化 `expr`）、组级 `fieldGroups`（共享
物理列+相对 JSON path 或 joined extension-table 直接列，编译展开为等价字段映射并
保留 group/extension provenance）与可选多步 `write` 计划
（insert/update/delete/upsert/merge、base/join relation、keys/conflict_keys/
assignments）；任何版本都必须是 IR 计划，不允许 raw SQL 字符串；方言专有属性必须
namespaced 且经能力表检查；
5. **写映射**：`writable: true` 字段必须有可验证写计划、主键/版本检查和 key 保持
   条件；否则只读；
6. **不产生隐式 DDL**：binding 解析/查询不创建物理对象；
7. **索引溯源**：binding/查询使用的物理索引必须来自 `MetadataSnapshot` 并有来源；
   逻辑 `unique`/hint 不能冒充物理强制约束。

Entity/Extension 文本不内嵌物理表；Binding 是唯一允许引用物理 relation/column 的
位置。这样同一 Entity 可以在不同方言/部署下绑定到不同物理结构，而语义身份不变。

## 10. 编译、链接、校验与不可变量

### 10.1 编译流程（确定性）

```text
declarations (YAML/JSON text)
  │ 1. parse strict schema（语法/未知字段/id 格式；错误带 file:line:col）
  │ 2. link references（Entity/Type/View/Aggregate/Extension/Binding/Policy）
  │ 3. type-check + IR expression lowering
  │ 4. apply extension sets（冲突检测；不改 base）
  │ 5. validate aggregates + versioning + extensibility
  │ 6. resolve bindings per scope + write plans
  │ 7. compatibility check against previous active snapshot（激活前由 meta store 执行；
  │    确定性 CompatibilityReport，breaking 变更拒绝激活）
  │ 8. publish immutable snapshot + optional active pointer
  ▼
SemanticCatalogSnapshot（immutable, content-addressed, provenance）
```

任何步骤失败都不能产生部分生效快照；诊断必须定位声明文件和引用路径。

兼容性机制（v1 已实现）：`check_snapshot_compatibility(previous, next)` 返回确定性
`CompatibilityReport { previous_snapshot_id, next_snapshot_id, changes[] }`，
`changes[] = { severity: compatible|breaking, code, object, message }`；删除/修改既有
字段、切换 versioning、增加必填无 default/derived 字段、改变 binding 物理映射、移除/
改变策略或新增 allow 策略、改变聚合/视图/扩展语义均为 breaking；加性 nullable/
default/derived 字段、新增实体/视图/deny 策略等为 compatible。
`SqlMetaStore::sync_snapshot(..., activate=true)` 在激活不同快照前执行比较，存在
breaking 时返回 `semantic_compat` 拒绝激活（候选快照仍可 `activate=false` 发布）；
`dendro-semantic diff` CLI 提供离线门禁诊断。`dendro-semantic` 的
`SemanticStorageAdapter` 另提供无需数据库驱动的参考存储：内容寻址不可变快照、每
scope active/epoch 指针、写前 journal + 原子 rename 提交点与崩溃恢复、append-only
审计；读取时重算内容 hash 防止篡改，同一声明目录在不同 scope 生成独立快照且激活
隔离。breaking change 的迁移/upcast 计划生成（`build_migration_plan`）保持纯诊断；
显式执行器位于 `dendro-semantic::migration`（`execute_migration`/
`validate_migration_receipt`），要求逐 breaking step 的显式 `MigrationAction`
（结构化 IR 表达式、无 raw SQL）并产出确定性记录与执行 receipt；
`SqlMetaStore`/`SemanticStorageAdapter` 的 `*_with_migration` 激活入口以校验通过的
receipt 解锁 breaking 激活，无 receipt 仍 `semantic_compat` fail-closed。

### 10.2 必须由实现/后续 Allium spec 强制的不变量

**声明与身份**

1. 所有声明有 `apiVersion`、`kind`、稳定 `id`；未知字段/未知状态值拒绝。
2. ID 或字段 ID 不重复、不复用；引用均解析到正确 kind 的对象；跨对象字段引用必须
   完整且类型兼容。
3. 文本声明是聚合、扩展、视图、版本策略的唯一权威来源；物理 FK/introspection 不得
   自动生成这些语义关系。
4. 所有表达式/绑定/默认值/策略条件编译为 `dendro-ir` IR，不保留 raw SQL 回放路径。

**Entity / Aggregate / Versioning**

5. Entity 与物理 relation 属于不同身份空间；`MetadataSnapshot.relations` 不含 Entity。
6. 每个 Aggregate 有且仅有一个 root Entity；成员关系无环；每个 owned 成员 Entity
   最多属于一个 Aggregate；`parent` 合法；`collection` 唯一。
7. `Aggregate.root` 指向的 root Entity 的 `versioning` 不得为 `inherit`；owned 成员
   及其 Entity 声明必须为 `inherit`；锚点统一是 root Entity，不允许依赖加载顺序或链式
   继承。
8. 聚合实例只有一个版本载体；owned 成员不拥有独立竞争版本；缺少聚合上下文的
   `inherit` 解析必须 fail-closed。
9. `latest` 兼容性检查必须拒绝破坏性激活；`pinned` 只引用保留的
   不可变快照，不覆盖历史；切换版本化模式需显式迁移/基线。
10. 旧快照解释不能绕过当前策略；当前策略始终覆盖历史读取。

**Views**

11. View target 为 Entity/Aggregate；字段选择/排除展开确定；不存在或不可见字段不
    得静默忽略；字段名冲突必须显式解决。
12. View 自有字段只读 derived；View 默认不创建物理 VIEW/物化表；`materialized`
    只能通过独立显式投影产生。
13. `*` 只展开当前快照/上下文可见字段；显式列表不因未来扩展而改变输出名（除非引用
    的是动态扩展字段并已重新编译快照）；策略裁剪与扩展暴露一致。

**Extension**

14. 扩展只能作用于开启相应 `extensible` 能力的目标；只能追加，不能改 base 字段、
    键、root、既有成员、已有视图字段或 base 策略。
15. 扩展字段有稳定 ID、类型、唯一值来源（`derived` XOR `binding`）；不可写/写计划
    校验、空值/默认兼容规则在激活前完成；无隐式 DDL。
16. 扩展字段名冲突/重复扩展/重复集合名/同 ID 不同语义均硬错误；不做优先级覆盖；
    扩展处理与输入顺序无关。
17. 扩展字段权限不扩大 base 权限；`sensitive` 默认收紧；扩展 `indexHints`/
    `unique` 不成为物理强制约束，不用于正确性改写。
18. 扩展 View 只追加只读派生/显式暴露字段；扩展 Aggregate 只追加 owned 成员。

**Binding / Runtime**

19. 每个需要取值的 base/扩展字段在目标 scope 解析出恰好一个有效 binding；缺失、
    歧义、类型不匹配 fail-closed。
20. Binding 只引用已验证的物理对象；逻辑/物理索引来源分离；逻辑声明不冒充强制约束。
21. 名称解析显式区分 Entity、View、Physical；同名歧义报错，不隐式覆盖。
22. 查询/事务固定 `snapshotId`；快照激活只影响后续事务；query/binder/emit 不执行
    隐式 DDL；SQL 解析与表达式 lowering 保持在 `dendro-parse` / `dendro-ir` 边界，
    gateway 只处理 wire 协议。

## 11. 非目标与后续工作

- 表达式集合扩展：多对多关系/聚合展开计划（当前已支持 Binding 多跳 join 链、
  View collection 多跳/交叉集合 LEFT JOIN 展开、嵌套 aggregate member collection
  多跳 correlated count、复合类型多列/嵌套 struct 成员与复杂 JSON key 路径）；
- 写入/DML policy 执行、字段脱敏/掩码与原生 RLS attestation 门禁/lowering 已实现
  （SELECT/DML read/write row policy、PG attested native_rls 下推、其余方言
  fail-closed）；RLS policy 审计矩阵仍属后续；
- 数据库元数据表适配层（由应用通过 `SqlMetaStore + SemanticSqlExecutor` 对接具体
  连接/事务）；无 driver 的参考存储、多 scope/tenant active 管理与审计及共享
  `dendro-semantic`/`dendro-cli` 命令已由 `dendro-semantic` 的
  `SemanticStorageAdapter` 实现（原生 RLS 部署 DDL 投影已由显式
  `RlsDeploymentPlan` + parser 渲染/executor 契约提供，仍不执行隐式 DDL）；
- 显式 View/字段/扩展表物化与导出投影的 IR 契约（`SemanticMaterializationPlan`）及
  参考 SQL 渲染/显式事务执行/JSON-CSV 原子文件导出与回滚契约已实现；真实数据库或
  对象存储执行仍由应用通过显式 executor 注入，编译/sync/activate 绝不隐式执行；
- OQL/BO API 展开、draft、状态机、事务/级联删除策略（由 Aggregate 运行时规范另行定义）。

后续实现任何一项时，先更新本设计或新增对应专项规范，再写测试；不得从实现反推改变
文本声明语义，也不得用物理 introspection 结果替代语义声明。
