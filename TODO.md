# TODO — 一般问题（dendro-ir）

- 基线：`main` @ `6565ca4`（2026-12-11）
- 来源：IR 对 SQL 建模覆盖度审计 + 本地工作区核对
- 架构层级问题见 [ARCH-TODO.md](ARCH-TODO.md)
- 格式：`- [ ]` 未完成；完成后改 `- [x]` 并附提交号与测试证据
- 优先级：P0 正确性/语义，P1 可验证性与一致性，P2 清理与文档

## P0 — 正确性/语义

- [ ] **T1 Bind 二进制参数被当作 UTF-8 文本解码**
  - 证据：`src/pg.rs:274-278` 读取 parameter format code 后直接丢弃（`let _ = binary_params;`）；`src/pg.rs:281-288` 所有参数统一按 UTF-8 字符串解析。
  - 影响：客户端以 binary format 绑定 `int4/int8/float8/bytea/timestamp` 时会得到错误值或静默损坏；`tests/pg_extended.rs` 目前只断言“不再拒绝 binary format”。
  - 验收：按 parameter format 解码；新增 binary `int4/int8/float4/float8/bytea/timestamp` 绑定测试；非法长度/格式返回 `08P01`。

- [ ] **T2 `std.merge` 悬空**
  - 证据：`src/lower.rs:406,445` 接受 `std.merge` 并映射到 `DmlKind::Merge`，但 `tools/tblgen/std.td` 未定义该 op（只有 `Upsert`，`std.td:271`）。
  - 影响：lowering 与 op 注册表/schema 两套事实不一致，`regen-ops --check` 与 spec 对齐存在漂移风险。
  - 验收：二选一——在 `std.td` 正式定义 `merge` 并再生成，或从 lowering 删除；`cargo run -p dendro-tblgen -- --check` 与 spec 对齐测试通过。

- [x] **T3 递归 CTE 只有 schema，没有 lowering/执行**
  - 证据：`tools/tblgen/std.td:128` 定义 `RecursiveCte`；`src/lower.rs` 无对应分支，落入 `src/lower.rs:425-430` 的 `LowerError::Unsupported`。
  - 影响：`WITH RECURSIVE` 无法执行；`IterativeScan`（`std.td:266`）同样无执行路径。
  - 完成（2026-12-11）：ARCH-TODO A2；`tests/recursive_cte.rs` 覆盖固定点、上限与形状校验。

- [ ] **T4 ORDER BY 的 NULLS FIRST/LAST 未支持**
  - 证据：`tools/tblgen/std.td:98` 的 `Sort` 只有 `asc` 列表；`src/lower.rs:270` 硬编码 `nulls_first: false`。
  - 影响：`ORDER BY x NULLS FIRST/LAST` 语义错误；窗口排序已有 nulls 测试，但普通 Sort 路径没有。
  - 验收：模型增加 nulls 属性（或排序方向枚举），lower 透传；VM/Arrow 排序覆盖 `nulls first/last × asc/desc` 测试。

## P1 — 可验证性与一致性

- [ ] **T5 lower fallback 提示过期**
  - 证据：`src/lower.rs:426-429` 的 hint 仍写 `covered: scan/values/filter/project/join/aggregate/sort/limit/return`，未包含 DML/window/setop/semi_join。
  - 验收：hint 由 op 注册表生成，或补齐为完整列表并加测试防漂移。

- [x] **T6 H46–H51 文档状态漂移**
  - 证据：`docs/DESIGN-h46-h51.md:3` 仍称“H46–H51 均已实现参考切片”；`6565ca4` 已把 `raft07`/TLS 换成真实实现并接通 SCRAM 网关。
  - 完成（2026-12-11）：ARCH-TODO A7；状态矩阵 + `tests/h46_h51_status.rs` 锁定。

- [x] **T7 GitHub 无 CI**
  - 证据：`dendrodb/dendro-ir` 无 `.github/workflows`，workflow run 为 0；676 个 `#[test]` 仅本地执行。
  - 完成（2026-12-11）：`.github/workflows/ci.yml`（测试/生成物/离线作业）。

- [ ] **T8 后端 SASL 机制列表硬编码**
  - 证据：`src/pg.rs` 的 `decode_backend` 对 authentication code 10 固定返回 `["SCRAM-SHA-256"]`，不解析报文中的 mechanism 列表。
  - 影响：对端声明其它机制时会误判；目前只影响解码保真度，不影响现有单机制测试。
  - 验收：按报文解析机制列表；不支持的机制返回 `28000` 并加测试。

## P2 — 清理与补测

- [ ] **T9 为已识别缺口补端到端测试**
  - 范围：LEFT/RIGHT/FULL/CROSS join（已完成）、`NULLS FIRST/LAST`（未完成）、递归 CTE（已完成）、
    lossy legalize（已完成）、binary bind（未完成）。
  - 验收：每项至少 2 个正例 + 1 个负例；与 ARCH-TODO 对应条目的验收条件一致。

- [ ] **T10 清理 lower 的 join 算法硬编码**
  - 证据：`src/lower.rs:256`（join）与 `:363`（semi/anti）都写死 `JoinKind::Hash`。
  - 验收：明确当前只支持 Hash 并用注释/错误显式表达，或接入物理属性选择；避免“看似支持但其实忽略”。
