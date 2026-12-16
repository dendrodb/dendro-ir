//! `std.comment`: structured source trivia encoded as a type-preserving IR wrapper.

use std::collections::BTreeMap;

use dendro_ir::legalize::{legalize, MigrationPolicy};
use dendro_ir::{verify, Attr, Module, Type};

fn plan() -> Type {
    Type::Other("plan".to_string())
}

fn attrs(kind: &str, text: &str, placement: &str) -> BTreeMap<String, Attr> {
    BTreeMap::from([
        ("kind".to_string(), Attr::Str(kind.to_string())),
        ("text".to_string(), Attr::Str(text.to_string())),
        ("placement".to_string(), Attr::Str(placement.to_string())),
    ])
}

fn module_with_comment() -> Module {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan());
    let (_values, values) = module.add_op(
        entry,
        "std.values",
        vec![],
        vec![plan()],
        BTreeMap::new(),
        vec![],
    );
    let (_, comment) = module.add_op(
        entry,
        "std.comment",
        vec![values[0]],
        vec![plan()],
        attrs("line_dash", "-- leading comment", "before"),
        vec![],
    );
    module.add_op(
        entry,
        "std.return",
        vec![comment[0]],
        vec![],
        BTreeMap::new(),
        vec![],
    );
    module
}

#[test]
fn comment_is_a_typed_standard_op_and_verifies() {
    let module = module_with_comment();
    verify(&module).expect("std.comment wrapper verifies");
    let info = dendro_ir::lookup_op("std.comment").expect("registered");
    assert_eq!(info.portability, dendro_ir::Portability::Standard);
    assert_eq!(dendro_ir::OpInfo::arity(info.operands), (1, 1));
    assert_eq!(dendro_ir::OpInfo::arity(info.results), (1, 1));
}

#[test]
fn comment_requires_type_preserving_wrapper_and_valid_attrs() {
    let mut module = module_with_comment();
    // Swap the comment result type to !i64: must fail preserved-type check.
    let comment_op = module
        .ops
        .iter_mut()
        .find(|op| op.name == "std.comment")
        .expect("comment");
    let result = comment_op.results[0];
    module.values[result.0 as usize].ty = Type::I64;
    let errors = verify(&module).expect_err("type change must be rejected");
    assert!(errors.iter().any(|e| e.message.contains("preserve its input type")), "{errors:?}");

    let mut module = module_with_comment();
    let comment_op = module
        .ops
        .iter_mut()
        .find(|op| op.name == "std.comment")
        .expect("comment");
    comment_op.attrs.insert("kind".into(), Attr::Str("unknown".into()));
    let errors = verify(&module).expect_err("invalid kind must be rejected");
    assert!(errors.iter().any(|e| e.message.contains("needs kind")), "{errors:?}");
}

#[test]
fn comment_is_native_for_all_targets() {
    let module = module_with_comment();
    for target in ["pg-16", "mysql-8.0", "sqlite-3.50", "duckdb-2.0.1"] {
        let report = legalize(&module, target, MigrationPolicy::default())
            .unwrap_or_else(|e| panic!("legalize {target}: {e}"));
        assert!(report.native.iter().any(|step| step.op == "std.comment"));
    }
}
