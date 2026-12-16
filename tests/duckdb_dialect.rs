//! DuckDB dialect op family: registration, channel, verifier attrs and
//! capability coverage for the SLT(Duck) bridge.

use std::collections::BTreeMap;

use dendro_ir::channel::{channel_of_op, Channel, Dialect};
use dendro_ir::legalize::{legalize, MigrationPolicy};
use dendro_ir::{verify, Attr, Module, Portability, Type};

fn expr() -> Type {
    Type::Other("expr".to_string())
}

fn module_with_tree() -> Module {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], expr());
    let (_, tok) = module.add_op(
        entry,
        "duckdb.token",
        vec![],
        vec![expr()],
        BTreeMap::from([
            ("kind".into(), Attr::Str("keyword".into())),
            ("text".into(), Attr::Str("SELECT".into())),
        ]),
        vec![],
    );
    let (_, rule) = module.add_op(
        entry,
        "duckdb.rule",
        vec![tok[0]],
        vec![expr()],
        BTreeMap::from([("rule".into(), Attr::Str("SelectClause".into()))]),
        vec![],
    );
    let (_, trivia) = module.add_op(
        entry,
        "duckdb.trivia",
        vec![],
        vec![expr()],
        BTreeMap::from([
            ("kind".into(), Attr::Str("line_dash".into())),
            ("text".into(), Attr::Str("-- lead".into())),
            ("before_token".into(), Attr::Int(0)),
        ]),
        vec![],
    );
    let _ = trivia;
    module.add_op(entry, "std.return", vec![rule[0]], vec![], BTreeMap::new(), vec![]);
    module
}

#[test]
fn duckdb_ops_are_registered_dialect_channel() {
    for name in [
        "duckdb.rule",
        "duckdb.token",
        "duckdb.trivia",
        "duckdb.qualify",
        "duckdb.pivot",
        "duckdb.unpivot",
        "duckdb.star",
        "duckdb.option",
        "duckdb.try_cast",
        "duckdb.interval",
        "duckdb.list_literal",
        "duckdb.struct_literal",
        "duckdb.map_literal",
        "duckdb.lambda",
    ] {
        let info = dendro_ir::lookup_op(name).unwrap_or_else(|| panic!("{name} registered"));
        assert_eq!(info.portability, Portability::Dialect("duckdb"), "{name}");
        assert_eq!(channel_of_op(name).unwrap(), Channel::Dialect(Dialect::Duckdb));
    }
    assert_eq!(Dialect::Duckdb.name(), "duckdb");
    assert_eq!(Dialect::from_name("duckdb"), Some(Dialect::Duckdb));
}

#[test]
fn duckdb_tree_ir_verifies_and_validates_attrs() {
    let module = module_with_tree();
    verify(&module).expect("duckdb tree module verifies");

    let mut bad = module_with_tree();
    let op = bad.ops.iter_mut().find(|op| op.name == "duckdb.token").unwrap();
    op.attrs.insert("kind".into(), Attr::Str("bogus".into()));
    let errors = verify(&bad).expect_err("bad token kind rejected");
    assert!(errors.iter().any(|e| e.message.contains("duckdb.token needs kind")), "{errors:?}");

    let mut bad = module_with_tree();
    let op = bad.ops.iter_mut().find(|op| op.name == "duckdb.trivia").unwrap();
    op.attrs.insert("before_token".into(), Attr::Int(-1));
    let errors = verify(&bad).expect_err("negative anchor rejected");
    assert!(errors.iter().any(|e| e.message.contains("before_token")), "{errors:?}");
}

#[test]
fn duckdb_target_has_native_rows_for_every_duckdb_op() {
    let target = dendro_ir::lookup_target("duckdb-2.0.1").expect("duckdb target");
    for op in dendro_ir::ops().iter().filter(|op| op.name.starts_with("duckdb.")) {
        assert_eq!(
            target.capability(op.name),
            Some(dendro_ir::caps::Support::Native),
            "{} capability",
            op.name
        );
    }
    let module = module_with_tree();
    let report = legalize(&module, "duckdb-2.0.1", MigrationPolicy::default())
        .expect("duckdb legalize");
    assert!(report.native.iter().any(|step| step.op == "duckdb.rule"));
}
