//! Dendro IR v2: MLIR/LLVM-style SSA core for SQL.
//!
//! Independent, IO-free crate.  It does not depend on dendro-sql, dendro-core,
//! dendro-parse or sqlparser; the dependency arrow is
//! `dialect AST -> dendro-sql lowering -> dendro-ir`.
//!
//! Design and migration plan: `docs/DESIGN-ir-v2-ssa.md`.

pub mod adaptive;
pub mod api_projection;
pub mod analyze;
pub mod arrow_chunk;
pub mod auth;
pub mod bench;
pub mod bitcode;
pub mod branch;
pub mod caps;
pub mod catalog_ir;
pub mod cascades;
pub mod cascades_rules;
pub mod channel;
pub mod cluster;
pub mod compat;
pub mod columnar;
pub mod connectors;
pub mod cost;
pub mod crypto;
pub mod encoding;
pub mod exchange;
pub mod disk;
pub mod exec_plan;
pub mod fault;
pub mod feedback;
pub mod file_backend;
pub mod flow;
pub mod hll;
mod caps_gen;
pub mod lease;
pub mod legalize;
pub mod index_file;
pub mod index_maint;
pub mod import_export_job;
pub mod index_store;
pub mod lifecycle;
pub mod memo;
pub mod lower;
pub mod parallel;
pub mod meta;
pub mod model;
pub mod mvcc;
pub mod net_sim;
pub mod observe;
pub mod object_store;
pub mod ops;
mod ops_gen;
pub mod pass;
pub mod payload;
pub mod pg;
pub mod plan_cache;
pub mod plan_key;
pub mod protocol;
pub mod query_governance;
pub mod plan_passes;
pub mod policy;
pub mod raft;
pub mod raft07;
pub mod rbac;
pub mod rls;
pub mod runbook;
pub mod replication;
pub mod session;
pub mod shuffle;
pub mod slo;
pub mod storage;
pub mod stream_exec;
pub mod stream_state;
pub mod streaming;
pub mod scalar;
pub mod schedule;
pub mod scram;
pub mod security;
pub mod search;
pub mod semantic;
pub mod semantic_index;
pub mod schema_std_gen;
pub mod telemetry;
pub mod tls;
pub mod text;
pub mod txn;
pub mod txn_protocol;
pub mod typesys;
pub mod verify;
pub mod vector;
pub mod vm;
pub mod wal;
pub mod wire;
pub mod window;
pub mod workload;

pub use caps::{lookup_target, LossKind, Support, TargetProfile};
pub use channel::{channel_of_op, check_channel, Channel, Dialect};
pub use compat::{compatible, Compatibility};
pub use encoding::strip_encoding_style;
pub use legalize::{
    legalize, legalize_apply, HintDisposition, HintFallback, LegalizeError, MigrationError,
    MigrationPolicy, MigrationReport, MigrationStep, OnIncompatible,
};
pub use model::{
    Attr, Block, BlockId, ColumnType, FuncId, Function, Module, OpId, Operation, Region, RegionId,
    RelType, Span, Type, Value, ValueDef, ValueId,
};
pub use ops::{
    lookup_op, ops, AttrInfo, AttrKind, Constraint, OpInfo, Port, Portability, RegionInfo, Trait,
};
pub use pass::{Pass, PassManager, PassManagerError};
pub use verify::{verify, VerifyError};

/// Convenience type used by builders/parsers; not a stable wire format.
pub type Result<T> = std::result::Result<T, String>;