# ADR-002: RETURNING 的 token/relation 契约

- 状态：已接受（2026-12-11）
- 关联：ARCH-TODO A12、`std.returning`、`DmlKind::Returning`

## 决策

`std.returning` 的第 0 个操作数可以是：

1. **relation**（普通行集），或
2. **DML effect token**（insert/update/delete/merge/upsert 的结果）。

两者都按“可投影的行来源”处理：`std.returning` 对其余表达式做投影，输出始终是
relation。token 本身在 DML 宿主之外是不透明值；宿主负责让 DML 输出被影响的行。

## 约束

- lowering：token 输入与 relation 输入走同一 Project 路径；
- 执行：reference VM 中 DML 钩子返回输入行，因此 RETURNING 可按普通 Project 执行；
- spec：`ReturningHasAnInput` 不变量要求至少一个操作数；
- 不引入独立的 RETURNING sink 语义：`SinkKind::Returning` 仅作为宿主提示。

## 验证

- `tests/a4_std_surface.rs::returning_projects_a_dml_token`；
- `allium check spec/logical.allium`；
- 后续若需要“token 与 relation 类型不同”的强类型契约，必须先修订本 ADR 与 spec。
