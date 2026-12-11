# 依赖供应策略（A8）

- 决策日期：2026-12-11
- 适用：`dendro-ir` 的 `vendor/`、`Cargo.toml` path 依赖与 `[patch.crates-io]`
- 机器清单：[`../vendor/MANIFEST.md`](../vendor/MANIFEST.md)
- 校验：`scripts/check-vendor.sh`、`tests/vendor_manifest.rs`

## 决策

采用**混合 vendor**，不做全量 `cargo vendor`：

- 只把离线关键 crate（raft/raft-proto/rustls/rustls-pemfile/pin-project-lite）
  以 path 依赖入库，保证在无网络/无 crates.io 缓存时仍可构建核心功能；
- 其余 registry 依赖由 `Cargo.lock` 锁定，CI 通过 `cargo fetch --locked`
  预热缓存后执行 `cargo test --locked --offline`；
- 全量 `cargo vendor` 在本仓库实测约 **316 MB / 170 crates**（2026-12-11），
  不适合作为源码库长期提交，因此不采用。

## 规则

1. **锁定**：所有 registry 依赖必须通过 `Cargo.lock` 固定；CI 使用 `--locked`。
2. **来源**：`vendor/MANIFEST.md` 必须记录 name/version/path/source/license/kind。
3. **stub 显式**：`fail`、`aws-lc-fips-sys` 是本地 stub，必须在清单中标注原因；
   禁止新增无说明的 `[patch.crates-io]`。
4. **升级**：升级 vendored crate = 更新 `Cargo.toml`/`Cargo.lock`、重新生成
   `vendor/`、刷新清单、跑全量测试。责任人：仓库 maintainer。
5. **CVE 响应**：收到 vendored crate 的安全公告时，按上一条流程升级；
   无法立即升级时在 `vendor/MANIFEST.md` 与 release note 中记录风险窗口。

## 复现

```sh
# 校验 path 依赖、清单、许可证文件与离线 metadata
bash scripts/check-vendor.sh

# 需要升级时：按清单从 crates.io 重新下载并校验 sha256
bash scripts/sync-vendor.sh

# CI/本地离线构建（先预热缓存）
cargo fetch --locked
cargo test --locked --offline
```

`scripts/sync-vendor.sh` 从 `static.crates.io` 下载精确版本 tarball，使用
crates.io API 返回的 sha256 校验后替换对应目录；stub 不在同步范围内，必须
人工审查。

## 已知边界

- `rustls` 使用 `ring` 后端，`aws-lc-fips-sys` stub 不参与 TLS 实现；
- `raft-proto` 上游 tarball 未附 LICENSE 文件，许可证以 crates.io 元数据为准；
- 全量离线 CI 依赖 GitHub Actions 的 `~/.cargo` 缓存；缓存缺失时先
  `cargo fetch --locked`。这是对“316 MB 不入库”的明确取舍。
