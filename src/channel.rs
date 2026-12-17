//! IR-level emission channels: `std.*` vs database-specific `<dialect>.*`.
//!
//! Dendro IR is MLIR-style: dialect-specific parsers remain separate, but all
//! lowerings emit into the same SSA module.  SQL-standard constructs live in
//! the **standard channel** (`std.*` ops, `Portability::Standard | Portable`);
//! database-specific constructs live in the **dialect channel**
//! (`pg.*` / `mysql.*` / `sqlite.*` / `duckdb.*` ops,
//! `Portability::Dialect(<name>)`) and are rewritten only by legalization.
//!
//! The channel vocabulary and validation are defined here in the IR crate so
//! every frontend author shares one contract instead of re-declaring dialect
//! names/namespaces.  Lowerings call [`check_channel`] before emitting an op.

use crate::ops::{lookup_op, Portability};

/// Source/target dialect identity for the dialect channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dialect {
    Pg,
    Mysql,
    Sqlite,
    Duckdb,
}

impl Dialect {
    /// Canonical dialect name (also the op-name namespace prefix and the
    /// `Portability::Dialect(<name>)` spelling).
    pub const fn name(self) -> &'static str {
        match self {
            Dialect::Pg => "pg",
            Dialect::Mysql => "mysql",
            Dialect::Sqlite => "sqlite",
            Dialect::Duckdb => "duckdb",
        }
    }

    /// Op-name namespace prefix (`pg.` / `mysql.` / `sqlite.` / `duckdb.`).
    pub const fn op_prefix(self) -> &'static str {
        self.name()
    }

    /// Resolve a dialect name (`"pg"` / `"mysql"` / `"sqlite"` / `"duckdb"`).
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "pg" => Some(Dialect::Pg),
            "mysql" => Some(Dialect::Mysql),
            "sqlite" => Some(Dialect::Sqlite),
            "duckdb" => Some(Dialect::Duckdb),
            _ => None,
        }
    }
}

impl core::fmt::Display for Dialect {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.name())
    }
}

/// Emission channel of an op.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Channel {
    /// SQL-standard core/portable ops (`std.*`).
    Standard,
    /// Database-specific ops (`pg.*` / `mysql.*` / `sqlite.*` / `duckdb.*`).
    Dialect(Dialect),
}

impl Channel {
    /// Dialect identity when this is a dialect channel.
    pub const fn dialect(self) -> Option<Dialect> {
        match self {
            Channel::Standard => None,
            Channel::Dialect(dialect) => Some(dialect),
        }
    }
}

/// Classify a registered op into its channel.
///
/// `std.*` ops with non-dialect portability are standard-channel ops; ops
/// with `Portability::Dialect(<name>)` map to that known dialect.  A mismatch
/// between prefix and portability, an unknown dialect spelling, or an
/// unregistered op is an error.
pub fn channel_of_op(op_name: &str) -> crate::Result<Channel> {
    let info = lookup_op(op_name).ok_or_else(|| {
        format!(
            "IR op `{op_name}` is not registered in dendro-ir ops/*.td; add its definition before emitting it"
        )
    })?;
    match info.portability {
        Portability::Dialect(name) => {
            let dialect = Dialect::from_name(name).ok_or_else(|| {
                format!(
                    "IR op `{op_name}` declares unknown dialect portability `dialect:{name}`"
                )
            })?;
            let expected = format!("{}.", dialect.op_prefix());
            if !op_name.starts_with(&expected) {
                return Err(format!(
                    "IR op `{op_name}` declares `dialect:{name}` but does not use namespace `{expected}`"
                ));
            }
            Ok(Channel::Dialect(dialect))
        }
        _ if op_name.starts_with("std.") => Ok(Channel::Standard),
        _ => Err(format!(
            "IR op `{op_name}` is neither a `std.*` op nor a registered dialect op"
        )),
    }
}

/// Verify that `op_name` is registered and belongs to `channel`.
///
/// The standard channel only accepts `std.*` ops that are not dialect-scoped;
/// a dialect channel only accepts `<dialect>.*` ops whose registered
/// portability names the same dialect.  Unregistered ops are rejected.
pub fn check_channel(channel: Channel, op_name: &str) -> crate::Result<()> {
    let info = lookup_op(op_name).ok_or_else(|| {
        format!(
            "IR op `{op_name}` is not registered in dendro-ir ops/*.td; add its definition before emitting it"
        )
    })?;
    match channel {
        Channel::Standard => {
            if !op_name.starts_with("std.") || matches!(info.portability, Portability::Dialect(_)) {
                return Err(format!(
                    "op `{op_name}` is not a standard-channel op (standard channel only accepts registered `std.*` ops)"
                ));
            }
        }
        Channel::Dialect(dialect) => {
            let expected = format!("{}.", dialect.op_prefix());
            let portability_ok = matches!(
                info.portability,
                Portability::Dialect(name) if name == dialect.op_prefix()
            );
            if !op_name.starts_with(&expected) || !portability_ok {
                return Err(format!(
                    "op `{op_name}` is not a `{}` dialect-channel op (dialect channel requires registered `{prefix}.*` ops with portability `dialect:{prefix}`)",
                    dialect.name(),
                    prefix = dialect.op_prefix()
                ));
            }
        }
    }
    Ok(())
}
