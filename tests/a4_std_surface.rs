//! A4: std surface for DISTINCT ON, RETURNING, GROUPING SETS, LATERAL,
//! scalar subqueries, JSON and arrays.

use std::collections::BTreeMap;

use dendro_ir::exec_plan::{ExecOp, ExecutionPlan, FragmentId};
use dendro_ir::lower::{lower, LowerOptions};
use dendro_ir::model::{Attr, ColumnType, Module, RelType, Type};
use dendro_ir::scalar::Value;
use dendro_ir::vm::{Chunk, ChunkSource, FlowControl, Runtime, Sink, Vm, VmError};

fn rel1() -> Type {
    Type::Rel(RelType::new([ColumnType::required("x", Type::I64)]))
}

fn rel2() -> Type {
    Type::Rel(RelType::new([
        ColumnType::required("x", Type::I64),
        ColumnType::required("y", Type::Text),
    ]))
}

fn plan_type() -> Type {
    Type::Other("plan".to_string())
}

fn attrs(pairs: &[(&str, Attr)]) -> BTreeMap<String, Attr> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), value.clone()))
        .collect()
}

fn options() -> LowerOptions {
    LowerOptions {
        columns: BTreeMap::from([(0u32, 0u32), (1u32, 1u32)]),
        ..LowerOptions::default()
    }
}

struct Fixed {
    chunks: Vec<Chunk>,
    next: usize,
}

impl ChunkSource for Fixed {
    fn next(&mut self) -> Result<Option<Chunk>, VmError> {
        let chunk = self.chunks.get(self.next).cloned();
        self.next += 1;
        Ok(chunk)
    }
}

struct Rows {
    chunks: Vec<Chunk>,
    split: bool,
    calls: usize,
}

impl Runtime for Rows {
    fn open_source(&mut self, _operator: &dendro_ir::exec_plan::Operator) -> Result<Box<dyn ChunkSource>, VmError> {
        if self.split {
            self.calls += 1;
            let chunk = self.chunks.get(self.calls - 1).cloned();
            return Ok(Box::new(Fixed {
                chunks: chunk.into_iter().collect(),
                next: 0,
            }));
        }
        Ok(Box::new(Fixed {
            chunks: self.chunks.clone(),
            next: 0,
        }))
    }

    fn filter(&mut self, _operator: &dendro_ir::exec_plan::Operator, chunk: Chunk) -> Result<Chunk, VmError> {
        Ok(chunk)
    }

    fn project(&mut self, _operator: &dendro_ir::exec_plan::Operator, chunk: Chunk) -> Result<Chunk, VmError> {
        Ok(chunk)
    }

    fn dml(
        &mut self,
        _operator: &dendro_ir::exec_plan::Operator,
        input: Vec<Chunk>,
    ) -> Result<Vec<Chunk>, VmError> {
        Ok(input)
    }
}

#[derive(Default)]
struct Collect(Vec<Vec<Value>>);

impl Sink for Collect {
    fn push(&mut self, chunk: Chunk) -> Result<FlowControl, VmError> {
        for index in 0..chunk.len() {
            self.0.push(chunk.row(index).unwrap());
        }
        Ok(FlowControl::Continue)
    }
}

fn run(plan: &ExecutionPlan, chunks: Vec<Chunk>, split: bool) -> Vec<Vec<Value>> {
    let mut runtime = Rows {
        chunks,
        split,
        calls: 0,
    };
    let mut sink = Collect::default();
    Vm::new()
        .execute_dag(plan, FragmentId(0), &mut runtime, &mut sink)
        .expect("vm");
    sink.0
}

#[test]
fn distinct_on_keeps_the_first_row_per_key() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values_op, values) = module.add_op(
        entry,
        "std.values",
        vec![],
        vec![rel2()],
        attrs(&[("types", Attr::Str("i64,text".into()))]),
        vec![],
    );
    let (_field_op, field) = module.add_op(
        entry,
        "std.field",
        vec![values[0]],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(0))]),
        vec![],
    );
    let (_distinct_op, distinct) = module.add_op(
        entry,
        "std.distinct_on",
        vec![values[0], field[0]],
        vec![rel2()],
        BTreeMap::new(),
        vec![],
    );
    module.add_op(entry, "std.return", vec![distinct[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("distinct_on lowers");
    let chunk = Chunk::new(vec![
        vec![Value::Int(1), Value::Int(2), Value::Int(1)],
        vec![
            Value::Text("a".into()),
            Value::Text("b".into()),
            Value::Text("c".into()),
        ],
    ])
    .unwrap();
    let rows = run(&plan, vec![chunk], false);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][0], Value::Int(1));
    assert_eq!(rows[1][0], Value::Int(2));
}

