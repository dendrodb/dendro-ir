use std::collections::BTreeMap;

use dendro_ir::exec_plan::{ExecOp, ExecutionPlan, FragmentId};
use dendro_ir::lower::{lower, LowerError, LowerOptions};
use dendro_ir::model::{Attr, Module, Type};
use dendro_ir::scalar::Value;
use dendro_ir::vm::{Chunk, ChunkSource, FlowControl, Runtime, Sink, Vm, VmError};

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
        table_ids: BTreeMap::new(),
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

struct Rows(Vec<Chunk>);

impl Runtime for Rows {
    fn open_source(&mut self, _operator: &dendro_ir::exec_plan::Operator) -> Result<Box<dyn ChunkSource>, VmError> {
        Ok(Box::new(Fixed {
            chunks: self.0.clone(),
            next: 0,
        }))
    }

    fn filter(&mut self, _operator: &dendro_ir::exec_plan::Operator, chunk: Chunk) -> Result<Chunk, VmError> {
        Ok(chunk)
    }

    fn project(&mut self, _operator: &dendro_ir::exec_plan::Operator, chunk: Chunk) -> Result<Chunk, VmError> {
        Ok(chunk)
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

fn run(plan: &ExecutionPlan, chunks: Vec<Chunk>) -> Vec<Vec<Value>> {
    let mut runtime = Rows(chunks);
    let mut sink = Collect::default();
    Vm::new()
        .execute_dag(plan, FragmentId(0), &mut runtime, &mut sink)
        .expect("vm");
    sink.0
}

fn int_chunk(values: Vec<i64>) -> Chunk {
    Chunk::new(vec![values.into_iter().map(Value::Int).collect()]).unwrap()
}

fn values_and_field(
    entry: dendro_ir::model::BlockId,
    module: &mut Module,
) -> (dendro_ir::model::ValueId, dendro_ir::model::ValueId) {
    let (_values_op, values) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_field_op, field) = module.add_op(
        entry,
        "std.field",
        vec![values[0]],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(0))]),
        vec![],
    );
    (values[0], field[0])
}

#[test]
fn limit_payload_slices_stream() {
    let mut fragment = dendro_ir::exec_plan::Fragment::new(FragmentId(0));
    let source = fragment.add_operator(ExecOp::Source(dendro_ir::exec_plan::SourceKind::Values));
    let limit = fragment.add_operator(ExecOp::Limit);
    fragment.operator_mut(limit).inputs = vec![dendro_ir::exec_plan::PortRef::new(source, 0)];
    fragment.operator_mut(limit).payload = vec![2, 1];
    let sink = fragment.add_operator(ExecOp::Sink(dendro_ir::exec_plan::SinkKind::Result));
    fragment.operator_mut(sink).inputs = vec![dendro_ir::exec_plan::PortRef::new(limit, 0)];
    fragment.sources.push(source);
    fragment.sinks.push(sink);
    let mut plan = ExecutionPlan::new(FragmentId(0));
    plan.add_fragment(fragment);

    let rows = run(&plan, vec![int_chunk(vec![1, 2, 3, 4])]);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][0], Value::Int(2));
    assert_eq!(rows[1][0], Value::Int(3));
}

