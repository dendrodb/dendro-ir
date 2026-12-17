//! Type-contract checks for H1: scalar result types, predicate validation,
//! port type enforcement and constraint metadata.

use std::collections::BTreeMap;

use dendro_ir::exec_plan::{
    ExecOp, ExecutionPlan, Fragment, FragmentId, PortRef, SinkKind, SourceKind,
};
use dendro_ir::lower::{lower, LowerOptions};
use dendro_ir::meta::{
    CheckConstraint, ForeignKey, TableConstraints, TableName, UniqueConstraint,
};
use dendro_ir::model::{Attr, Module, Type};
use dendro_ir::scalar::{ScalarProgram, ScalarStep, Value};
use dendro_ir::verify::verify;

fn plan_type() -> Type {
    Type::Other("plan".to_string())
}

fn attrs(pairs: &[(&str, Attr)]) -> BTreeMap<String, Attr> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), value.clone()))
        .collect()
}

#[test]
fn lowering_records_the_predicate_type() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values, values) =
        module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_field, field) = module.add_op(
        entry,
        "std.field",
        vec![values[0]],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(0))]),
        vec![],
    );
    let (_literal, literal) = module.add_op(
        entry,
        "std.literal",
        vec![],
        vec![Type::I64],
        attrs(&[
            ("kind", Attr::Str("int".to_string())),
            ("value", Attr::Str("5".to_string())),
        ]),
        vec![],
    );
    let (_compare, compare) = module.add_op(
        entry,
        "std.compare",
        vec![field[0], literal[0]],
        vec![Type::Bool],
        attrs(&[("op", Attr::Str(">".to_string()))]),
        vec![],
    );
    let (_filter, filtered) = module.add_op(
        entry,
        "std.filter",
        vec![values[0], compare[0]],
        vec![plan_type()],
        BTreeMap::new(),
        vec![],
    );
    module.add_op(entry, "std.return", vec![filtered[0]], vec![], BTreeMap::new(), vec![]);

    let options = LowerOptions {
        table_ids: BTreeMap::new(),
        columns: BTreeMap::from([(0u32, 0u32)]),
        ..LowerOptions::default()
    };
    let plan = lower(&module, &options).expect("lower filter");
    let filter = plan
        .fragment(FragmentId(0))
        .operators
        .iter()
        .find(|operator| matches!(operator.op, ExecOp::Filter))
        .expect("filter operator");
    let scalar = filter.scalars[0] as usize;
    assert_eq!(
        plan.scalar_programs[scalar].result_type,
        Some(Type::Bool),
        "the predicate program carries its result type"
    );
}

#[test]
fn validate_rejects_a_non_boolean_predicate_program() {
    fn plan(ty: Type) -> ExecutionPlan {
        let mut fragment = Fragment::new(FragmentId(0));
        let source = fragment.add_operator(ExecOp::Source(SourceKind::Values));
        let filter = fragment.add_operator(ExecOp::Filter);
        fragment.operator_mut(filter).inputs = vec![PortRef::new(source, 0)];
        fragment.operator_mut(filter).scalars = vec![0];
        let sink = fragment.add_operator(ExecOp::Sink(SinkKind::Result));
        fragment.operator_mut(sink).inputs = vec![PortRef::new(filter, 0)];
        fragment.sources.push(source);
        fragment.sinks.push(sink);
        let mut plan = ExecutionPlan::new(FragmentId(0));
        plan.add_fragment(fragment);
        plan.scalar_programs.push(
            ScalarProgram::new(vec![ScalarStep::Const(Value::Bool(true)), ScalarStep::Return])
                .with_result_type(ty),
        );
        plan
    }

    plan(Type::Bool).validate().expect("boolean predicate");
    let error = plan(Type::I64).validate().expect_err("integer predicate");
    assert!(error.contains("predicate") && error.contains("bool"), "{error}");
}

#[test]
fn module_verifier_rejects_a_non_boolean_filter_predicate() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values, values) =
        module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_field, field) = module.add_op(
        entry,
        "std.field",
        vec![values[0]],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(0))]),
        vec![],
    );
    let (_filter, _filtered) = module.add_op(
        entry,
        "std.filter",
        vec![values[0], field[0]],
        vec![plan_type()],
        BTreeMap::new(),
        vec![],
    );
    let errors = verify(&module).expect_err("integer predicate must be rejected");
    assert!(
        errors.iter().any(|error| error.message.contains("bool")),
        "{errors:?}"
    );
}

