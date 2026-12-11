# dendro-tblgen

Minimal build-time generator: real TableGen (classes, inheritance, `let`, `dag`,
anonymous records) -> `llvm-tblgen --dump-json` -> Rust schema.

This is the first closed loop of the IR expression plan.  It has two targets:

- `--target standalone` (default): self-contained schema in
  `out/ops.example.gen.rs`.
- `--target dendro-ir`: emits the runtime registry shape compiled against
  `dendro_ir::ops::{OpInfo, Port, AttrInfo, RegionInfo, Constraint,
  Portability, Trait}`.  This target requires an explicit `--out`.

The old `regen-ops` still drives `ops_gen.rs`; the single runtime schema is
`src/schema_std_gen.rs` (generated from `std.td`).

## Run

```sh
# regenerate out/ops.example.gen.rs from ops.example.td
cargo run -p dendro-tblgen

# std dialect schema (standalone and runtime registry)
cargo run -p dendro-tblgen -- --td std.td --out out/std.gen.rs
cargo run -p dendro-tblgen -- --td std.td --target dendro-ir --out ../../src/schema_std_gen.rs

# CI gate: fail if the committed output is stale
cargo run -p dendro-tblgen -- --check

# full closed-loop tests (JSON fixture -> Rust, plus llvm-tblgen equality)
cargo test -p dendro-tblgen
```

The generator invokes `llvm-tblgen` from `PATH`; override with
`LLVM_TBLGEN=/path/to/llvm-tblgen` or `--tblgen`.

## Files

- `base.td` — ODS-like base classes (`Op`, `Type`, `Attr`, `Trait`,
  `Variadic`, `ListAttr`, `region`, `successor`).
- `ops.example.td` — four ops exercising operands, variadic types, typed
  attrs, list attrs, and a region.
- `std.td` — semantic std dialect (44 ops; see
  `docs/DESIGN-ir-std.md`).
- `fixtures/ops.example.json` — checked-in `llvm-tblgen --dump-json` output;
  the pure-Rust test does not need LLVM.
- `out/ops.example.gen.rs` — checked-in standalone schema; `--check` compares
  bytes.
- `../../src/schema_std_gen.rs` — checked-in `dendro-ir` runtime schema for
  the std dialect, compiled by `dendro-ir` and exercised by `tests/std_schema.rs`
  plus the closed-loop regeneration test.

## Relation to `tblgen` crate

`tblgen` (tblgen-rs) wraps the same LLVM TableGen C++ front-end and exposes a
`RecordKeeper` API.  It is the preferred API when the crate can be fetched and
LLVM dev libraries are available (`TABLEGEN_210_PREFIX=/usr/lib/llvm-21`).
The current CLI uses `llvm-tblgen --dump-json` to stay zero-FFI; both consume
the same records.  Switching the CLI to `tblgen` should not change the emitted
Rust shape.

See `docs/DESIGN-ir-expression.md` for the architecture and migration plan.