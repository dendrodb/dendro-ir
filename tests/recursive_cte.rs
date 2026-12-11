//! A2: recursive CTE lowering and fixed-point execution.
//!
//! The step region takes one block argument (the working table).  Lowering maps
//! it to `Source(RecursiveInput)`; the VM iterates until the step produces no
//! new rows or `max_iterations` is exhausted.

use std::collections::BTreeMap;

use dendro_ir::exec_plan::{ExecOp, ExecutionPlan, FragmentId, SourceKind};
use dendro_ir::lower::{lower, LowerOptions};
use dendro_ir::model::{Attr, ColumnType, Module, RelType, Type};
use dendro_ir::scalar::Value;
use dendro_ir::vm::{Chunk, ChunkSource, FlowControl, Runtime, Sink, Vm, VmError};

fn rel() -> Type {
    Type::Rel(RelType::new([ColumnType::required("x", Type::I64)]))
}

fn plan() -> Type {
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
        columns: BTreeMap::from([(0u32, 0u32)]),
        ..LowerOptions::default()
    }
}

/// `WITH RECURSIVE t(x) AS (VALUES (1) UNION ALL SELECT x + 1 FROM t WHERE x + 1 <= 5)`
fn recursive_module(max_iterations: Option<u32>) -> Module {
    let mut module = Module::new();
    let (func, entry) = module.add_function("q", vec![], plan());

    let (_base_op, base) = module.add_op(
        entry,
        "std.values",
        vec![],
        vec![rel()],
        attrs(&[("types", Attr::Str("i64".into()))]),
        vec![],
    );

    let region = module.add_region();
    let block = module.add_block(region, func, vec![rel()]);
    let previous = module.blocks[block.0 as usize].args[0];

    let (_field_op, field) = module.add_op(
        block,
        "std.field",
        vec![previous],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(0)), ("name", Attr::Str("x".into()))]),
        vec![],
    );
    let (_one_op, one) = module.add_op(
        block,
        "std.literal",
        vec![],
        vec![Type::I64],
        attrs(&[("kind", Attr::Str("int".into())), ("value", Attr::Str("1".into()))]),
        vec![],
    );
    let (_next_op, next) = module.add_op(
        block,
        "std.arith",
        vec![field[0], one[0]],
        vec![Type::I64],
        attrs(&[("op", Attr::Str("+".into()))]),
        vec![],
    );
    let (_five_op, five) = module.add_op(
        block,
        "std.literal",
        vec![],
        vec![Type::I64],
        attrs(&[("kind", Attr::Str("int".into())), ("value", Attr::Str("5".into()))]),
        vec![],
    );
    let (_project_op, projected) = module.add_op(
        block,
        "std.project",
        vec![previous, next[0]],
        vec![rel()],
        attrs(&[("names", Attr::Str("x".into()))]),
        vec![],
    );
    let (_projected_field_op, projected_field) = module.add_op(
        block,
        "std.field",
        vec![projected[0]],
        vec![Type::I64],
        attrs(&[("col_id", Attr::Int(0)), ("name", Attr::Str("x".into()))]),
        vec![],
    );
    let (_pred_op, pred) = module.add_op(
        block,
        "std.compare",
        vec![projected_field[0], five[0]],
        vec![Type::Bool],
        attrs(&[("op", Attr::Str("<=".into()))]),
        vec![],
    );
    let (_filter_op, filtered) = module.add_op(
        block,
        "std.filter",
        vec![projected[0], pred[0]],
        vec![rel()],
        BTreeMap::new(),
        vec![],
    );
    module.add_op(block, "std.return", vec![filtered[0]], vec![], BTreeMap::new(), vec![]);

    let mut recursive_attrs = BTreeMap::new();
    if let Some(max) = max_iterations {
        recursive_attrs.insert("max_iterations".to_string(), Attr::Int(i64::from(max)));
    }
    let (_cte_op, cte) = module.add_op(
        entry,
        "std.recursive_cte",
        vec![base[0]],
        vec![rel()],
        recursive_attrs,
        vec![region],
    );
    module.add_op(entry, "std.return", vec![cte[0]], vec![], BTreeMap::new(), vec![]);
    module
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

struct BaseRuntime;

impl Runtime for BaseRuntime {
    fn open_source(&mut self, operator: &dendro_ir::exec_plan::Operator) -> Result<Box<dyn ChunkSource>, VmError> {
        match operator.op {
            ExecOp::Source(SourceKind::Values) => Ok(Box::new(Fixed {
                chunks: vec![Chunk::new(vec![vec![Value::Int(1)]])?],
                next: 0,
            })),
            _ => Err("unexpected source".to_string()),
        }
    }

    fn filter(&mut self, _operator: &dendro_ir::exec_plan::Operator, chunk: Chunk) -> Result<Chunk, VmError> {
        Ok(chunk)
    }

    fn project(&mut self, _operator: &dendro_ir::exec_plan::Operator, chunk: Chunk) -> Result<Chunk, VmError> {
        Ok(chunk)
    }
}

#[derive(Default)]
struct Collect(Vec<i64>);

impl Sink for Collect {
    fn push(&mut self, chunk: Chunk) -> Result<FlowControl, VmError> {
        for index in 0..chunk.len() {
            if let Some(Value::Int(value)) = chunk.row(index).map(|row| row[0].clone()) {
                self.0.push(value);
            }
        }
        Ok(FlowControl::Continue)
    }
}

fn run(plan: &ExecutionPlan) -> Result<Vec<i64>, VmError> {
    let mut sink = Collect::default();
    Vm::new().execute_dag(plan, FragmentId(0), &mut BaseRuntime, &mut sink)?;
    Ok(sink.0)
}

#[test]
fn recursive_cte_lowers_with_a_recursive_input_source() {
    let plan = lower(&recursive_module(Some(10)), &options()).expect("recursive cte lowers");
    let fragment = plan.fragment(FragmentId(0));
    assert!(fragment
        .operators
        .iter()
        .any(|operator| matches!(operator.op, ExecOp::RecursiveCte { .. })));
    assert!(fragment.operators.iter().any(|operator| matches!(
        operator.op,
        ExecOp::Source(SourceKind::RecursiveInput)
    )));
}

#[test]
fn recursive_cte_reaches_the_fixed_point() {
    let plan = lower(&recursive_module(Some(10)), &options()).expect("recursive cte lowers");
    assert_eq!(run(&plan).expect("recursive cte executes"), vec![1, 2, 3, 4, 5]);
}

#[test]
fn recursive_cte_honours_max_iterations() {
    let plan = lower(&recursive_module(Some(2)), &options()).expect("recursive cte lowers");
    let error = run(&plan).expect_err("iteration cap must fail");
    assert!(error.contains("exceeded 2 iterations"), "{error}");
}
