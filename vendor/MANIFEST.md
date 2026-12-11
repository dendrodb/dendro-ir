# Vendored dependency manifest

Machine-checked by `tests/vendor_manifest.rs` and `scripts/check-vendor.sh`.
Policy and upgrade procedure: [`../docs/DEPENDENCIES.md`](../docs/DEPENDENCIES.md).

| name | version | path | source | license | kind | notes |
|---|---|---|---|---|---|---|
| raft | 0.7.0 | vendor/raft-0.7.0 | crates.io | MIT OR Apache-2.0 | vendored | upstream tarball |
| raft-proto | 0.7.0 | vendor/raft-proto-0.7.0 | crates.io | MIT OR Apache-2.0 | vendored | upstream tarball; no LICENSE file shipped, license per crates.io metadata |
| rustls | 0.23.47 | vendor/rustls-0.23.47 | crates.io | Apache-2.0 OR ISC OR MIT | vendored | ring backend, no aws-lc build |
| rustls-pemfile | 2.2.0 | vendor/rustls-pemfile-2.2.0 | crates.io | Apache-2.0 OR ISC OR MIT | vendored | PEM parsing |
| pin-project-lite | 0.2.18 | vendor/pin-project-lite-0.2.18 | crates.io | Apache-2.0 OR MIT | vendored | `[patch.crates-io]` pin for offline builds |
| fail | 0.4.0 | vendor/fail | local | Apache-2.0 | stub | optional trait/type surface only; no behavior is implemented |
| aws-lc-fips-sys | 0.14.2 | vendor/aws-lc-fips-sys | local | Apache-2.0 | stub | satisfies rustls optional dependency; rustls is configured with `ring`, so this stub is never used |