#[test]
fn limit_lowering_writes_limit_and_offset() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values_op, values) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_limit_op, limit) = module.add_op(
        entry,
        "std.limit",
        vec![values[0]],
        vec![plan_type()],
        attrs(&[("limit", Attr::Int(2)), ("offset", Attr::Int(1))]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![limit[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("lower limit");
    let rows = run(&plan, vec![int_chunk(vec![1, 2, 3, 4])]);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][0], Value::Int(2));
}

#[test]
fn aggregate_lowering_includes_count_star() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (values, field) = values_and_field(entry, &mut module);
    let (_agg_op, aggregate) = module.add_op(
        entry,
        "std.aggregate",
        vec![values, field],
        vec![plan_type()],
        attrs(&[("keys_len", Attr::Int(1)), ("aggs", Attr::Str("count:*".to_string()))]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![aggregate[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("lower aggregate");
    let rows = run(&plan, vec![int_chunk(vec![1, 1, 2])]);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][0], Value::Int(1));
    assert_eq!(rows[0][1], Value::Int(2));
    assert_eq!(rows[1][0], Value::Int(2));
    assert_eq!(rows[1][1], Value::Int(1));
}

#[test]
fn window_lowering_builds_partition_and_order() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (values, first) = values_and_field(entry, &mut module);
    let (_second_op, second) = module.add_op(
        entry,
        "std.field",
        vec![first],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(1))]),
        vec![],
    );
    let (_window_op, window) = module.add_op(
        entry,
        "std.window",
        vec![values, first, second[0]],
        vec![plan_type()],
        attrs(&[
            ("partition", Attr::Str("0".to_string())),
            ("order", Attr::Str("1:desc".to_string())),
            ("func", Attr::Str("row_number".to_string())),
        ]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![window[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("lower window");
    let chunk = Chunk::new(vec![
        vec![Value::Int(1), Value::Int(1)],
        vec![Value::Int(10), Value::Int(20)],
    ])
    .unwrap();
    let rows = run(&plan, vec![chunk]);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][1], Value::Int(20), "descending order first");
    assert_eq!(rows[0][2], Value::Int(1));
    assert_eq!(rows[1][2], Value::Int(2));
}

#[test]
fn multi_key_join_lowering_collects_both_pairs() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_left_op, left) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_right_op, right) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_f0, f0) = module.add_op(entry, "std.field", vec![left[0]], vec![Type::I64], attrs(&[("col_id", Attr::Int(0))]), vec![]);
    let (_f1, f1) = module.add_op(entry, "std.field", vec![right[0]], vec![Type::I64], attrs(&[("col_id", Attr::Int(0))]), vec![]);
    let (_f2, f2) = module.add_op(entry, "std.field", vec![left[0]], vec![Type::I64], attrs(&[("col_id", Attr::Int(1))]), vec![]);
    let (_f3, f3) = module.add_op(entry, "std.field", vec![right[0]], vec![Type::I64], attrs(&[("col_id", Attr::Int(1))]), vec![]);
    let (_c0, c0) = module.add_op(entry, "std.compare", vec![f0[0], f1[0]], vec![Type::Bool], attrs(&[("op", Attr::Str("=".to_string()))]), vec![]);
    let (_c1, c1) = module.add_op(entry, "std.compare", vec![f2[0], f3[0]], vec![Type::Bool], attrs(&[("op", Attr::Str("=".to_string()))]), vec![]);
    let (_and, both) = module.add_op(entry, "std.logic", vec![c0[0], c1[0]], vec![Type::Bool], attrs(&[("op", Attr::Str("AND".to_string()))]), vec![]);
    let (_join, join) = module.add_op(entry, "std.join", vec![left[0], right[0], both[0]], vec![plan_type()], BTreeMap::new(), vec![]);
    module.add_op(entry, "std.return", vec![join[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("lower multi-key join");
    let payload = &plan.fragment(FragmentId(0)).operators[2].payload;
    assert_eq!(payload.len(), 4, "two column pairs");
}
#[test]
fn limit_without_a_value_is_an_error() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values_op, values) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_limit_op, limit) = module.add_op(
        entry,
        "std.limit",
        vec![values[0]],
        vec![plan_type()],
        BTreeMap::new(),
        vec![],
    );
    module.add_op(entry, "std.return", vec![limit[0]], vec![], BTreeMap::new(), vec![]);

    let error = lower(&module, &options()).expect_err("limit needs a value");
    assert!(error.to_string().contains("limit"), "{error}");
}


