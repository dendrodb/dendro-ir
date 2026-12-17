# ARCH-TODO — 架构层级问题（dendro-ir）

- 基线：`main` @ `6565ca4`（2026-12-11 开始）
- 本轮完成：2026-12-11
- 一般问题见 [TODO.md](TODO.md)
- allium：`spec/logical.allium`、`spec/execution.allium` 已同步；`allium check/analyse` findings 为空
- 验证：`cargo test --offline --locked` 全绿；`dendro-tblgen/regen-ops/regen-caps --check` 通过；
  `scripts/check-vendor.sh` 通过

## A1 — 外连接与 join 语义未进入 IR 模型

- [x] **补全 join kind 的语义建模**
  - 已做：`ExecOp::Join { kind, join_type }`，`JoinType = inner/left/right/full/cross/lateral`；
    lowering 读取 `std.join.kind`（含 `left_outer` 等别名）；VM 实现 hash 外连接、NULL padding、
    NULL key 不匹配、cross/lateral 笛卡尔积；bitcode/text/spec 同步。
  - 证据：`src/exec_plan.rs`、`src/vm.rs::builtin_join`、`src/lower.rs::join_type`、
    `tests/vm_outer_join.rs`、`tests/lower_ops.rs`、`spec/execution.allium::JoinType`。
  - 边界：内建算法仍为 hash；merge/nested-loop 外连接由 host runtime 负责。

## A2 — 递归 CTE 的执行架构未定

- [x] **定义迭代执行契约**
  - 已做：`ExecOp::RecursiveCte { max_iterations }` + `SourceKind::RecursiveInput`；
    step region 的块参数映射到递归输入源；VM 用固定点迭代 + 全行去重 + 迭代上限；
    lower 校验单 block/单参数；bitcode/text/spec 同步。
  - 证据：`src/vm.rs::RecursiveCte`、`src/lower.rs::std.recursive_cte`、
    `tests/recursive_cte.rs`（固定点、上限、lowering 形状）、`spec/execution.allium`。
  - 边界：step 的相关外层引用会按迭代重算，尚未做增量/半朴素优化。

## A3 — DDL 与事务仍在 SSA IR 之外

- [x] **确定 catalog/txn 与 IR 的正式边界**
  - 决策：catalog/txn 是第二层契约，不引入 SSA op（ADR-001）。
  - 已做：`docs/ADR-catalog-txn-boundary.md`；spec 增加 `DdlStatement.schema_change`
    与 `AlterTableCarriesASchemaChange` / `CommitCarriesDdlAndRowChanges`；
    `ddl_history` 保留 DDL 提交顺序（CREATE 先于 ALTER，修正 `ddl_at` 的排序丢失）；
    新增 DDL+DML 同图提交/合并、catalog 校验、SSA 不注册 DDL op 的测试。
  - 证据：`tests/catalog_txn_boundary.rs`、`src/txn.rs::ddl_history`、`spec/execution.allium`。

## A4 — 表达式/关系表达力缺口

- [x] **补齐 std 层缺失的 SQL 构造**
  - 已做 std op：`std.distinct_on`、`std.returning`、`std.grouping_sets`（rollup/cube/显式集合，
    lowering 展开为多 Aggregate + Union）、`std.lateral_join`（非相关右侧）、
    `std.scalar_subquery`（非相关，取首行）、`std.json_get`、`std.array_index`、`std.array_literal`。
  - 类型/值：`Type::Json/Array`、`Value::Json/Array`；bitcode/WAL/flow/vector/pretty/sexp 全链路编码。
  - 证据：`tests/a4_std_surface.rs`、`tools/tblgen/std.td`、`src/lower.rs`、`src/vm.rs`、
    `src/scalar.rs::json_get/array_index`、spec 中的 5 条 invariant。
  - 边界：相关标量子查询与相关 LATERAL 显式 Unsupported；Arrow 列式暂不支持 Array；
    JSON path 仅支持点分键。

