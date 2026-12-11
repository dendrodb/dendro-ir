# DESIGN: H46–H51 下一轮硬化

> 状态：2026-12-11 复核。H46–H51 按“生产切片 / 部分 / 参考实现 / 非目标”标注；
> 机器可读清单见 `tests/h46_h51_status.rs`，改动状态必须同步两处。
> 范围：驱动兼容、认证/TLS、多节点故障注入、对象存储、列式 segment、SLO 固化。
> 生态连接器（H52）本轮不展开，保留为后续候选。

| 阶段 | 状态 | 生产切片 | 明确边界 |
|---|---|---|---|
| H46 | 部分 | text 协议、错误码、Describe/Close/Flush、gateway | binary 绑定参数仍按文本解码（TODO T1）；COPY/逻辑复制非目标 |
| H47 | 生产切片 | `rustls` TLS 握手、SCRAM-SHA-256、审计 sink | OAuth/OIDC、证书轮换、KMS 非目标；OIDC 仅有静态校验器测试夹具 |
| H48 | 参考 | 真实 `raft 0.7` 单节点 + 确定性网络故障注入 | 动态成员/joint consensus、跨机房网络非目标 |
| H49 | 参考 | `ObjectClient`/`ObjectDisk`、本地/内存 client、恢复测试 | 云厂商 SDK、跨区域复制非目标 |
| H50 | 参考 | 列式 segment 参考实现与回退读取 | 格式未冻结；压缩/SIMD 非目标 |
| H51 | 机制 | SLO 配置/报告/趋势判定 | 具体数值与固定 runner 基线 defer |

## 0. 选择依据与假设

H40–H45 已经给出 PG 编解码、单连接网关、Raft 参考状态机、FileBackend 数据面、
base+delta 索引和 SLO 判定。下一轮优先补“能被真实客户端连上、能被故障打、能落到
对象存储、能按列扫描、能持续度量”的闭环。

| 编号 | 决策 |
|---|---|
| D6 | 驱动支持 PostgreSQL **text + binary**；psql/JDBC 都要能跑基本读写 |
| D7 | 安全基线：SCRAM-SHA-256 + TLS；数据库用户用内置用户表，应用用户走 OIDC |
| D8 | 对象存储：本地文件也以对象存储封装暴露；生产 S3/OSS，使用 conditional put/versioning |
| D9 | 列式格式暂不冻结，记录 TODO，单独讨论；不阻塞 IR 主体 |
| D10 | SLO 判定机制保留，具体数值 defer；当前不做版本兼容，但保留升级机制 |

## 1. H46 驱动兼容与协议扩展

### 目标

让 psql 与至少一种 JDBC 驱动完成连接、简单查询、预处理语句、事务和取消；
类型 OID、错误码、ReadyForQuery 状态与 PostgreSQL 行为一致。

### 范围

- 类型 OID 映射：bool(16)、int2(21)、int4(23)、int8(20)、text(25)、numeric(1700)、
  timestamp(1114)、timestamptz(1184)、uuid(2950)；未映射类型回退 text；
- text + binary 两种格式都要支持；binary 只覆盖数值/布尔/text 的首批类型；
- 网关接入 `AuthStore`，不再使用 trust-only 模式；
- 扩展协议补齐 Describe/Close/Flush、命名 portal 挂起/继续、参数状态；
- 连接参数：user/database/application_name/client_encoding/search_path；
- 错误码表覆盖 H36 的 SqlState 并补 23505/40001/53300/57014（取消）。

### 测试

- `tests/pg_extended.rs`：OID/RowDescription、Describe/Close/portal 挂起、参数绑定；
- `tests/pg_gateway.rs`：TCP 网关上的 psql 风格客户端读写；
- `tests/pg_frames.rs`：协议帧/扩展消息形状；
- 手工/夜间：真实 psql 与 JDBC 驱动连接 `pg_gateway`，执行 CRUD/事务/取消（未纳入 CI）。

### 非目标

COPY、逻辑复制协议、完整 binary 类型矩阵。

## 2. H47 认证、TLS 与审计落盘

### 目标

把 H28 的 RBAC/审计与 H40 网关接起来，支持 TLS 终止和可插拔认证。

### 设计

```rust
pub trait TlsProvider {
    fn accept(&mut self, stream: TcpStream) -> Result<Box<dyn ReadWrite>, String>;
}
pub trait Authenticator {
    fn method(&self) -> AuthMethod; // Trust | Cleartext | Md5 | ScramSha256
    fn verify(&mut self, user: &str, proof: &[u8]) -> Result<AuthContext, String>;
}
pub trait AuditSink { fn record(&mut self, event: &AuditEvent) -> Result<(), String>; }
```

- `AuthContext { user, roles }` 注入 `Session`/`Rbac`；
- 数据库用户用内置用户表（SCRAM verifier）；应用用户走 OIDC，两者在会话中区分；
- TLS 可选 feature `tls`（rustls 或宿主注入），无 TLS 时明确拒绝远程明文（可配置）；
- SCRAM-SHA-256 用 RFC 测试向量，密码只存 verifier；
- 审计 sink 支持 JSONL 文件与内存实现，失败不阻塞查询但计数。