#[test]
fn window_lowering_encodes_frame_and_argument() {
    use dendro_ir::exec_plan::Fragment;

    fn find_window(fragment: &Fragment) -> &dendro_ir::exec_plan::Operator {
        let mut stack = fragment.sinks.clone();
        while let Some(id) = stack.pop() {
            let operator = fragment.operator(id);
            if matches!(operator.op, ExecOp::Window) {
                return operator;
            }
            stack.extend(operator.inputs.iter().map(|port| port.operator));
        }
        panic!("no window operator");
    }

    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (values, first) = values_and_field(entry, &mut module);
    let (_second_op, second) = module.add_op(
        entry,
        "std.field",
        vec![first],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(1))]),
        vec![],
    );
    let (_window_op, window) = module.add_op(
        entry,
        "std.window",
        vec![values, first, second[0]],
        vec![plan_type()],
        attrs(&[
            ("partition", Attr::Str("0".to_string())),
            ("order", Attr::Str("1".to_string())),
            ("func", Attr::Str("sum".to_string())),
            ("arg", Attr::Int(1)),
            ("frame", Attr::Str("rows".to_string())),
            ("frame_start", Attr::Str("1 preceding".to_string())),
            ("frame_end", Attr::Str("current row".to_string())),
        ]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![window[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("lower window");
    let payload = &find_window(plan.fragment(FragmentId(0))).payload;
    assert_eq!(&payload[5..], &[7, 1, 1, 1, 2, 0, 1, 1, 0]);

    let chunk = Chunk::new(vec![
        vec![Value::Int(1), Value::Int(1), Value::Int(1)],
        vec![Value::Int(10), Value::Int(20), Value::Int(30)],
    ])
    .unwrap();
    let rows = run(&plan, vec![chunk]);
    assert_eq!(rows[0][2], Value::Int(10));
    assert_eq!(rows[1][2], Value::Int(30));
    assert_eq!(rows[2][2], Value::Int(50));
}

#[test]
fn window_lowering_defaults_to_the_whole_partition_without_order() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (values, first) = values_and_field(entry, &mut module);
    let (_window_op, window) = module.add_op(
        entry,
        "std.window",
        vec![values, first],
        vec![plan_type()],
        attrs(&[
            ("partition", Attr::Str("0".to_string())),
            ("func", Attr::Str("count".to_string())),
        ]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![window[0]], vec![], BTreeMap::new(), vec![]);
    let plan = lower(&module, &options()).expect("lower window");
    let chunk = Chunk::new(vec![vec![
        Value::Int(1),
        Value::Int(1),
        Value::Int(2),
    ]])
    .unwrap();
    let rows = run(&plan, vec![chunk]);
    assert_eq!(rows[0][1], Value::Int(2));
    assert_eq!(rows[1][1], Value::Int(2));
    assert_eq!(rows[2][1], Value::Int(1));
}

#[test]
fn window_lowering_requires_lag_argument_and_rejects_range_offsets() {
    use dendro_ir::lower::LowerError;

    let build = |extra: &[(&str, Attr)]| {
        let mut module = Module::new();
        let (_func, entry) = module.add_function("q", vec![], plan_type());
        let (values, first) = values_and_field(entry, &mut module);
        let mut all = vec![
            ("partition", Attr::Str("0".to_string())),
            ("order", Attr::Str("0".to_string())),
            ("func", Attr::Str("lag".to_string())),
        ];
        all.extend_from_slice(extra);
        let (_window_op, window) = module.add_op(
            entry,
            "std.window",
            vec![values, first],
            vec![plan_type()],
            attrs(&all),
            vec![],
        );
        module.add_op(entry, "std.return", vec![window[0]], vec![], BTreeMap::new(), vec![]);
        lower(&module, &options())
    };

    let error = build(&[]).expect_err("lag needs an argument");
    assert!(
        matches!(&error, LowerError::BadAttr { attr, .. } if attr == "arg"),
        "{error:?}"
    );

    let _ = build(&[
        ("arg", Attr::Int(0)),
        ("frame", Attr::Str("range".to_string())),
        ("frame_start", Attr::Str("1 preceding".to_string())),
    ])
    .expect("RANGE offsets are value offsets and now lower");

    let error = build(&[
        ("arg", Attr::Int(0)),
        ("frame", Attr::Str("rows".to_string())),
        ("frame_start", Attr::Str("1 following".to_string())),
        ("frame_end", Attr::Str("current row".to_string())),
    ])
    .expect_err("start after end");
    assert!(matches!(&error, LowerError::BadAttr { attr, .. } if attr == "frame"), "{error:?}");

    let error = build(&[("arg", Attr::Int(0)), ("exclude", Attr::Str("bogus".to_string()))])
        .expect_err("unknown exclusion");
    assert!(matches!(&error, LowerError::BadAttr { attr, .. } if attr == "exclude"), "{error:?}");
}


#[test]
fn window_lowering_range_offsets_use_values() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (values, first) = values_and_field(entry, &mut module);
    let (_second_op, second) = module.add_op(
        entry,
        "std.field",
        vec![first],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(1))]),
        vec![],
    );
    let (_window_op, window) = module.add_op(
        entry,
        "std.window",
        vec![values, first, second[0]],
        vec![plan_type()],
        attrs(&[
            ("partition", Attr::Str("0".to_string())),
            ("order", Attr::Str("1".to_string())),
            ("func", Attr::Str("sum".to_string())),
            ("arg", Attr::Int(1)),
            ("frame", Attr::Str("range".to_string())),
            ("frame_start", Attr::Str("15 preceding".to_string())),
            ("frame_end", Attr::Str("current row".to_string())),
        ]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![window[0]], vec![], BTreeMap::new(), vec![]);
    let plan = lower(&module, &options()).expect("lower range offset");
    let chunk = Chunk::new(vec![
        vec![Value::Int(1); 4],
        vec![
            Value::Int(10),
            Value::Int(20),
            Value::Int(30),
            Value::Int(40),
        ],
    ])
    .unwrap();
    let rows = run(&plan, vec![chunk]);
    let sums: Vec<Value> = rows.iter().map(|row| row[2].clone()).collect();
    assert_eq!(
        sums,
        vec![Value::Int(10), Value::Int(30), Value::Int(50), Value::Int(70)]
    );
}

