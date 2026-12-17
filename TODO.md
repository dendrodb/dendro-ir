# TODO — 一般问题（dendro-ir）

- 基线：`main` @ `7553f4b`（2026-12-11 再 review）
- 来源：IR/SQL 覆盖度审计 + ARCH 收口后的再 review
- 架构层级问题见 [ARCH-TODO.md](ARCH-TODO.md)
- 格式：`- [ ]` 未完成；完成后改 `- [x]` 并附测试证据
- 优先级：P0 正确性/语义，P1 可验证性与一致性，P2 清理与文档

## P0 — 正确性/语义

- [x] **T1 Bind 二进制参数被当作 UTF-8 文本解码**
  - 完成（2026-12-11）：`PgParam::{Null,Text,Binary}`；binary 参数保留原始字节；
    `decode_binary_param` 覆盖 bool/int2/4/8/float4/8/text/bytea/timestamp；
    非法长度/格式由网关映射为 `08P01`。
  - 证据：`src/pg.rs`、`tests/pg_extended.rs`、`tests/pg_gateway.rs`。

- [x] **T2 `std.merge` 悬空**
  - 完成（2026-12-11）：从 lowering 的 DML 分派中移除 `std.merge`（保留 `DmlKind::Merge`
    供 host/sink）；lowering 现显式报 Unsupported，fallback hint 已更新。
  - 证据：`src/lower.rs`、`tests/lower_ops.rs::std_merge_is_no_longer_accepted_by_lowering`。

- [x] **T3 递归 CTE 只有 schema，没有 lowering/执行**
  - 完成（2026-12-11）：ARCH-TODO A2；`tests/recursive_cte.rs` 覆盖固定点、上限与形状校验。

- [x] **T4 ORDER BY 的 NULLS FIRST/LAST 未支持**
  - 完成（2026-12-11）：`std.sort` 增加 `nulls_first` 列表属性；默认遵循 SQL
    （ASC→NULLS LAST，DESC→NULLS FIRST）；修复 VM/Arrow 把 NULL 位置随降序一起反转的 bug。
  - 证据：`src/lower.rs`、`src/vm.rs`、`src/arrow_chunk.rs`、`tests/lower_ops.rs`、
    `tests/sort_nulls.rs`。

## P1 — 可验证性与一致性

- [x] **T5 lower fallback 提示过期**
  - 完成（2026-12-11）：hint 补齐 semi_join/setop/distinct_on/grouping_sets/window/
    recursive_cte/returning/dml/scalar_subquery/lateral_join；测试防回退。
  - 证据：`src/lower.rs`、`tests/lower_ops.rs::std_merge_is_no_longer_accepted_by_lowering`。

- [x] **T6 H46–H51 文档状态漂移**
  - 完成（2026-12-11）：ARCH-TODO A7；状态矩阵 + `tests/h46_h51_status.rs` 锁定。

- [x] **T7 GitHub 无 CI**
  - 完成（2026-12-11）：`.github/workflows/ci.yml`（测试/生成物/离线作业）。

- [x] **T8 后端 SASL 机制列表硬编码**
  - 完成（2026-12-11）：`decode_backend` 解析 wire 上的机制列表；网关仅接受
    `SCRAM-SHA-256`，其它机制返回 `28000`。
  - 证据：`src/pg.rs`、`tests/pg_frames.rs`、`tests/pg_scram_gateway.rs`。

## P2 — 清理与补测

- [x] **T9 为已识别缺口补端到端测试**
  - 完成（2026-12-11）：binary bind（正/负例）、NULLS FIRST/LAST（四种组合）、
    SASL 机制（解码 + 28000）、join 算法属性、std.merge 拒绝、fallback hint。
  - 证据：`tests/pg_extended.rs`、`tests/pg_gateway.rs`、`tests/pg_frames.rs`、
    `tests/pg_scram_gateway.rs`、`tests/sort_nulls.rs`、`tests/lower_ops.rs`。

- [x] **T10 清理 lower 的 join 算法硬编码**
  - 完成（2026-12-11）：`std.join`/`std.semi_join` 支持 `algorithm=hash|merge|nested_loop`，
    默认 hash；lowering 不再静默忽略算法选择。
  - 证据：`tools/tblgen/std.td`、`src/lower.rs`、`tests/lower_ops.rs`。

---

## 再 review 新增（2026-12-11）