## A5 — 跨方言 legalize 未闭环

- [x] **实现 lossy/exact recipe 执行层**
  - 已做：新增 recipe ops `pg.insert_on_conflict`、`sqlite.on_conflict`、`mysql.row_number`、
    `sqlite.row_number`；`legalize_apply` 对 Exact/Lossy 均执行模块级重命名，
    lossy 需策略允许且保留 `report.lossy`；hint 的 Lossy 翻译（sqlite.indexed_by → mysql.index_hint）。
  - 证据：`src/legalize.rs`、`ops/*.td`、`tests/legalize_apply.rs`（exact/lossy/hint 三例）。
  - 边界：SQL 发射仍是 P4b2；recipe 只改写 op 名与 origin。

## A6 — 新旧 schema 双轨并存

- [x] **收敛到单一 op 注册表**
  - 已做：删除 `src/schema_gen.rs`（`dendro.*`）与 `tests/schema_gen.rs`；
    `--target dendro-ir` 必须显式 `--out`；移除 `std.column/binary/unary/const` 及能力表条目；
    重新生成 `schema_std_gen`、`std.gen.rs`、fixture、`ops_gen`、`caps_gen`；
    新增能力表引用必须命中注册表的 parity 测试。
  - 证据：`tools/tblgen/std.td`、`tests/std_parity.rs::capability_tables_reference_only_registered_ops`、
    `tools/tblgen/README.md`、`docs/DESIGN-ir-expression.md`。

## A7 — H46–H51 生产对齐仍是参考切片

- [x] **把“参考实现”和“产品契约”分开**
  - 已做：`docs/DESIGN-h46-h51.md` 增加状态矩阵（production/partial/reference/mechanism），
    测试引用改为真实文件；H47 SCRAM/TLS 标记为生产切片，H46 binary 绑定、H48 joint consensus、
    H49 云 SDK、H50 冻结格式、H51 数值基线均显式标注边界。
  - 证据：`tests/h46_h51_status.rs`（代码/测试/非目标机器校验）、`src/tls.rs`、`src/raft07.rs`。

## A8 — 依赖供应策略：vendor + patch stub

- [x] **确定可复现且可维护的依赖来源**
  - 已做：混合 vendor 决策（全量 `cargo vendor` 实测 316 MB，不入库）；
    `vendor/MANIFEST.md` 记录来源/版本/许可/kind；`docs/DEPENDENCIES.md` 记录升级、CVE、复现流程；
    `scripts/check-vendor.sh` 校验 path 依赖/清单/许可证/离线 metadata；
    `scripts/sync-vendor.sh` 从 crates.io 下载并按 sha256 校验；
    `.github/workflows/ci.yml` 增加测试、生成物校验与离线作业。
  - 证据：`vendor/MANIFEST.md`、`docs/DEPENDENCIES.md`、`scripts/*`、`tests/vendor_manifest.rs`。
  - 边界：完整离线构建依赖 Actions 的 registry 缓存；316 MB 全量 vendor 被明确否决。

## A9 — spec 对语义缺口的约束力不足

- [x] **让 allium spec 覆盖行为而非仅结构**
  - 已做：`Operation` 增加 regions/join type；新增 invariant：
    RecursiveCtesHaveOneRegion、ScalarSubqueriesHaveOneRegion、GroupingSetsCarryTheirSetSpec、
    DistinctOnHasKeys、JsonGetTakesDocumentAndPath；负例测试绑定 missing region / missing sets。
  - 证据：`spec/logical.allium`、`tests/a4_std_surface.rs`、`allium check/analyse` findings 为空。

## 再 review 新增（2026-12-11，TODO 收口后）