#[test]
fn window_lowering_range_offsets_need_one_order_key() {
    use dendro_ir::lower::LowerError;

    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (values, first) = values_and_field(entry, &mut module);
    let (_second_op, second) = module.add_op(
        entry,
        "std.field",
        vec![first],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(1))]),
        vec![],
    );
    let (_window_op, window) = module.add_op(
        entry,
        "std.window",
        vec![values, first, second[0]],
        vec![plan_type()],
        attrs(&[
            ("partition", Attr::Str("0".to_string())),
            ("order", Attr::Str("0,1".to_string())),
            ("func", Attr::Str("sum".to_string())),
            ("arg", Attr::Int(1)),
            ("frame", Attr::Str("range".to_string())),
            ("frame_start", Attr::Str("15 preceding".to_string())),
        ]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![window[0]], vec![], BTreeMap::new(), vec![]);
    let error = lower(&module, &options()).expect_err("two order keys");
    assert!(matches!(error, LowerError::Unsupported { .. }), "{error:?}");
}


#[test]
fn as_of_scan_uses_the_history_source() {
    use dendro_ir::exec_plan::{ExecOp, SourceKind};

    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_scan_op, scan) = module.add_op(
        entry,
        "std.scan",
        vec![],
        vec![plan_type()],
        attrs(&[
            ("table", Attr::Str("t".to_string())),
            ("as_of", Attr::Str("7".to_string())),
        ]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![scan[0]], vec![], BTreeMap::new(), vec![]);
    let options = LowerOptions {
        table_ids: BTreeMap::from([("t".to_string(), 3u32)]),
        columns: BTreeMap::new(),
        ..LowerOptions::default()
    };
    let plan = lower(&module, &options).expect("lower scan");
    let source = plan
        .fragment(FragmentId(0))
        .operators
        .iter()
        .find(|operator| matches!(operator.op, ExecOp::Source(_)))
        .expect("source operator");
    assert!(
        matches!(source.op, ExecOp::Source(SourceKind::HistoryScan)),
        "as_of must select the history source, got {:?}",
        source.op
    );
}