#[test]
fn returning_projects_the_dml_relation() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values_op, values) = module.add_op(
        entry,
        "std.values",
        vec![],
        vec![rel1()],
        attrs(&[("types", Attr::Str("i64".into()))]),
        vec![],
    );
    let (_field_op, field) = module.add_op(
        entry,
        "std.field",
        vec![values[0]],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(0))]),
        vec![],
    );
    let (_returning_op, returning) = module.add_op(
        entry,
        "std.returning",
        vec![values[0], field[0]],
        vec![rel1()],
        BTreeMap::new(),
        vec![],
    );
    module.add_op(entry, "std.return", vec![returning[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("returning lowers");
    let rows = run(&plan, vec![Chunk::new(vec![vec![Value::Int(7)]]).unwrap()], false);
    assert_eq!(rows, vec![vec![Value::Int(7)]]);
}

#[test]
fn grouping_sets_rollup_adds_the_total_row() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values_op, values) = module.add_op(
        entry,
        "std.values",
        vec![],
        vec![rel1()],
        attrs(&[("types", Attr::Str("i64".into()))]),
        vec![],
    );
    let (_field_op, field) = module.add_op(
        entry,
        "std.field",
        vec![values[0]],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(0))]),
        vec![],
    );
    let (_grouping_op, grouping) = module.add_op(
        entry,
        "std.grouping_sets",
        vec![values[0], field[0]],
        vec![rel1()],
        attrs(&[
            ("keys_len", Attr::Int(1)),
            ("aggs", Attr::Str("count:*".into())),
            ("sets", Attr::Str("rollup".into())),
        ]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![grouping[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("grouping sets lower");
    let rows = run(
        &plan,
        vec![Chunk::new(vec![vec![Value::Int(1), Value::Int(2)]]).unwrap()],
        false,
    );
    assert_eq!(rows.len(), 3);
    assert!(rows.contains(&vec![Value::Int(1), Value::Int(1)]));
    assert!(rows.contains(&vec![Value::Int(2), Value::Int(1)]));
    assert!(rows.contains(&vec![Value::Null, Value::Int(2)]));
}

#[test]
fn lateral_join_cross_joins_an_uncorrelated_right_side() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_left_op, left) = module.add_op(entry, "std.values", vec![], vec![rel1()], BTreeMap::new(), vec![]);
    let (_right_op, right) = module.add_op(entry, "std.values", vec![], vec![rel1()], BTreeMap::new(), vec![]);
    let (_lateral_op, lateral) = module.add_op(
        entry,
        "std.lateral_join",
        vec![left[0], right[0]],
        vec![rel2()],
        BTreeMap::new(),
        vec![],
    );
    module.add_op(entry, "std.return", vec![lateral[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("lateral lowers");
    let rows = run(
        &plan,
        vec![
            Chunk::new(vec![vec![Value::Int(1)]]).unwrap(),
            Chunk::new(vec![vec![Value::Int(2)]]).unwrap(),
        ],
        true,
    );
    assert_eq!(rows, vec![vec![Value::Int(1), Value::Int(2)]]);
}

#[test]
fn scalar_subquery_keeps_the_first_row() {
    let mut module = Module::new();
    let (func, entry) = module.add_function("q", vec![], plan_type());
    let region = module.add_region();
    let block = module.add_block(region, func, vec![]);
    let (_values_op, values) = module.add_op(
        block,
        "std.values",
        vec![],
        vec![rel1()],
        attrs(&[("types", Attr::Str("i64".into()))]),
        vec![],
    );
    module.add_op(block, "std.return", vec![values[0]], vec![], BTreeMap::new(), vec![]);
    let (_subquery_op, subquery) = module.add_op(
        entry,
        "std.scalar_subquery",
        vec![],
        vec![rel1()],
        BTreeMap::new(),
        vec![region],
    );
    module.add_op(entry, "std.return", vec![subquery[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("scalar subquery lowers");
    let rows = run(
        &plan,
        vec![Chunk::new(vec![vec![Value::Int(1), Value::Int(2)]]).unwrap()],
        false,
    );
    assert_eq!(rows, vec![vec![Value::Int(1)]]);
}

#[test]
fn grouping_sets_requires_an_explicit_set_spec() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values_op, values) = module.add_op(
        entry,
        "std.values",
        vec![],
        vec![rel1()],
        attrs(&[("types", Attr::Str("i64".into()))]),
        vec![],
    );
    let (_field_op, field) = module.add_op(
        entry,
        "std.field",
        vec![values[0]],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(0))]),
        vec![],
    );
    let (_grouping_op, grouping) = module.add_op(
        entry,
        "std.grouping_sets",
        vec![values[0], field[0]],
        vec![rel1()],
        attrs(&[("keys_len", Attr::Int(1)), ("aggs", Attr::Str("count:*".into()))]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![grouping[0]], vec![], BTreeMap::new(), vec![]);

    let error = lower(&module, &options()).expect_err("missing sets must fail");
    assert!(error.to_string().contains("sets"), "{error}");
}

#[test]
fn recursive_cte_requires_a_step_region() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values_op, values) = module.add_op(
        entry,
        "std.values",
        vec![],
        vec![rel1()],
        attrs(&[("types", Attr::Str("i64".into()))]),
        vec![],
    );
    let (_cte_op, cte) = module.add_op(
        entry,
        "std.recursive_cte",
        vec![values[0]],
        vec![rel1()],
        BTreeMap::new(),
        vec![],
    );
    module.add_op(entry, "std.return", vec![cte[0]], vec![], BTreeMap::new(), vec![]);

    let error = lower(&module, &options()).expect_err("missing region must fail");
    assert!(error.to_string().contains("regions"), "{error}");
}

#[test]
fn json_get_and_array_index_run_through_projects() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values_op, values) = module.add_op(
        entry,
        "std.values",
        vec![],
        vec![rel1()],
        attrs(&[("types", Attr::Str("i64".into()))]),
        vec![],
    );
    let (_document_op, document) = module.add_op(
        entry,
        "std.literal",
        vec![],
        vec![Type::Json],
        attrs(&[
            ("kind", Attr::Str("json".into())),
            ("value", Attr::Str("{\"a\":1}".into())),
        ]),
        vec![],
    );
    let (_path_op, path) = module.add_op(
        entry,
        "std.literal",
        vec![],
        vec![Type::Text],
        attrs(&[
            ("kind", Attr::Str("text".into())),
            ("value", Attr::Str("a".into())),
        ]),
        vec![],
    );
    let (_json_op, json_value) = module.add_op(
        entry,
        "std.json_get",
        vec![document[0], path[0]],
        vec![Type::I64],
        BTreeMap::new(),
        vec![],
    );
    let (_project_op, projected) = module.add_op(
        entry,
        "std.project",
        vec![values[0], json_value[0]],
        vec![rel1()],
        BTreeMap::new(),
        vec![],
    );
    module.add_op(entry, "std.return", vec![projected[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("json_get lowers");
    let rows = run(&plan, vec![Chunk::new(vec![vec![Value::Int(0)]]).unwrap()], false);
    assert_eq!(rows, vec![vec![Value::Int(1)]]);

    // Array literal + index through the same scalar pipeline.
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values_op, values) = module.add_op(
        entry,
        "std.values",
        vec![],
        vec![rel1()],
        attrs(&[("types", Attr::Str("i64".into()))]),
        vec![],
    );
    let (_one_op, one) = module.add_op(
        entry,
        "std.literal",
        vec![],
        vec![Type::I64],
        attrs(&[("kind", Attr::Str("int".into())), ("value", Attr::Str("1".into()))]),
        vec![],
    );
    let (_two_op, two) = module.add_op(
        entry,
        "std.literal",
        vec![],
        vec![Type::I64],
        attrs(&[("kind", Attr::Str("int".into())), ("value", Attr::Str("2".into()))]),
        vec![],
    );
    let (_array_op, array) = module.add_op(
        entry,
        "std.array_literal",
        vec![one[0], two[0]],
        vec![Type::Array(Box::new(Type::I64))],
        BTreeMap::new(),
        vec![],
    );
    let (_index_op, index) = module.add_op(
        entry,
        "std.array_index",
        vec![array[0], one[0]],
        vec![Type::I64],
        BTreeMap::new(),
        vec![],
    );
    let (_project_op, projected) = module.add_op(
        entry,
        "std.project",
        vec![values[0], index[0]],
        vec![rel1()],
        BTreeMap::new(),
        vec![],
    );
    module.add_op(entry, "std.return", vec![projected[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("array ops lower");
    let rows = run(&plan, vec![Chunk::new(vec![vec![Value::Int(0)]]).unwrap()], false);
    assert_eq!(rows, vec![vec![Value::Int(2)]]);
}

#[test]
fn returning_projects_a_dml_token() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_table_op, table) = module.add_op(
        entry,
        "std.table",
        vec![],
        vec![Type::Table("users".into())],
        attrs(&[("name", Attr::Str("users".into()))]),
        vec![],
    );
    let (_values_op, values) = module.add_op(
        entry,
        "std.values",
        vec![],
        vec![rel1()],
        attrs(&[("types", Attr::Str("i64".into()))]),
        vec![],
    );
    let (_insert_op, insert) = module.add_op(
        entry,
        "std.insert",
        vec![table[0], values[0]],
        vec![Type::Token],
        BTreeMap::new(),
        vec![],
    );
    let (_field_op, field) = module.add_op(
        entry,
        "std.field",
        vec![values[0]],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(0))]),
        vec![],
    );
    let (_returning_op, returning) = module.add_op(
        entry,
        "std.returning",
        vec![insert[0], field[0]],
        vec![rel1()],
        BTreeMap::new(),
        vec![],
    );
    module.add_op(entry, "std.return", vec![returning[0]], vec![], BTreeMap::new(), vec![]);

    let options = LowerOptions {
        table_ids: BTreeMap::from([("users".to_string(), 7u32)]),
        columns: BTreeMap::from([(0u32, 0u32)]),
        ..LowerOptions::default()
    };
    let plan = lower(&module, &options).expect("insert + returning lowers");
    let operators = &plan.fragment(FragmentId(0)).operators;
    assert!(operators.iter().any(|operator| matches!(operator.op, ExecOp::Dml(_))));
    assert!(operators.iter().any(|operator| matches!(operator.op, ExecOp::Project)));

    let rows = run(
        &plan,
        vec![Chunk::new(vec![vec![Value::Int(11), Value::Int(12)]]).unwrap()],
        false,
    );
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], vec![Value::Int(11)]);
}

