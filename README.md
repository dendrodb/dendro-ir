# dendro-ir

Dendro IR v2: MLIR/LLVM-style SSA core for SQL（标准 SQL 核心方言 + 能力表）。

## 快速上手

```sh
cargo test --workspace
cargo clippy --all-targets
allium check spec/logical.allium && allium check spec/execution.allium
allium analyse spec/logical.allium && allium analyse spec/execution.allium

# 重新生成 std dialect schema（llvm-tblgen 需在 PATH 中）
cargo run -p dendro-tblgen -- --td tools/tblgen/std.td --out tools/tblgen/out/std.gen.rs
cargo run -p dendro-tblgen -- --td tools/tblgen/std.td --target dendro-ir --out src/schema_std_gen.rs
```

内联 `VALUES` 的类型由前端 binder 显式提供，IR 不从字面量推断：

```text
// 两列 (i64, text)，两行
%v = std.values {
  rows = [["1", "alice"], ["2", "bob"]],
  types = "i64,text"
} : !rel<...>
```

降界后得到 `Source(Values)`，输出 schema 为 `c0: i64`、`c1: text`；没有 `types` 时
schema 保持 unknown（详见 docs/DESIGN-ir-std.md §2.1.1）。
设计文档见 docs/；仓库纪律与分层 dialect 架构见上游 [dendro](https://github.com/coreseekdev/dendro) 的 docs/DESIGN-catalog-statement-ir.md §8。
表达方式与 TableGen 生成机制：docs/DESIGN-ir-expression.md；原型 schema 在 tools/tblgen/。
TableGen 生成器最小闭环：`cargo run -p dendro-tblgen`（见 tools/tblgen/README.md）。
std dialect 初稿：docs/DESIGN-ir-std.md（`tools/tblgen/std.td` → `src/schema_std_gen.rs`）。
HTAP IR 参考分析（TiDB/CockroachDB/DuckDB/Turso/FoundationDB）：docs/ANALYSIS-htap-ir-references.md。
HTAP 设计期对齐审计：docs/ALIGNMENT-htap-ir-design.md；Allium spec：spec/logical.allium（逻辑）+ spec/execution.allium（执行）。
生产 HTAP 差距与下一轮计划：docs/PLAN-htap-production-alignment.md。
RLS 支持现状：docs/ANALYSIS-rls-support.md（PG/Cockroach 原生；MySQL/SQLite/DuckDB/TiDB 无）。
Cascades/Memo + operator-level bitcode VM 设计：docs/DESIGN-ir-cascades-bitcode-vm.md。
优化器/执行骨架：`src/memo.rs`、`src/cascades.rs`、`src/exec_plan.rs`、`src/bitcode.rs`。
仓库在 workspace 内拆分为两层：`dendro-ir`（数据库 IR：SQL/SSA、ops/types、
物理 catalog、执行/计划/协议/观测）与 `aef/`（`dendro-aef`，AEF 层：语义
Entity/Aggregate/View/Binding/Policy/Type、搜索、API 投影、查询治理、异步
导入/导出任务与 RewriteContext）；依赖方向单向 `AEF -> dendro-ir`。AEF 语义层
关键设计：`aef/docs/DESIGN-semantic-layer.md`，Allium 规范位于 `aef/spec/`；
文本声明是语义关系权威源，物理 catalog 继续由 `spec/metadata.allium` 约束。
