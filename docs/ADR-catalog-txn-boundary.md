# ADR-001: catalog/txn 与 SSA IR 的边界

- 状态：已接受（2026-12-11）
- 关联：ARCH-TODO A3、`spec/execution.allium`、`src/catalog_ir.rs`、`src/txn.rs`

## 背景

DDL 与事务目前不走 SSA std dialect：

- DDL 由 `catalog_ir::DdlStatement` + `SchemaChange` 表达，`apply_ddl` 直接改
  `InMemoryCatalog`；
- 事务/分支由 `txn::CommitGraph`、`ReadTxn`/`WriteTxn` 表达；
- SSA std dialect 只描述查询与 DML 计划（`std.scan` … `std.insert`）。

审计曾把“DDL/事务未算子化”列为架构缺口。两条路线：

1. 把 CREATE/BEGIN 等引入 SSA dialect，成为统一 IR op；
2. 保留 SSA 为“计划 IR”，正式把 catalog/txn 定义为第二层契约。

## 决策

选择路线 2：**catalog/txn 是独立于 SSA 的第二层契约，不引入 DDL/事务 op。**

理由：

- DDL 的语义是 catalog 状态迁移，不是数据流；把它塞进 SSA 会让 verifier
  同时承担类型检查与 catalog 约束，边界反而模糊；
- 事务/分支是提交图与可见性协议，天然跨计划生命周期，不属于单个
  `ExecutionPlan`；
- 现有 `Commit` 已同时携带 `changes` 与 `ddl`，两层通过提交图而非 op 相连，
  这是可验证的最小耦合。

## 契约

- **提交图是唯一跨层事实源**：DDL 与行变更进入同一个 `Commit`，分支/合并
  规则一致；
- **DDL 校验在 catalog 层完成**：例如 `ALTER TABLE ADD COLUMN ... NOT NULL`
  无默认值必须被 `apply_schema_change` 拒绝，而不是由 SSA verifier 拒绝；
- **SSA 不注册 DDL/事务 op**：`lookup_op("std.create_table")` 等必须不存在；
- **allium 约束**：`DdlStatement` 的 `alter_table` 必须携带 `SchemaChange`；
  `Commit` 同时允许 `ddl` 与 `changes` 列表（见 `spec/execution.allium`）。

## 后果

- 优点：SSA verifier/优化器保持纯计划语义；catalog 与 txn 可独立演进；
- 代价：跨 DDL+DML 的全局重写（例如“把 DDL 下推到分支”）需要显式跨层
  编排，不能指望单个 IR pass；
- 迁移：新增 `tests/catalog_txn_boundary.rs` 固定上述不变量；未来若引入
  schema/txn op，必须先推翻本 ADR 并同步修改该测试与 spec。

## 验证

- `tests/catalog_txn_boundary.rs`：DDL 与行变更同图提交/合并、catalog 层
  校验、SSA 不注册 DDL op；
- `allium check spec/execution.allium`；
- 既有 `tests/ddl_commit.rs`、`tests/catalog_ir.rs`、`tests/txn.rs` 继续覆盖
  catalog/txn 内部行为。