- [x] **A10 — Arrow 执行器与标量 VM 的语义不对齐**
  - 现状：Arrow 路径对 outer join 仍委托 host runtime；`RecursiveCte`、`DistinctOn`
    返回显式 “not implemented”；JSON/Array 列式不支持。
  - 影响：同一 `ExecutionPlan` 在两个执行器下能力不一致，host 很容易误以为已支持。
  - 方向：定义 Arrow 执行器的最小语义清单（或统一为 host-only 路径），对缺口显式报错
    并纳入 capability/文档；新增双执行器 parity 测试。
  - 完成（2026-12-11）：Arrow 对 RecursiveCte/DistinctOn/RecursiveInput、全部 non-inner join
    与 Array 值显式报错；新增 `tests/arrow_parity.rs`。语义一致仍留给 host runtime 路径。
  - 验收：每个新增 ExecOp 在两个执行器上要么语义一致，要么有显式 unsupported 测试。

- [x] **A11 — wire ↔ plan 的参数元数据边界缺失**
  - 现状：PG `Parse` 丢弃参数 OID，`Bind` 参数未注入 `protocol.execute`（仍用 NULL）；
    `PgParam` 已保留 binary 原始字节但没有类型驱动的解码链路。
  - 影响：参数化查询在网关上不可执行，binary 参数能力停留在解码层。
  - 方向：把 statement 参数 OID 纳入会话状态，定义 `PgParam + OID -> Value` 的桥，
    与 IR 的参数槽（`ScalarStep::Param`）对齐。
  - 进展（2026-12-11）：已保留 Parse OID、`bind_value` 生成 `Value`；仍未接入 IR 参数槽。
  - 完成（2026-12-11）：Parse OID + bind_value 已打通；网关通过
    `PgHandler::execute_params(sql, &[Value])` 执行参数化查询，binary int4/timestamptz
    参数端到端测试通过。IR 参数槽仍由 host 提供。
  - 验收：参数化 SELECT/DML 的端到端测试；binary int/timestamp 参数实际参与执行。

- [x] **A12 — DML RETURNING 的 token/relation 双形态未统一**
  - 现状：`std.returning` 只按 relation 投影；DML token 走 `SinkKind::Returning`/
    `DmlKind::Returning`，两条路径没有统一契约。
  - 影响：RETURNING 的 lowering、执行与 spec 容易分叉。
  - 方向：明确 token 是 relation 的子类型还是独立值，并在 execution spec 固化。
  - 进展（2026-12-11）：DML token 经 `std.returning` 投影的 lowering/VM 测试已补；
    统一契约与 spec 条目仍未定。
  - 完成（2026-12-11）：ADR-002 定义 token/relation 均按行来源投影；新增
    `ReturningHasAnInput` 不变量与 DML token 投影测试。
  - 验收：DML+RETURNING 的 lowering/VM/host 测试与 spec 条目。

## 本轮验证记录（2026-12-11）

```text
cargo test --offline --locked            # 全绿
cargo run -p dendro-tblgen -- --check    # up to date
cargo run --bin regen-ops -- --check     # up to date
cargo run --bin regen-caps -- --check    # up to date
bash scripts/check-vendor.sh             # 7 path deps / 7 rows OK
allium check spec/logical.allium         # findings []
allium check spec/execution.allium       # findings []
allium analyse spec/*.allium             # findings []
```

## Spec 架构缺口（2026-12-11，HTAP / SQL 网关）

> 修正后的边界：dendro-ir 是 spec 源；dendro-parse 实现 SQL 解析；dendro-gate 实现
> wire protocol。实现计划见各仓 TODO/ARCH-TODO。

- [x] **A13 — wire 契约成为一等 spec**
  - 完成（2026-12-11）：新增 `spec/wire.allium`；TLS/cancel/portal/txn status/error
    以实体+规则建模，未决部分保留 open question。
  - 证据：`spec/wire.allium`、`tests/spec.rs`。

- [x] **A14 — SQL 前端/AST 边界成为一等 spec**
  - 完成（2026-12-11）：新增 `spec/sql-frontend.allium`；定义 parse→AST→StatementIr→
    access decision 的契约。
  - 证据：`spec/sql-frontend.allium`、`tests/spec.rs`。

