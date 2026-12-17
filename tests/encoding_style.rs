//! Source-encoding style IR (`std.encoding_style`) and fallback syntax nodes:
//! verifier, anti-raw-replay check and nanopass strip.

use std::collections::BTreeMap;

use dendro_ir::encoding::{encoding_style_op, strip_encoding_style};
use dendro_ir::{verify, Attr, Module, Type, ValueId};

fn expr() -> Type {
    Type::Other("expr".to_string())
}

fn style_attrs(strategy: &str) -> BTreeMap<String, Attr> {
    BTreeMap::from([
        ("dialect".into(), Attr::Str("pg".into())),
        ("profile".into(), Attr::Str("default".into())),
        ("strategy".into(), Attr::Str(strategy.into())),
        ("chunk_count".into(), Attr::Int(3)),
        ("chunk.0.kind".into(), Attr::Str("word".into())),
        ("chunk.0.text".into(), Attr::Str("SELECT".into())),
        ("chunk.1.kind".into(), Attr::Str("space".into())),
        ("chunk.1.text".into(), Attr::Str(" ".into())),
        ("chunk.2.kind".into(), Attr::Str("number".into())),
        ("chunk.2.text".into(), Attr::Str("1".into())),
    ])
}

fn module_with_style() -> (Module, ValueId) {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("query", vec![], expr());
    let (_, token) = module.add_op(
        entry,
        "std.syntax_token",
        vec![],
        vec![expr()],
        BTreeMap::from([
            ("kind".into(), Attr::Str("word".into())),
            ("text".into(), Attr::Str("SELECT".into())),
        ]),
        vec![],
    );
    let (_, root) = module.add_op(
        entry,
        "std.syntax_node",
        vec![token[0]],
        vec![expr()],
        BTreeMap::from([("kind".into(), Attr::Str("statement".into()))]),
        vec![],
    );
    let (_, wrapped) = module.add_op(
        entry,
        "std.encoding_style",
        vec![root[0]],
        vec![expr()],
        style_attrs("byte2byte"),
        vec![],
    );
    module.add_op(
        entry,
        "std.return",
        vec![wrapped[0]],
        vec![],
        BTreeMap::new(),
        vec![],
    );
    (module, wrapped[0])
}

#[test]
fn encoding_style_verifies_and_strips_in_one_step() {
    let (mut module, root) = module_with_style();
    verify(&module).expect("encoding style module verifies");
    assert!(encoding_style_op(&module, root).is_some());

    let stripped = strip_encoding_style(&mut module, root).expect("strip");
    verify(&module).expect("stripped module verifies");
    assert!(
        !module.ops.iter().any(|op| op.name == "std.encoding_style"),
        "style op and dead values must be completely removed"
    );
    assert!(match module.value_type(stripped) {
        Type::Other(name) => name == "expr",
        _ => false,
    });
    assert!(module.ops.iter().any(|op| op.name == "std.syntax_node"));
    assert!(module.ops.iter().any(|op| op.name == "std.return"));
}

#[test]
fn encoding_style_rejects_invalid_chunks_and_raw_sql_replay() {
    let (mut module, _root) = module_with_style();
    let op = module
        .ops
        .iter_mut()
        .find(|op| op.name == "std.encoding_style")
        .unwrap();
    op.attrs.insert("chunk.0.kind".into(), Attr::Str("bogus".into()));
    let errors = verify(&module).expect_err("invalid chunk kind rejected");
    assert!(errors.iter().any(|e| e.message.contains("invalid chunk.0.kind")), "{errors:?}");

    let (mut module, _) = module_with_style();
    let op = module
        .ops
        .iter_mut()
        .find(|op| op.name == "std.syntax_node")
        .unwrap();
    op.attrs.insert("raw_sql".into(), Attr::Str("SELECT 1".into()));
    let errors = verify(&module).expect_err("raw_sql replay attribute rejected");
    assert!(errors.iter().any(|e| e.message.contains("raw_sql replay")), "{errors:?}");

    let (mut module, _) = module_with_style();
    let op = module
        .ops
        .iter_mut()
        .find(|op| op.name == "std.encoding_style")
        .unwrap();
    op.attrs.insert("strategy".into(), Attr::Str("unknown".into()));
    let errors = verify(&module).expect_err("invalid strategy rejected");
    assert!(errors.iter().any(|e| e.message.contains("strategy must be")), "{errors:?}");
}

#[test]
fn style_and_syntax_ops_are_native_for_all_targets() {
    for target in ["pg-16", "mysql-8.0", "sqlite-3.50", "duckdb-2.0.1"] {
        let target = dendro_ir::lookup_target(target).expect("target");
        for op in ["std.encoding_style", "std.syntax_node", "std.syntax_token"] {
            assert_eq!(
                target.capability(op),
                Some(dendro_ir::Support::Native),
                "{target} {op}"
            );
        }
    }
}