### 测试

- `tests/scram.rs`：RFC 向量、错误密码、未知用户；
- `tests/pg_scram_gateway.rs`：SCRAM 在 TCP 网关上完成认证；
- `tests/tls_handshake.rs`：rustls 自签证书握手并传输数据；
- `tests/auth_audit.rs`：允许/拒绝事件落盘、sink 失败计数；
- RBAC 角色从认证上下文注入后，拒绝路径返回 42501。

### 非目标

证书轮换、KMS、OAuth/OIDC。

## 3. H48 多节点故障注入与 Raft 联调

> 决策：Raft 采用成熟库 `raft 0.7` + `raft-proto 0.7`（与 dendro 一致），参考状态机只用于对照。

### 目标

在 H37/H41 之上加入确定性网络与节点故障模拟，验证选举、复制、快照安装、
2PC 决议与客户端重试在分区/延迟/重启下的行为。

### 设计

- `NetworkSim { links: BTreeMap<(u32,u32), Link> }`，`Link { delay_ms, drop_rate, partition }`；
- 确定性 RNG（种子）驱动丢包/延迟；消息队列按 `(deliver_at, seq)` 排序；
- `RaftCluster` 增加 `step(network)`：投递消息、触发 tick、收集响应；
- 节点重启从 `RaftSnapshot` + `MemoryRaftLog` 恢复；
- 2PC 协调者决议丢失时从 Raft committed log 重放（复用 H41）。

### 测试

- `tests/raft07.rs`：真实 `raft 0.7` 单节点 campaign/propose/apply；
- `tests/raft_network.rs`：分区后不双 leader、恢复后追赶；
- `tests/raft_state.rs` / `tests/raft_persistence.rs`：状态机与重启恢复；
- `tests/cluster.rs`：确定性网络下的集群行为。

### 非目标

真实跨机房网络、动态成员联合共识（joint consensus）。

## 4. H49 对象存储适配与恢复

### 目标

让 `Disk` trait 支持对象存储语义，并在 multipart/重试/缓存下保持与本地文件一致的恢复保证。

### 设计

```rust
pub struct ObjectDisk<C: ObjectClient> { client: C, cache: Option<PathBuf>, prefix: String }
pub trait ObjectClient {
    fn put(&mut self, key: &str, bytes: &[u8]) -> Result<String, IoError>; // ETag
    fn get(&self, key: &str) -> Result<Vec<u8>, IoError>;
    fn delete(&mut self, key: &str) -> Result<(), IoError>;
    fn list(&self, prefix: &str) -> Result<Vec<String>, IoError>;
}
```

- 本地文件模式也通过 `LocalObjectClient` 暴露同一 `ObjectClient` 接口，`ObjectDisk` 不区分本地/远端；
- FileId → `prefix/seg-<id>` / `wal-<id>` / `manifest-<gen>`；
- 大 segment 用 multipart（part size 可配），完成后校验 ETag/checksum；
- 重试带指数退避（复用 H18 RetryPolicy），幂等 key；
- manifest 用版本化指针 + **conditional put**（S3/OSS 语义）原子切换；
- WAL 使用分段对象，避免整对象读改写；本地缓存热 segment，缺失时回源。

### 拆解（4 个子阶段）

#### H49.1 契约与基础 ObjectDisk

- `ObjectClient` trait：`put/get/delete/list/head`，`ObjectMeta { etag, size }`；
- `MemoryObjectClient` 支持故障注入（失败次数、ETag 篡改、延迟）；
- `ObjectDisk` 实现 `Disk`：FileId → `prefix/<kind>-<id>`，整对象读写、删除；
- 写入返回 ETag，读取校验 ETag/checksum，不匹配返回 `CorruptObject`。

验收：`tests/object_store.rs`（put/get/delete/list、缺失 key、校验失败、FileId 映射）。

#### H49.2 Multipart 与大对象

- `MultipartUpload { upload_id, parts }` 状态机：`begin/upload_part/complete/abort`；
- 大 segment 按 `part_size` 分片，记录 part ETag；
- 失败后可 `resume(upload_id)`，重复上传同一 part 幂等；
- abort 清理未完成分片；complete 校验 part 列表连续。

验收：`tests/object_multipart.rs`（3 片完成、abort、断点续传、缺片失败、part 校验失败）。

#### H49.3 Manifest 原子指针与缓存

- `ManifestPointer { generation, key }` 作为单独小对象；
- 写新 manifest = put 新对象 → put 指针（带 generation），读时校验 generation 与对象 checksum；
- 指针损坏/指向缺失对象时回退上一代；
- `ObjectDisk` 读穿缓存：容量、LRU 淘汰、写入失效；缓存缺失回源。

验收：`tests/object_manifest.rs`、`tests/object_cache.rs`（指针回退、缓存命中/淘汰/失效、代际切换）。

#### H49.4 重试、故障注入与恢复验收

