//! Single-source lock for the std dialect.
//!
//! G1 is complete: `tools/tblgen/std.td` is the only definition of `std.*`,
//! `ops/*.td` now holds just the per-dialect extensions, and `lookup_op`
//! resolves every `std.*` name through the tblgen table.  These tests fail if
//! a `std.*` op ever reappears in the legacy registry.

use std::collections::BTreeSet;

fn std_names(table: &[dendro_ir::ops::OpInfo]) -> BTreeSet<String> {
    table
        .iter()
        .map(|op| op.name.to_string())
        .filter(|name| name.starts_with("std."))
        .collect()
}

#[test]
fn execution_registry_has_no_std_ops() {
    let legacy = std_names(dendro_ir::ops::ops());
    assert!(
        legacy.is_empty(),
        "std ops must live only in tools/tblgen/std.td, found {legacy:?}"
    );
}

#[test]
fn tblgen_table_covers_the_relational_core() {
    let tblgen = std_names(dendro_ir::schema_std_gen::OPS);
    for expected in [
        "std.scan",
        "std.filter",
        "std.join",
        "std.aggregate",
        "std.project",
        "std.sort",
        "std.limit",
        "std.cte",
        "std.field",
        "std.compare",
        "std.arith",
        "std.logic",
    ] {
        assert!(tblgen.contains(expected), "missing {expected}");
    }
    assert!(tblgen.len() >= 44, "unexpectedly small std table");
}

#[test]
fn every_tblgen_std_op_resolves_through_lookup() {
    for op in dendro_ir::schema_std_gen::OPS {
        assert!(
            dendro_ir::ops::lookup_op(op.name).is_some(),
            "{} must resolve via lookup_op",
            op.name
        );
    }
}

#[test]
fn capability_tables_reference_only_registered_ops() {
    let std_ops = std_names(dendro_ir::schema_std_gen::OPS);
    for target in dendro_ir::caps::targets() {
        for capability in target.caps {
            if capability.op.starts_with("std.") {
                assert!(
                    std_ops.contains(capability.op),
                    "{} references missing std op `{}`",
                    target.id(),
                    capability.op
                );
            } else {
                assert!(
                    dendro_ir::ops::lookup_op(capability.op).is_some(),
                    "{} references unregistered op `{}`",
                    target.id(),
                    capability.op
                );
            }
        }
    }
}

#[test]
fn dialect_ops_still_resolve_from_the_legacy_registry() {
    for name in [
        "mysql.on_duplicate_key_update",
        "pg.distinct_on",
        "pg.returning",
        "sqlite.indexed_by",
    ] {
        assert!(
            dendro_ir::ops::lookup_op(name).is_some(),
            "{name} must stay registered"
        );
    }
}
