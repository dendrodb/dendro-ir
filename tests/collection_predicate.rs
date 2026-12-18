//! IR contract for `std.collection_predicate`.

use dendro_ir::caps::{lookup_target, Support};
use dendro_ir::{AttrKind, Constraint};

#[test]
fn collection_predicate_is_registered_with_structured_attrs_and_native_caps() {
    let op = dendro_ir::lookup_op("std.collection_predicate").expect("registered");
    assert_eq!(op.operands[0].name, "keys");
    assert!(op.operands[0].variadic);
    assert_eq!(op.operands[0].constraint, Constraint::Scalar);
    assert_eq!(op.results[0].constraint, Constraint::Bool);
    let attrs: Vec<(&str, &AttrKind)> = op
        .attrs
        .iter()
        .map(|attr| (attr.name, &attr.kind))
        .collect();
    assert!(attrs.contains(&("quantifier", &AttrKind::Atom("str"))));
    assert!(attrs.contains(&("operator", &AttrKind::Atom("str"))));
    assert!(attrs.contains(&("field", &AttrKind::Atom("str"))));
    assert!(attrs.contains(&("literal_kind", &AttrKind::Atom("str"))));
    assert!(matches!(
        attrs.iter().find(|(name, _)| *name == "literal_value").map(|(_, kind)| *kind),
        Some(AttrKind::Optional(_))
    ));
    for target in ["pg-16", "mysql-8.0", "sqlite-3.50", "duckdb-2.0.1"] {
        assert_eq!(
            lookup_target(target).unwrap().capability("std.collection_predicate"),
            Some(Support::Native),
            "{target}"
        );
    }
}