- [ ] **A15 — canonical stack 与 spec 所有权**
  - 现状：dendro-ir（spec/IR）、dendro-gate（wire/frontend）、dendro-parse（parser）、
    dendro-core（独立引擎+IR）四者未收敛；dendro-gate 的 git rev 落后。
  - 方向：ADR 明确 canonical spec/engine/wire 组合；禁止两套 IR/引擎并行演进。
  - 验收：版本矩阵 + 依赖图 + 端到端 conformance。

- [ ] **A16 — 执行/存储 host 契约**
  - 现状：spec 把 Runtime/Storage/CommitGraph 留给宿主；产品需要明确 canonical 宿主与
    持久化职责（WAL/CommitGraph/catalog/snapshot）。
  - 验收：spec + ADR 定义 host 必须提供的最小接口与恢复语义。

- [ ] **A17 — spec→实现可追溯性**
  - 现状：wire/frontend spec 与 dendro-gate/dendro-parse 测试尚无命名绑定；无法自动判断
    “实现覆盖了哪条契约”。
  - 方向：规则/实体名 ↔ 测试名映射；conformance 矩阵进 CI。
  - 验收：每个 spec 规则至少一个实现测试引用；缺口显式。

- [ ] **A18 — 产品运维/多租户契约**
  - 现状：spec 有 Session/Policy，但资源配额、取消、审计、metrics、SLO 没有产品级契约。
  - 方向：在 spec 中定义 session/tenant/资源/观测边界，再落到 dendro-gate/engine。
  - 验收：租户限流/审计/计量/取消的契约与测试。

- [x] **A19 — Phase-1 SQL e2e 重构的 IR 契约收口**（2026-12-17）
  - `std.comment`/`std.neg`/`std.pos` 注册（55 ops）、verifier 类型保持/属性校验、
    三目标 capability native；`spec/sql-frontend.allium` 增加 trivia/reconstructibility
    实体与规则；`docs/DESIGN-ir-std.md` §2.4 记录禁原始 SQL 回放与失败关闭不变量。
  - 证据：`tests/source_comment.rs`、`tests/spec.rs`、dendro-gate `reports/e2e/*.json`
    （9 份 `silent_loss=0`）。
  - 遗留：A15/A17 的版本矩阵、依赖图与 spec→实现可追溯性仍未收口。

- [x] **A20 — DuckDB 方言 op/属性/能力表注册**（2026-12-17）
  - `ops/duckdb.td` 14 个 op（`rule`/`token`/`trivia`/`qualify`/`pivot`/
    `unpivot`/`star`/`option`/`try_cast`/`interval`/`list_literal`/
    `struct_literal`/`map_literal`/`lambda`）；`Dialect::Duckdb`；
    `capabilities/duckdb-2.0.1.toml` + `REQUIRED_TARGETS` 第 4 目标；
    verifier 属性/类型保持校验；`regen-ops` 支持 `StrAttr/I64Attr/BoolAttr/
    ListAttr` 生成 `OpInfo.attrs`；`tests/duckdb_dialect.rs`。
  - 证据：`regen-ops --check` / `regen-caps --check` 字节一致；`allium check`
    对 `spec/sql-frontend.allium`（含 duckdb 方言与 profile 说明）零 error/warning。

- [x] **A21 — 文本编码风格 IR 与单步移除 nanopass**（2026-12-17）
  - `std.encoding_style` 类型保持 wrapper，chunk 化保存所有字节（space/comment/
    word/number/string/quoted/operator/punct/other），verifier 拒绝 `raw_sql`
    单串属性与控制字符策略；`std.syntax_node`/`std.syntax_token` 作为语义
    lowering 未覆盖语句的结构化 fallback；`Module::compact_live` +
    `dendro_ir::encoding::strip_encoding_style` 在单个编译步骤彻底删除风格
    op/值并保留语义 root；4 target capability native；`spec/e2e-restore.allium`
    规范化 byte2byte/structural/result 三策略与语料门禁不变量；`tests/encoding_style.rs`。