fn rel_ii() -> Type {
    Type::Rel(RelType::new([
        ColumnType::required("a", Type::I64),
        ColumnType::required("b", Type::I64),
    ]))
}

fn grouping_sets_module(sets: &str) -> Module {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values_op, values) = module.add_op(
        entry,
        "std.values",
        vec![],
        vec![rel_ii()],
        attrs(&[("types", Attr::Str("i64,i64".into()))]),
        vec![],
    );
    let (_a_op, a) = module.add_op(
        entry,
        "std.field",
        vec![values[0]],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(0))]),
        vec![],
    );
    let (_b_op, b) = module.add_op(
        entry,
        "std.field",
        vec![values[0]],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(1))]),
        vec![],
    );
    let (_grouping_op, grouping) = module.add_op(
        entry,
        "std.grouping_sets",
        vec![values[0], a[0], b[0]],
        vec![rel_ii()],
        attrs(&[
            ("keys_len", Attr::Int(2)),
            ("aggs", Attr::Str("count:*".into())),
            ("sets", Attr::Str(sets.into())),
        ]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![grouping[0]], vec![], BTreeMap::new(), vec![]);
    module
}

#[test]
fn grouping_sets_cube_and_explicit_sets() {
    let input = vec![Chunk::new(vec![
        vec![Value::Int(1), Value::Int(2)],
        vec![Value::Int(10), Value::Int(20)],
    ])
    .unwrap()];

    let cube = lower(&grouping_sets_module("cube"), &options()).expect("cube lowers");
    let cube_rows = run(&cube, input.clone(), false);
    assert_eq!(cube_rows.len(), 7, "2+2+2 grouped rows + 1 total");

    let explicit = lower(&grouping_sets_module("0;1;"), &options()).expect("explicit lowers");
    let explicit_rows = run(&explicit, input, false);
    assert_eq!(explicit_rows.len(), 5, "2+2 grouped rows + 1 total");
}

#[test]
fn grouping_sets_rejects_out_of_range_keys() {
    let error = lower(&grouping_sets_module("2"), &options()).expect_err("key 2 is invalid");
    assert!(error.to_string().contains("out of range"), "{error}");
}

#[test]
fn json_get_indexes_arrays() {
    let value = dendro_ir::scalar::apply_builtin(
        "json_get",
        &[
            Value::Json("{\"a\":[10,20]}".into()),
            Value::Text("a.1".into()),
        ],
    )
    .expect("array path");
    assert_eq!(value, Value::Int(20));
}
