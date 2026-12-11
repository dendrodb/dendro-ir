include!("../out/ops.example.gen.rs");

#[test]
fn generated_registry_has_expected_ops() {
    let names: Vec<&str> = OPS.iter().map(|op| op.name).collect();
    assert_eq!(
        names,
        [
            "dendro.aggregate",
            "dendro.field",
            "dendro.filter",
            "dendro.recursive_cte",
        ]
    );
}

#[test]
fn aggregate_keeps_operands_attrs_and_variadic_shape() {
    let op = OPS.iter().find(|op| op.name == "dendro.aggregate").unwrap();
    assert_eq!(op.operands.len(), 2);
    assert_eq!(op.operands[1].name, "exprs");
    match &op.operands[1].constraint {
        Constraint::Variadic(inner) => {
            assert!(matches!(**inner, Constraint::Type("scalar")));
        }
        other => panic!("expected Variadic(Scalar), got {other:?}"),
    }
    assert_eq!(op.attrs.len(), 2);
    match &op.attrs[1].kind {
        AttrKind::List(inner) => {
            assert!(matches!(**inner, AttrKind::Atom("agg_spec")));
        }
        other => panic!("expected List(agg_spec), got {other:?}"),
    }
}

#[test]
fn recursive_cte_has_a_region() {
    let op = OPS
        .iter()
        .find(|op| op.name == "dendro.recursive_cte")
        .unwrap();
    assert_eq!(op.regions.len(), 1);
    assert_eq!(op.regions[0].name, "step");
    assert_eq!(op.regions[0].kind, "AnyRegion");
    assert!(op.traits.contains(&"Region"));
}

#[test]
fn fixture_regenerates_byte_for_byte() {
    let json = include_str!("../fixtures/ops.example.json");
    let schema = dendro_tblgen::parse_schema(json).expect("fixture parses");
    let rendered = dendro_tblgen::render(&schema, "ops.example.td");
    assert_eq!(rendered, include_str!("../out/ops.example.gen.rs"));
}

#[test]
fn llvm_tblgen_matches_fixture_when_available() {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let output = std::process::Command::new("llvm-tblgen")
        .current_dir(manifest)
        .args(["-I", ".", "-dump-json", "ops.example.td"])
        .output();
    let Ok(output) = output else {
        eprintln!("skipping: llvm-tblgen not found");
        return;
    };
    if !output.status.success() {
        eprintln!(
            "skipping: llvm-tblgen failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let json = String::from_utf8(output.stdout).expect("UTF-8 JSON");
    assert_eq!(json, include_str!("../fixtures/ops.example.json"));
}

#[test]
fn cli_check_is_clean_when_available() {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let probe = std::process::Command::new("llvm-tblgen")
        .arg("--version")
        .output();
    if probe.is_err() {
        eprintln!("skipping: llvm-tblgen not found");
        return;
    }
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_dendro-tblgen"))
        .current_dir(manifest)
        .arg("--check")
        .output()
        .expect("run dendro-tblgen --check");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn std_fixture_regenerates_standalone_byte_for_byte() {
    let json = include_str!("../fixtures/std.json");
    let schema = dendro_tblgen::parse_schema(json).expect("std fixture parses");
    let rendered = dendro_tblgen::render(&schema, "tools/tblgen/std.td");
    assert_eq!(rendered, include_str!("../out/std.gen.rs"));
}

#[test]
fn std_fixture_regenerates_dendro_ir_byte_for_byte() {
    let json = include_str!("../fixtures/std.json");
    let schema = dendro_tblgen::parse_schema(json).expect("std fixture parses");
    let rendered =
        dendro_tblgen::render_dendro_ir(&schema, "tools/tblgen/std.td").expect("dendro-ir render");
    assert_eq!(rendered, include_str!("../../../src/schema_std_gen.rs"));
}