#[test]
fn table_constraints_round_trip() {
    let constraints = TableConstraints {
        unique: vec![UniqueConstraint {
            name: Some("orders_uq".to_string()),
            columns: vec!["tenant".to_string(), "id".to_string()],
            provenance: dendro_ir::meta::ConstraintProvenance::Logical,
        }],
        foreign_keys: vec![ForeignKey {
            name: None,
            columns: vec!["customer_id".to_string()],
            references: TableName::simple("customers"),
            referenced_columns: vec!["id".to_string()],
        }],
        checks: vec![CheckConstraint {
            name: Some("positive".to_string()),
            expression: "amount >= 0".to_string(),
        }],
    };
    let json = serde_json::to_string(&constraints).expect("serialize");
    let restored: TableConstraints = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(restored, constraints);
}

#[test]
fn lowering_propagates_schemas_from_the_catalog() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_scan, scan) = module.add_op(
        entry,
        "std.scan",
        vec![],
        vec![plan_type()],
        attrs(&[("table", Attr::Str("t".to_string()))]),
        vec![],
    );
    let (_bool, predicate) = module.add_op(
        entry,
        "std.literal",
        vec![],
        vec![Type::Bool],
        attrs(&[
            ("kind", Attr::Str("bool".to_string())),
            ("value", Attr::Str("true".to_string())),
        ]),
        vec![],
    );
    let (_filter, filtered) = module.add_op(
        entry,
        "std.filter",
        vec![scan[0], predicate[0]],
        vec![plan_type()],
        BTreeMap::new(),
        vec![],
    );
    let (_f0, f0) = module.add_op(
        entry,
        "std.field",
        vec![scan[0]],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(0)), ("name", Attr::Str("id".to_string()))]),
        vec![],
    );
    let (_f1, f1) = module.add_op(
        entry,
        "std.field",
        vec![scan[0]],
        vec![Type::Text],
        attrs(&[("col_id", Attr::Int(1)), ("name", Attr::Str("name".to_string()))]),
        vec![],
    );
    let (_project, projected) = module.add_op(
        entry,
        "std.project",
        vec![filtered[0], f0[0], f1[0]],
        vec![plan_type()],
        BTreeMap::new(),
        vec![],
    );
    module.add_op(entry, "std.return", vec![projected[0]], vec![], BTreeMap::new(), vec![]);

    let options = LowerOptions {
        table_ids: BTreeMap::from([("t".to_string(), 3u32)]),
        columns: BTreeMap::from([(0u32, 0u32), (1u32, 1u32)]),
        column_types: BTreeMap::from([(0u32, Type::I64), (1u32, Type::Text)]),
        table_columns: BTreeMap::from([(3u32, vec![0u32, 1u32])]),
    };
    let plan = lower(&module, &options).expect("lower with schema");
    let fragment = plan.fragment(FragmentId(0));
    let source = fragment
        .operators
        .iter()
        .find(|operator| matches!(operator.op, ExecOp::Source(_)))
        .and_then(|operator| operator.output.clone())
        .expect("scan schema");
    assert_eq!(source.columns.len(), 2);
    assert_eq!(source.columns[0].ty, Type::I64);
    assert_eq!(source.columns[1].ty, Type::Text);

    let filtered = fragment
        .operators
        .iter()
        .find(|operator| matches!(operator.op, ExecOp::Filter))
        .and_then(|operator| operator.output.clone())
        .expect("filter inherits the scan schema");
    assert_eq!(filtered, source);

    let projected = fragment
        .operators
        .iter()
        .find(|operator| matches!(operator.op, ExecOp::Project))
        .and_then(|operator| operator.output.clone())
        .expect("project schema");
    assert_eq!(projected.columns.len(), 2);
    assert_eq!(projected.columns[0].ty, Type::I64);
    assert_eq!(projected.columns[0].name, "id");
    assert_eq!(projected.columns[1].ty, Type::Text);
}


fn text_field_module() -> (Module, dendro_ir::model::BlockId, dendro_ir::model::ValueId, dendro_ir::model::ValueId) {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values, values) =
        module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_field, field) = module.add_op(
        entry,
        "std.field",
        vec![values[0]],
        vec![Type::Text],
        attrs(&[("col_id", Attr::Int(0))]),
        vec![],
    );
    (module, entry, values[0], field[0])
}