- 复用 H18 `RetryPolicy`，仅对可重试错误（超时/5xx/校验暂态）重试；
- 指数退避 + 抖动，幂等 key/part 上传；
- 与 `FileBackend` 共用 crash 矩阵：对象存储写失败、multipart 中断、指针回退、缓存丢失；
- 恢复后与本地文件后端结果一致（提交前缀、manifest、commit/segment 日志）；
- 暴露重试/失败计数指标，供 H51 使用。

验收：`tests/object_retry.rs`、`tests/object_recovery.rs`（瞬时失败恢复、永久失败快速失败、
中断 multipart、指针回退、与本地后端等价）。

依赖顺序：H49.1 → H49.2 → H49.3 → H49.4；H49.3 可与 H49.2 并行。

### 非目标

具体云厂商 SDK、跨区域复制、生命周期策略。

## 5. H50 列式 segment 与扫描（暂缓冻结）

> 决策：列存格式保持开放，单独讨论；本阶段只保留参考实现，不作为 IR 主体依赖。

### 目标

把 H42 的行式 `SegmentPayload` 升级为列式块，供分析扫描与索引构建共用，并保持
与现有序存路径的兼容读取。

### 格式 v1

```text
segment header: magic | version | rows | columns | schema | checksum
column chunk:   type | encoding | null_bitmap | values | zone_map(min/max/null_count)
block footer:   column offsets | row group index | block checksum
```

- 编码：plain / dictionary / RLE；null bitmap 单独存；
- zone map 供 filter 跳过；block 级 checksum；
- 旧行式 payload 通过 version 兼容读取（回退路径）；
- `ColumnarScan` 输出 `Chunk`，与 H23 向量化算子对接。

### 测试

- `tests/columnar.rs`：编码往返、null bitmap、zone map 与扫描回退；
- `tests/arrow_chunk.rs`：列式 chunk 投影/过滤；
- 1e8 行构建内存/耗时纳入 H51 基准（未固定数值）。

### 非目标

压缩算法（LZ4/Zstd）、SIMD 解码。

## 6. H51 SLO 固化与持续基准（判定机制保留，数值 defer）

### 目标

把 H35/H45 的指标变成可执行的 CI 门禁与固定基线，覆盖 TP/AP/流式/恢复/压缩。

### 设计

- `bench/slo.json`：目标值、允许回归、数据集、机器类别；
- `scripts/bench_ci.sh`：构建 → 运行 `htap-bench` 三次取中位数 → 比较基线 → 输出报告；
- 基线文件按机器类别存放，缺失时只报告不失败；
- 指标：TP p99、AP p95、恢复时间、compaction lag、内存峰值；
- 失败输出可读 diff 与最近 10 次趋势。

### 测试

- `tests/slo_config.rs`：配置解析、缺失基线、阈值判定；
- `tests/bench_report.rs`：报告生成与回归/改善/持平分类；
- `tests/ops_slo.rs`：SLO 指标与观测钩子；
- CI 已接入 `.github/workflows/ci.yml`（测试 + 生成物校验 + 离线作业）；
  具体 SLO 数值与固定 runner 基线仍 defer。

### 非目标

云端弹性基准、跨机型绝对排名。

## 7. 实施顺序

```text
H46 驱动兼容 ── H47 认证/TLS
H48 故障注入（依赖 H41）
H49 对象存储（依赖 H42）
H50 列式 segment（依赖 H42/H39）
H51 SLO 固化（依赖 H35/H45）
```

建议：先 H46 + H47（可连接、可认证），再 H48 + H49（可靠、可落对象存储），
最后 H50 + H51（分析格式与持续度量）。

## 8. 模块与文件落点

| 阶段 | 新增 | 扩展 | 测试 |
|---|---|---|---|
| H46 | `src/pg/types.rs`、`src/pg/extended.rs` | `src/pg.rs` | `pg_types`、`pg_extended` |
| H47 | `src/auth.rs`、`src/tls.rs`（feature） | `src/security.rs`、`src/pg.rs` | `auth_scram`、`tls_gateway`、`audit_sink` |
| H48 | `src/net_sim.rs` | `src/raft.rs` | `raft_network`、`raft_snapshot_install`、`raft_soak` |
| H49 | `src/object_disk.rs` | `src/disk.rs`、`src/file_backend.rs` | `object_disk`、`object_recovery` |
| H50 | `src/columnar.rs` | `src/file_backend.rs`、`src/vector.rs` | `columnar_format`、`columnar_scan` |
| H51 | `bench/slo.json`、`scripts/bench_ci.sh` | `src/bench.rs`、`src/slo.rs` | `slo_config`、`bench_trend` |

## 9. 风险

| 风险 | 缓解 |
|---|---|
| TLS/SCRAM 引入依赖与许可证审查 | 可选 feature + host provider；先测试向量 |
| 对象存储延迟破坏恢复时间 | 本地缓存 + 并行 multipart + 恢复基准 |
| 列式格式过早冻结 | v1 带 version/encoding，旧行式兼容读取 |
| 故障注入测试不稳定 | 固定种子、确定性调度、只断言不变量 |
| SLO 受机器噪声影响 | 固定 runner 类、三次中位数、相对基线 |
