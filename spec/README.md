# HTAP IR 契约 spec

规范拆成四份：

- `wire.allium`：dendro-sql 实现的 wire protocol 契约（startup/TLS/cancel/Bind/Execute/
  txn status/error）；不参与 dendro-ir Rust 类型对齐；
- `sql-frontend.allium`：dendro-parse/dendro-sql 的 SQL 前端/AST 边界契约；不参与
  dendro-ir Rust 类型对齐；
- `e2e-restore.allium`：e2e 还原阶段策略（phase 1 byte2byte、phase 2
  structural alignment `ir_A == ir_B`、phase 3 result/egg 暂缓）、
  encoding-style IR 与单步 strip nanopass 的规范契约；
- `logical.allium`：std dialect 逻辑 IR（`Module`/`Function`/`Block`/`Operation`/
  `Attr`/`Type`，以及 `WindowSpec`/`FrameSpec` 的 payload 约定）；
- `execution.allium`：物理执行契约（`ExecutionPlan`/`Fragment`/`Operator` DAG、
  `ScanSpec`/`DmlSpec`、物理属性、bitcode、RLS policy、flow、git 式事务/catalog、
  `TableStats`、`PlanKey`、`Session`/`PlanCache`）；
- `metadata.allium`：统一 catalog 元数据契约（`MetadataSnapshot`/关系/列/约束/索引/
  触发器/统计 + 方言扩展），按 PG/MySQL 源码字段对齐；方言专有特性必须带
  `pg.*` / `mysql.*` / `sqlite.*` / `duckdb.*` namespace 前缀；
- `observability.allium`：运行时观测契约（`ObservabilityProvider`/
  `ObservabilityCapabilities`/`RelationObservation`/`IndexObservation`/
  `QueryObservation`/`ExecutionProfile`/`FeedbackObservation`/`StatsFreshness`/
  `RewriteContext`），方言观测特性与设置同样带 namespace 前缀；
- `query-governance.allium`：keyset/cursor 分页与查询安全治理契约
  （`KeysetCursorPayload`/`KeysetCursorBinding`/`KeysetOrderKey`、`QueryLimits`/
  `QueryGovernor`/`QueryCancelToken`/`QueryStreamPage`/`QueryGovernanceError`）；
- `api-projection.allium`：中立 API/OpenAPI 与声明式 UI 元数据投影契约
  （`ApiProjection`/`ApiResourceProjection`/`ApiFieldProjection`/`ApiValueSchema`/
  `UiMetadataProjection`/`UiFieldProjection`/`UiSectionProjection` 等），只含语义
  元数据，不含物理 relation/column、raw SQL 或 gateway 逻辑；
- `semantic.allium`：语义层编译契约（`EntityDef`/`AggregateDef`/`ViewDef`/
  `ExtensionDef`/`BindingDef`/`PolicyDef`/`TypeDef`/`SemanticCatalogSnapshot`/
  `ResolvedSemanticRelation`、`RecordVersioning = latest|pinned|inherit`），文本
  声明是权威源，语义对象独立于物理 `MetadataSnapshot`。

来源文档：

- `docs/DESIGN-ir-expression.md`、`docs/DESIGN-ir-std.md`
- `docs/ANALYSIS-htap-ir-references.md`、`docs/ANALYSIS-rls-support.md`
- mono-repo 初始设计：`~/src.db/dendro-db/dendro/docs/design/ir-spec/`（ADR-1..6、02/04/06/09/11/12）

不建模优化器搜索内部（Cascades/Memo 在 `src/memo.rs`、`src/cascades.rs`），
只描述搜索结果的执行计划契约。

## 命令

```sh
cd dendro-ir
allium check spec/logical.allium
allium check spec/execution.allium
allium check spec/wire.allium
allium check spec/sql-frontend.allium
allium check spec/metadata.allium
allium check spec/observability.allium
allium check spec/semantic.allium
allium check spec/api-projection.allium
allium check spec/query-governance.allium
allium analyse spec/logical.allium
allium analyse spec/execution.allium
allium analyse spec/wire.allium
allium analyse spec/sql-frontend.allium
allium analyse spec/metadata.allium
allium analyse spec/observability.allium
allium analyse spec/semantic.allium
allium analyse spec/api-projection.allium
allium analyse spec/query-governance.allium
```

`tests/spec.rs` 断言所有 spec 文件零 error/warning、零 analyse findings；
`tests/spec_alignment.rs` 断言 spec 实体都有同名 Rust 类型、每个 `ExecOp`
变体都出现在 execution spec 中。

## 对齐结论（2026-12-03）

- 计划表示以代码为准：`ExecutionPlan` 是 `fragments/root/scalar_programs/policies/txn`，
  不是单棵 `PlanNode` 树；逻辑层由 `logical.allium` 描述；
- 生产 HTAP 的剩余差距不在 spec，而在实现：类型/约束、存储快照、DDL、流式状态、
  并行/容错，见 `docs/PLAN-htap-production-alignment.md`。