- [x] **T11 Bind 参数未注入执行，Parse 丢弃参数 OID**
  - 完成（2026-12-11）：`PgMessage::Parse` 保留 `param_oids`；`PreparedStatement` 存储 OID；
    `bind_value` 按 OID 把 `PgParam` 转成 `Value` 并传入 `protocol.execute`。
  - 证据：`src/pg.rs`、`src/protocol.rs`、`tests/pg_extended.rs`、`tests/pg_frames.rs`。

- [x] **T12 binary 参数类型覆盖不完整**
  - 完成（2026-12-11）：numeric/uuid 已实现；timestamp/timestamptz 输出 ISO-8601。
  - 证据：`src/pg.rs::decode_numeric/format_timestamp`、`tests/pg_extended.rs`。

- [x] **T13 `std.returning` 只覆盖 relation 形态**
  - 完成（2026-12-11）：DML token 可经 `std.returning` 投影；新增 lowering + VM 测试。
  - 证据：`tests/a4_std_surface.rs::returning_projects_a_dml_token`。

- [x] **T14 grouping sets 仅 rollup 有测试**
  - 完成（2026-12-11）：cube、显式集合、越界 key 均有测试。
  - 证据：`tests/a4_std_surface.rs::grouping_sets_cube_and_explicit_sets`。

- [x] **T15 JSON/Array 表达力边界**
  - JSON path 已支持数组下标（`a.1`）；Array 在 Arrow 列式路径仍显式报
    “array values are not columnar yet”，作为明确边界保留。
  - 证据：`src/scalar.rs::json_get`、`tests/a4_std_surface.rs::json_get_indexes_arrays`。

- [x] **T16 merge/nested-loop 外连接依赖 host runtime**
  - 完成（2026-12-11）：reference VM 对 non-hash 外连接显式报错，要求 host runtime
    实现；不再静默走不保证语义的路径。
  - 证据：`src/vm.rs`、`tests/vm_outer_join.rs::non_hash_outer_join_is_an_explicit_boundary`。

- [x] **T17 参数化查询仍未参与行计算**
  - 证据：`protocol.execute` 只校验参数数量，返回调用方提供的 rows；网关 host 仍负责
    实际求值。`PgParam -> Value` 已打通，但 IR 参数槽（`ScalarStep::Param`）尚未接入。
  - 影响：参数化 SELECT/DML 的端到端语义由 host 决定，网关内无执行器闭环。
  - 完成（2026-12-11）：网关新增 `PgHandler::execute_params`，Bind 成功后把
    SQL + `Value` 参数交给 host；参数化 SELECT 端到端测试覆盖 binary int4/timestamptz。
  - 关联：ARCH-TODO A11。

---

## Spec 产品化 review（2026-12-11，HTAP / SQL 网关）

> 边界修正：`dendro-ir` 只定义 spec/契约；SQL 解析实现在 `dendro-parse`，
> wire protocol 实现在 `dendro-gate`。实现类 TODO 已移到这两个仓库，本文件只保留
> spec/跨仓契约问题。

- [x] **S1 wire protocol 契约缺失**
  - 完成（2026-12-11）：新增 `spec/wire.allium`，覆盖 startup/TLS 协商、cancel、
    Bind/Execute、portal、ReadyForQuery 事务状态与错误码。
  - 证据：`spec/wire.allium`、`tests/spec.rs`。

- [x] **S2 SQL 前端/AST 边界契约缺失**
  - 完成（2026-12-11）：新增 `spec/sql-frontend.allium`，定义 ParseRequest→DialectAst→
    StatementIr→AccessDecision/ParseError 的边界与解析错误位置。
  - 证据：`spec/sql-frontend.allium`、`tests/spec.rs`。

- [x] **S3 spec 校验覆盖新契约**
  - 完成（2026-12-11）：`tests/spec.rs` 已覆盖 4 份 spec；wire/frontend 不做 dendro-ir
    Rust 类型对齐（实现类型在 dendro-gate/dendro-parse）。

- [x] **S4 wire 未决契约收口**
  - 完成（2026-12-12）：ADR-003 逐条决定并删除全部 open question：
    错误信封固定 S/V/C/M（D/H/P 不发）、TLS 仅服务端认证、取消为进程内
    pid+secret（idle_in_transaction/跨实例路由不在 v1）、MySQL 无 DECIMAL 结果列
    且游标只读、COPY/LISTEN 保持 0A000。
  - spec 新增规则：`ErrorSeverityIsErrorOrFatal`、`ErrorDiagnosticsStayOutOfV1`、
    `TlsV1IsServerAuthenticated`、`CancelTargetsAnInProcessSession`；
    `allium check/analyse` findings 为空。
  - 证据：`spec/wire.allium`、`docs/ADR-003-wire-v1-scope.md`。

