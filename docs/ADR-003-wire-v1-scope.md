# ADR-003 — Wire v1 范围与契约收口

- 状态：accepted（2026-12-12）
- 关联：`spec/wire.allium`、`dendro-gate/crates/dendro-pgwire`、`dendro-gate/crates/dendro-mywire`

## 背景

`spec/wire.allium` 曾保留五条 open question，导致实现与契约边界不清：错误诊断字段、
TLS 客户端能力、取消路由、MySQL DECIMAL/游标、COPY/LISTEN。本 ADR 逐条给出 v1 决定，
并删除对应 open question；后续扩展需新增 ADR 与 spec 规则。

## 决定

### 1. 错误信封固定为 S/V/C/M

- PG ErrorResponse 只保证 `severity (S)`、`code (V)`、`message (M)`；
  `detail (D)`、`hint (H)`、`position (P)` 不属于 v1，始终不发送。
- severity 仅 `ERROR`（语句级，连接保持）或 `FATAL`（认证/协议违规，随后断连）。
- 协议层自产 SQLSTATE 固定为：`08P01`、`28000`、`28P01`、`26000`、`0A000`、
  `57014`、`22023`；引擎错误原样透传自身 SQLSTATE。
- 规则：`ErrorSeverityIsErrorOrFatal`、`ErrorDiagnosticsStayOutOfV1`。

### 2. TLS 仅服务端认证

- v1 支持 SSLRequest → `'S'` 原地升级（PG）与 CLIENT_SSL 升级（MySQL）。
- 不接受客户端证书（mTLS）、不做 SNI 多证书选择、不做证书热轮换。
- 规则：`TlsV1IsServerAuthenticated`（`SslRequest.client_cert = false`）。

### 3. 取消为进程内语义

- CancelRequest 仅按本进程会话表校验 `pid + secret`，且只对 in-flight 语句生效；
  迟到/空闲/错误 secret 静默忽略，命中映射 `57014`。
- `statement_timeout` 走同一取消 token；`idle_in_transaction_session_timeout`
  与多实例 pid 路由不在 v1 范围。
- 规则：`CancelTargetsAnInProcessSession`。

### 4. MySQL 结果列与游标

- 结果列只覆盖内部 `ColType`：Bool/Int32/Int64/Float64/Utf8/Bytes/Date32/TimestampMs；
  没有 DECIMAL 结果列类型。
- DECIMAL/NEWDECIMAL 参数按 lenenc 文本解码为 Utf8。
- 游标只支持只读；`CURSOR_TYPE_FOR_UPDATE` / `CURSOR_TYPE_SCROLLABLE`
  显式拒绝，不静默降级。

### 5. COPY / LISTEN-NOTIFY 不在 v1 命令面

- 网关在到达引擎前以 `0A000` 拒绝，行为有测试锁定。

## 后果

- 实现与 `spec/wire.allium` 一一对应，open question 清零。
- 新能力（mTLS、DECIMAL 列、跨节点取消、COPY）必须新增 ADR，并同步 spec 实体/规则。
- `dendro-gate` 的 conformance 矩阵（`docs/WIRE-CONFORMANCE.md`）引用本 ADR 作为范围依据。