#[test]
fn aggregate_type_rules_reject_text_sums_but_allow_counts() {
    let (mut module, entry, values, field) = text_field_module();
    let (_agg, aggregated) = module.add_op(
        entry,
        "std.aggregate",
        vec![values, field],
        vec![plan_type()],
        attrs(&[
            ("keys_len", Attr::Int(0)),
            ("aggs", Attr::Str("sum:0".to_string())),
        ]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![aggregated[0]], vec![], BTreeMap::new(), vec![]);
    let errors = verify(&module).expect_err("sum(text) must be rejected");
    assert!(
        errors.iter().any(|error| error.message.contains("numeric")),
        "{errors:?}"
    );

    let (mut module, entry, values, field) = text_field_module();
    let (_agg, aggregated) = module.add_op(
        entry,
        "std.aggregate",
        vec![values, field],
        vec![plan_type()],
        attrs(&[
            ("keys_len", Attr::Int(0)),
            ("aggs", Attr::Str("count:0".to_string())),
        ]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![aggregated[0]], vec![], BTreeMap::new(), vec![]);
    verify(&module).expect("count(text) is allowed");
}

#[test]
fn window_type_rules_cover_indices_and_arguments() {
    let (mut module, entry, values, field) = text_field_module();
    let (_window, window) = module.add_op(
        entry,
        "std.window",
        vec![values, field],
        vec![plan_type()],
        attrs(&[
            ("partition", Attr::Str("0".to_string())),
            ("order", Attr::Str("5".to_string())),
            ("func", Attr::Str("row_number".to_string())),
        ]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![window[0]], vec![], BTreeMap::new(), vec![]);
    let errors = verify(&module).expect_err("order index out of range");
    assert!(
        errors.iter().any(|error| error.message.contains("out of range")),
        "{errors:?}"
    );

    let (mut module, entry, values, field) = text_field_module();
    let (_window, window) = module.add_op(
        entry,
        "std.window",
        vec![values, field],
        vec![plan_type()],
        attrs(&[
            ("partition", Attr::Str("0".to_string())),
            ("order", Attr::Str("0".to_string())),
            ("func", Attr::Str("sum".to_string())),
            ("arg", Attr::Int(0)),
        ]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![window[0]], vec![], BTreeMap::new(), vec![]);
    let errors = verify(&module).expect_err("sum(text) window");
    assert!(
        errors.iter().any(|error| error.message.contains("numeric")),
        "{errors:?}"
    );

    let (mut module, entry, values, field) = text_field_module();
    let (_window, window) = module.add_op(
        entry,
        "std.window",
        vec![values, field],
        vec![plan_type()],
        attrs(&[
            ("partition", Attr::Str("0".to_string())),
            ("order", Attr::Str("0".to_string())),
            ("func", Attr::Str("row_number".to_string())),
        ]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![window[0]], vec![], BTreeMap::new(), vec![]);
    verify(&module).expect("row_number over text is allowed");
}


#[test]
fn values_types_attribute_supplies_the_schema() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values, values) = module.add_op(
        entry,
        "std.values",
        vec![],
        vec![plan_type()],
        attrs(&[("types", Attr::Str("i64,text".to_string()))]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![values[0]], vec![], BTreeMap::new(), vec![]);
    let plan = lower(&module, &LowerOptions::default()).expect("lower values");
    let output = plan
        .fragment(FragmentId(0))
        .operators
        .iter()
        .find(|operator| matches!(operator.op, ExecOp::Source(SourceKind::Values)))
        .and_then(|operator| operator.output.clone())
        .expect("values schema");
    assert_eq!(output.columns.len(), 2);
    assert_eq!(output.columns[0].ty, Type::I64);
    assert_eq!(output.columns[1].ty, Type::Text);

    // Without the attribute the IR leaves the schema unknown instead of guessing.
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values, values) =
        module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    module.add_op(entry, "std.return", vec![values[0]], vec![], BTreeMap::new(), vec![]);
    let plan = lower(&module, &LowerOptions::default()).expect("lower values");
    let output = plan
        .fragment(FragmentId(0))
        .operators
        .iter()
        .find(|operator| matches!(operator.op, ExecOp::Source(SourceKind::Values)))
        .and_then(|operator| operator.output.clone());
    assert!(output.is_none(), "no types means no guessed schema");
}


#[test]
fn values_types_example_maps_each_documented_token() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values, values) = module.add_op(
        entry,
        "std.values",
        vec![],
        vec![plan_type()],
        attrs(&[("types", Attr::Str("i32,bool,float,decimal".to_string()))]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![values[0]], vec![], BTreeMap::new(), vec![]);
    let plan = lower(&module, &LowerOptions::default()).expect("lower values");
    let output = plan
        .fragment(FragmentId(0))
        .operators
        .iter()
        .find(|operator| matches!(operator.op, ExecOp::Source(SourceKind::Values)))
        .and_then(|operator| operator.output.clone())
        .expect("values schema");
    assert_eq!(output.columns[0].ty, Type::I32);
    assert_eq!(output.columns[1].ty, Type::Bool);
    assert_eq!(output.columns[2].ty, Type::Other("float".to_string()));
    assert_eq!(
        output.columns[3].ty,
        Type::Decimal {
            precision: None,
            scale: None
        }
    );
}

