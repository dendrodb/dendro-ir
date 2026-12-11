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

- [ ] **T11 Bind 参数尚未注入执行，Parse 丢弃参数 OID**
  - 证据：`src/pg.rs` 的 `PgSession::handle` 仍用 `vec![Value::Null; params.len()]`；
    `decode_frontend` 的 `'P'` 分支用 `take(count * 4)` 丢弃参数 OID。
  - 影响：即使解码器保留了 binary 参数，执行层也无法按类型绑定值。
  - 验收：Parse 保存 param OIDs；Bind 用 OID + `PgParam` 生成 `Value` 并传入
    `protocol.execute`；新增参数化查询往返测试。

- [ ] **T12 binary 参数类型覆盖不完整**
  - 证据：`decode_binary_param` 对 numeric/uuid 返回 unsupported；timestamp 仅输出
    epoch micros 字符串，未格式化为 ISO 时间。
  - 验收：numeric/uuid/timestamp ISO 输出；错误保持 `08P01`。

- [ ] **T13 `std.returning` 只覆盖 relation 形态**
  - 证据：lowering 对 `std.returning` 走 Project；DML token 形态未接入
    `SinkKind::Returning` / `DmlKind::Returning`。
  - 验收：DML + RETURNING 的 lowering 与 VM/host 测试。

- [ ] **T14 grouping sets 仅 rollup 有测试**
  - 证据：`tests/a4_std_surface.rs` 只覆盖 rollup；cube/显式 `0;` 仅实现未测。
  - 验收：cube（2 key → 4 组）与显式集合、非法 key 越界的测试。

- [ ] **T15 JSON/Array 表达力边界**
  - 证据：JSON path 仅点分键；Array 在 Arrow 列式路径显式不支持；无 JSON 数组下标。
  - 验收：按需扩展 JSON path 语法与 Arrow Array 编码，或在文档中冻结为边界。

- [ ] **T16 merge/nested-loop 外连接依赖 host runtime**
  - 证据：builtin 外连接只在 `JoinKind::Hash` 路径实现；Merge/NestedLoop 走
    `runtime.join`，语义由宿主负责。
  - 验收：内置 reference runtime 的 merge/nested-loop 外连接，或显式错误 + 文档。