- [ ] **S5 执行/引擎 host 契约**
  - 证据：`spec/execution.allium` 描述 plan 契约，但产品需要明确“谁实现 Runtime/存储/
    CommitGraph”；当前 `dendro-core` 有独立引擎，未消费 dendro-ir。
  - 验收：定义 canonical engine 与 spec 的边界（host-owned 或 crate-owned），并写入 ADR。

- [ ] **S6 跨仓版本/兼容契约**
  - 证据：`dendro-gate`、`dendro-parse` 均钉 dendro-ir `fc5f852`（落后 142+ commits）；
    无 AST/IR wire 版本号与兼容矩阵。
  - 升级试验（2026-12-12）：`dendro-parse` 改用 `788e813` 后编译仅需补
    `TableDef.constraints`，但 lowering 验证失败——新 IR 已是关系算子模型，
    `std.column`/`std.binary`/`std.cte` 已删除。结论：rev 对齐须伴随
    AST→IR 关系算子映射与 lowering 迁移，不能只改 pin。
  - 进展（2026-12-16）：`feat/ir-channels` 合并进 main（`0166601`）；
    `dendro-parse` pin 升到 `0166601` 并完成 lowering 迁移
    （`std.field`/`std.arith`/`std.compare`/`std.logic`/`std.not`/
    `std.bool_literal`/region `std.cte`/`std.setop.kind` 等，95 目标
    936 通过 / 0 失败）。剩余验收：AST/IR/wire 版本字段与三方 conformance 矩阵。
  - [x] 2026-12-17 关系算子/trivia 收口：`std.comment`/`std.neg`/`std.pos` 注册
    （55 ops）、verifier 类型保持与属性校验、三目标 capability native、
    `tests/source_comment.rs`；pin 对齐 dendro-ir `bc9d415` / dendro-parse
    `e6047eb` / dendro-gate `40d5027`+。
  - [x] 2026-12-17 Phase-1 SQL e2e 重构门禁：PG/MySQL/SQLite/SLT(Duck smoke)
    9 份语料报告全部 `silent_loss=0`，supported/emitted/explicit_unsupported/
    parse_error 逐行分类；遗留 Unsupported 边界见 `docs/DESIGN-ir-std.md` §2.4
    与各仓 TODO；不存原始 SQL 回放。
  - [x] 2026-12-17 DuckDB 方言词汇注册：`ops/duckdb.td` 定义 14 个 `duckdb.*` op
    （结构化树 `rule`/`token`/`trivia` + `qualify`/`pivot`/`unpivot`/`star`/
    `option`/`try_cast`/`interval`/`list_literal`/`struct_literal`/`map_literal`/
    `lambda`）；`Dialect::Duckdb` 通道、verifier 属性校验、
    `capabilities/duckdb-2.0.1.toml` 与 `tests/duckdb_dialect.rs`；regen-ops
    支持方言属性声明，regen-ops/regen-caps `--check` 字节一致；`duckdb.option`
    调整为类型保持 `Any` wrapper 并在 verifier 校验。
  - [x] 2026-12-17 全量 e2e 编码风格 IR：`std.encoding_style`（结构化 chunk、
    禁 raw_sql、verifier 类型保持/策略/chunk 校验）、`std.syntax_node`/
    `std.syntax_token` 结构化 fallback 语法树、`Module::compact_live` 与
    `strip_encoding_style` 单步 nanopass；4 目标 capability native；
    `spec/e2e-restore.allium` 通过 `allium check/analyse` 零诊断；58 std ops
    regen 字节一致。
  - [ ] 剩余：AST/IR/wire 显式版本字段 + 三方 conformance 矩阵。
  - 验收：AST/IR/wire 版本字段 + 三方 rev 对齐 + conformance 矩阵 + lowering 迁移完成。

- [ ] **S7 文档状态校准**
  - 证据：`spec/README.md` 曾称“剩余差距不在 spec”；现已补 wire/frontend 两份契约，
    但 README/PLAN 仍需说明 spec 覆盖范围与实现归属。
  - 验收：README 明确四份 spec 的 ownership；PLAN 区分 spec/reference/product。