#[test]
fn join_keys_must_be_comparable() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_l, left) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_r, right) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_f0, f0) = module.add_op(entry, "std.field", vec![left[0]], vec![Type::I64], attrs(&[("col_id", Attr::Int(0))]), vec![]);
    let (_f1, f1) = module.add_op(entry, "std.field", vec![right[0]], vec![Type::Text], attrs(&[("col_id", Attr::Int(0))]), vec![]);
    let (_cmp, cmp) = module.add_op(entry, "std.compare", vec![f0[0], f1[0]], vec![Type::Bool], attrs(&[("op", Attr::Str("=".to_string()))]), vec![]);
    let (_join, join) = module.add_op(entry, "std.join", vec![left[0], right[0], cmp[0]], vec![plan_type()], BTreeMap::new(), vec![]);
    module.add_op(entry, "std.return", vec![join[0]], vec![], BTreeMap::new(), vec![]);

    let error = lower(&module, &options()).expect_err("text and int are not comparable");
    assert!(
        error.to_string().contains("not comparable"),
        "{error}"
    );
}

#[test]
fn join_keys_accept_comparable_numeric_widths() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_l, left) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_r, right) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_f0, f0) = module.add_op(entry, "std.field", vec![left[0]], vec![Type::I32], attrs(&[("col_id", Attr::Int(0))]), vec![]);
    let (_f1, f1) = module.add_op(entry, "std.field", vec![right[0]], vec![Type::I64], attrs(&[("col_id", Attr::Int(0))]), vec![]);
    let (_cmp, cmp) = module.add_op(entry, "std.compare", vec![f0[0], f1[0]], vec![Type::Bool], attrs(&[("op", Attr::Str("=".to_string()))]), vec![]);
    let (_join, join) = module.add_op(entry, "std.join", vec![left[0], right[0], cmp[0]], vec![plan_type()], BTreeMap::new(), vec![]);
    module.add_op(entry, "std.return", vec![join[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("i32/i64 compare");
    let payload = &plan.fragment(FragmentId(0)).operators[2].payload;
    assert_eq!(payload, &[0, 0]);
}

#[test]
fn join_kind_attribute_maps_to_join_type() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_l, left) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_r, right) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_f0, f0) = module.add_op(entry, "std.field", vec![left[0]], vec![Type::I64], attrs(&[("col_id", Attr::Int(0))]), vec![]);
    let (_f1, f1) = module.add_op(entry, "std.field", vec![right[0]], vec![Type::I64], attrs(&[("col_id", Attr::Int(0))]), vec![]);
    let (_cmp, cmp) = module.add_op(entry, "std.compare", vec![f0[0], f1[0]], vec![Type::Bool], attrs(&[("op", Attr::Str("=".to_string()))]), vec![]);
    let (_join, join) = module.add_op(
        entry,
        "std.join",
        vec![left[0], right[0], cmp[0]],
        vec![plan_type()],
        attrs(&[("kind", Attr::Str("left_outer".to_string()))]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![join[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("left join lowers");
    let join = plan
        .fragment(FragmentId(0))
        .operators
        .iter()
        .find(|operator| matches!(operator.op, ExecOp::Join { .. }))
        .expect("join operator");
    assert!(matches!(
        join.op,
        ExecOp::Join {
            kind: dendro_ir::exec_plan::JoinKind::Hash,
            join_type: dendro_ir::exec_plan::JoinType::Left,
        }
    ));
}

#[test]
fn cross_join_lowers_with_no_key_pairs() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_l, left) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_r, right) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_join, join) = module.add_op(
        entry,
        "std.join",
        vec![left[0], right[0], left[0]],
        vec![plan_type()],
        attrs(&[("kind", Attr::Str("cross".to_string()))]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![join[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("cross join lowers");
    let join = plan
        .fragment(FragmentId(0))
        .operators
        .iter()
        .find(|operator| matches!(operator.op, ExecOp::Join { .. }))
        .expect("join operator");
    assert!(join.payload.is_empty(), "cross join has no key pairs");
    assert!(matches!(
        join.op,
        ExecOp::Join {
            join_type: dendro_ir::exec_plan::JoinType::Cross,
            ..
        }
    ));
}



#[test]
fn join_algorithm_attribute_selects_the_physical_kind() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_l, left) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_r, right) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_f0, f0) = module.add_op(entry, "std.field", vec![left[0]], vec![Type::I64], attrs(&[("col_id", Attr::Int(0))]), vec![]);
    let (_f1, f1) = module.add_op(entry, "std.field", vec![right[0]], vec![Type::I64], attrs(&[("col_id", Attr::Int(0))]), vec![]);
    let (_cmp, cmp) = module.add_op(entry, "std.compare", vec![f0[0], f1[0]], vec![Type::Bool], attrs(&[("op", Attr::Str("=".to_string()))]), vec![]);
    let (_join, join) = module.add_op(
        entry,
        "std.join",
        vec![left[0], right[0], cmp[0]],
        vec![plan_type()],
        attrs(&[("kind", Attr::Str("inner".to_string())), ("algorithm", Attr::Str("merge".to_string()))]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![join[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("join lowers");
    let join = plan
        .fragment(FragmentId(0))
        .operators
        .iter()
        .find(|operator| matches!(operator.op, ExecOp::Join { .. }))
        .expect("join operator");
    assert!(matches!(
        join.op,
        ExecOp::Join {
            kind: dendro_ir::exec_plan::JoinKind::Merge,
            ..
        }
    ));
}

#[test]
fn semi_join_algorithm_attribute_is_honoured() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_l, left) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_r, right) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_f0, f0) = module.add_op(entry, "std.field", vec![left[0]], vec![Type::I64], attrs(&[("col_id", Attr::Int(0))]), vec![]);
    let (_f1, f1) = module.add_op(entry, "std.field", vec![right[0]], vec![Type::I64], attrs(&[("col_id", Attr::Int(0))]), vec![]);
    let (_cmp, cmp) = module.add_op(entry, "std.compare", vec![f0[0], f1[0]], vec![Type::Bool], attrs(&[("op", Attr::Str("=".to_string()))]), vec![]);
    let (_semi, semi) = module.add_op(
        entry,
        "std.semi_join",
        vec![left[0], right[0], cmp[0]],
        vec![plan_type()],
        attrs(&[("algorithm", Attr::Str("nested_loop".to_string()))]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![semi[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("semi join lowers");
    let semi = plan
        .fragment(FragmentId(0))
        .operators
        .iter()
        .find(|operator| matches!(operator.op, ExecOp::SemiJoin { .. }))
        .expect("semi join operator");
    assert!(matches!(
        semi.op,
        ExecOp::SemiJoin {
            kind: dendro_ir::exec_plan::JoinKind::NestedLoop,
            ..
        }
    ));
}

#[test]
fn sort_nulls_first_is_translated() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_v, values) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_f, field) = module.add_op(entry, "std.field", vec![values[0]], vec![Type::I64], attrs(&[("col_id", Attr::Int(0))]), vec![]);
    let (_sort, sort) = module.add_op(
        entry,
        "std.sort",
        vec![values[0], field[0]],
        vec![plan_type()],
        attrs(&[
            ("asc", Attr::Str("0".to_string())),
            ("nulls_first", Attr::Str("1".to_string())),
        ]),
        vec![],
    );
    module.add_op(entry, "std.return", vec![sort[0]], vec![], BTreeMap::new(), vec![]);

    let plan = lower(&module, &options()).expect("sort lowers");
    let sort = plan
        .fragment(FragmentId(0))
        .operators
        .iter()
        .find(|operator| matches!(operator.op, ExecOp::Sort))
        .expect("sort operator");
    let key = &sort.properties.as_ref().expect("ordering").ordering[0];
    assert!(key.descending);
    assert!(key.nulls_first);
}

#[test]
fn std_merge_is_no_longer_accepted_by_lowering() {
    let mut module = Module::new();
    let (_func, entry) = module.add_function("q", vec![], plan_type());
    let (_values_op, values) = module.add_op(entry, "std.values", vec![], vec![plan_type()], BTreeMap::new(), vec![]);
    let (_merge, merge) = module.add_op(entry, "std.merge", vec![values[0]], vec![plan_type()], BTreeMap::new(), vec![]);
    module.add_op(entry, "std.return", vec![merge[0]], vec![], BTreeMap::new(), vec![]);

    let error = lower(&module, &options()).expect_err("std.merge is not a std op");
    assert!(error.to_string().contains("std.merge"), "{error}");
    let LowerError::Unsupported { hint, .. } = error else {
        panic!("expected Unsupported, got {error:?}");
    };
    assert!(hint.contains("semi_join") && hint.contains("dml"), "{hint}");
}
