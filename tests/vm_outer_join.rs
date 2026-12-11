//! A1: outer/cross join semantics in the reference VM.
//!
//! The hash join must distinguish inner / left / right / full / cross without
//! relying on a host runtime, and SQL NULL equality must never match.

use dendro_ir::exec_plan::{
    ExecOp, ExecutionPlan, Fragment, FragmentId, JoinKind, JoinType, PortRef, SinkKind, SourceKind,
};
use dendro_ir::model::{ColumnType, RelType, Type};
use dendro_ir::scalar::Value;
use dendro_ir::vm::{Chunk, ChunkSource, FlowControl, Runtime, Sink, Vm, VmError};

struct VecSource {
    chunk: Option<Chunk>,
}

impl ChunkSource for VecSource {
    fn next(&mut self) -> Result<Option<Chunk>, VmError> {
        Ok(self.chunk.take())
    }
}

struct JoinRuntime {
    left: Vec<Vec<Value>>,
    right: Vec<Vec<Value>>,
}

fn chunk(rows: &[Vec<Value>]) -> Result<Option<Chunk>, VmError> {
    if rows.is_empty() {
        return Ok(None);
    }
    let width = rows[0].len();
    let mut columns = vec![Vec::with_capacity(rows.len()); width];
    for row in rows {
        for (index, value) in row.iter().enumerate() {
            columns[index].push(value.clone());
        }
    }
    Chunk::new(columns).map(Some)
}

impl Runtime for JoinRuntime {
    fn open_source(&mut self, operator: &dendro_ir::exec_plan::Operator) -> Result<Box<dyn ChunkSource>, VmError> {
        let rows = match operator.op {
            ExecOp::Source(SourceKind::CurrentPoint) => &self.left,
            ExecOp::Source(SourceKind::Values) => &self.right,
            _ => return Err("unexpected source".to_string()),
        };
        Ok(Box::new(VecSource { chunk: chunk(rows)? }))
    }

    fn filter(&mut self, _operator: &dendro_ir::exec_plan::Operator, _chunk: Chunk) -> Result<Chunk, VmError> {
        Err("filter not used".to_string())
    }

    fn project(&mut self, _operator: &dendro_ir::exec_plan::Operator, _chunk: Chunk) -> Result<Chunk, VmError> {
        Err("project not used".to_string())
    }

    fn join(
        &mut self,
        _operator: &dendro_ir::exec_plan::Operator,
        _left: Vec<Chunk>,
        _right: Vec<Chunk>,
    ) -> Result<Vec<Chunk>, VmError> {
        Err("host join not used for hash joins".to_string())
    }
}

#[derive(Default)]
struct CollectSink {
    chunks: Vec<Chunk>,
}

impl Sink for CollectSink {
    fn push(&mut self, chunk: Chunk) -> Result<FlowControl, VmError> {
        self.chunks.push(chunk);
        Ok(FlowControl::Continue)
    }
}

fn plan(join_type: JoinType, pairs: &[u32], schemas: bool) -> ExecutionPlan {
    plan_kind(join_type, JoinKind::Hash, pairs, schemas)
}

fn plan_kind(
    join_type: JoinType,
    kind: JoinKind,
    pairs: &[u32],
    schemas: bool,
) -> ExecutionPlan {
    let mut fragment = Fragment::new(FragmentId(0));
    let left = fragment.add_operator(ExecOp::Source(SourceKind::CurrentPoint));
    let right = fragment.add_operator(ExecOp::Source(SourceKind::Values));
    if schemas {
        let schema = || {
            RelType::new([
                ColumnType::required("k", Type::I64),
                ColumnType::required("v", Type::Text),
            ])
        };
        fragment.operator_mut(left).output = Some(schema());
        fragment.operator_mut(right).output = Some(schema());
    }
    let join = fragment.add_operator(ExecOp::Join { kind, join_type });
    fragment.operator_mut(join).inputs = vec![PortRef::new(left, 0), PortRef::new(right, 0)];
    fragment.operator_mut(join).payload = pairs.to_vec();
    let sink = fragment.add_operator(ExecOp::Sink(SinkKind::Result));
    fragment.operator_mut(sink).inputs = vec![PortRef::new(join, 0)];
    fragment.sources.push(left);
    fragment.sources.push(right);
    fragment.sinks.push(sink);

    let mut plan = ExecutionPlan::new(FragmentId(0));
    plan.add_fragment(fragment);
    plan
}

fn run(
    join_type: JoinType,
    left: Vec<Vec<Value>>,
    right: Vec<Vec<Value>>,
    schemas: bool,
) -> Vec<Vec<Value>> {
    let plan = plan(join_type, &[0, 0], schemas);
    let mut runtime = JoinRuntime { left, right };
    let mut sink = CollectSink::default();
    Vm::new()
        .execute_dag(&plan, FragmentId(0), &mut runtime, &mut sink)
        .expect("join executes");
    sink.chunks
        .iter()
        .flat_map(|chunk| (0..chunk.len()).map(|index| chunk.row(index).unwrap()))
        .collect()
}

fn row(key: i64, value: &str) -> Vec<Value> {
    vec![Value::Int(key), Value::Text(value.to_string())]
}

fn nullable_row(key: Option<i64>, value: &str) -> Vec<Value> {
    vec![key.map_or(Value::Null, Value::Int), Value::Text(value.to_string())]
}

#[test]
fn inner_join_keeps_only_matches() {
    let rows = run(
        JoinType::Inner,
        vec![row(1, "a"), row(2, "b"), row(3, "c")],
        vec![row(2, "x"), row(4, "y")],
        true,
    );
    assert_eq!(rows, vec![vec![
        Value::Int(2),
        Value::Text("b".into()),
        Value::Int(2),
        Value::Text("x".into()),
    ]]);
}

#[test]
fn left_join_pads_unmatched_left_rows() {
    let rows = run(
        JoinType::Left,
        vec![row(1, "a"), row(2, "b")],
        vec![row(2, "x")],
        true,
    );
    assert_eq!(
        rows,
        vec![
            vec![Value::Int(1), Value::Text("a".into()), Value::Null, Value::Null],
            vec![
                Value::Int(2),
                Value::Text("b".into()),
                Value::Int(2),
                Value::Text("x".into())
            ],
        ]
    );
}

#[test]
fn right_join_pads_unmatched_right_rows() {
    let rows = run(
        JoinType::Right,
        vec![row(2, "b")],
        vec![row(2, "x"), row(4, "y")],
        true,
    );
    assert_eq!(
        rows,
        vec![
            vec![
                Value::Int(2),
                Value::Text("b".into()),
                Value::Int(2),
                Value::Text("x".into())
            ],
            vec![Value::Null, Value::Null, Value::Int(4), Value::Text("y".into())],
        ]
    );
}

#[test]
fn full_join_pads_both_sides() {
    let rows = run(
        JoinType::Full,
        vec![row(1, "a"), row(2, "b")],
        vec![row(2, "x"), row(4, "y")],
        true,
    );
    assert_eq!(rows.len(), 3);
    assert!(rows.contains(&vec![
        Value::Int(1),
        Value::Text("a".into()),
        Value::Null,
        Value::Null
    ]));
    assert!(rows.contains(&vec![
        Value::Int(2),
        Value::Text("b".into()),
        Value::Int(2),
        Value::Text("x".into())
    ]));
    assert!(rows.contains(&vec![
        Value::Null,
        Value::Null,
        Value::Int(4),
        Value::Text("y".into())
    ]));
}

#[test]
fn cross_join_is_the_cartesian_product() {
    let rows = run(
        JoinType::Cross,
        vec![row(1, "a"), row(2, "b")],
        vec![row(3, "x"), row(4, "y")],
        true,
    );
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().all(|row| !row.iter().any(Value::is_null)));
}

#[test]
fn null_keys_never_match_in_equality_joins() {
    let left = vec![row(1, "a"), nullable_row(None, "n")];
    let right = vec![nullable_row(None, "x"), row(1, "y")];

    let inner = run(JoinType::Inner, left.clone(), right.clone(), true);
    assert_eq!(inner.len(), 1);
    assert_eq!(inner[0][0], Value::Int(1));

    let left_join = run(JoinType::Left, left, right, true);
    assert_eq!(left_join.len(), 2);
    assert!(left_join.contains(&vec![
        Value::Null,
        Value::Text("n".into()),
        Value::Null,
        Value::Null
    ]));
}

#[test]
fn empty_inputs_use_the_schema_width_for_null_padding() {
    let rows = run(
        JoinType::Left,
        vec![row(1, "a"), row(2, "b")],
        Vec::new(),
        true,
    );
    assert_eq!(
        rows,
        vec![
            vec![Value::Int(1), Value::Text("a".into()), Value::Null, Value::Null],
            vec![Value::Int(2), Value::Text("b".into()), Value::Null, Value::Null],
        ]
    );
}

#[test]
fn non_hash_outer_join_is_an_explicit_boundary() {
    let plan = plan_kind(JoinType::Left, JoinKind::NestedLoop, &[0, 0], true);
    let mut runtime = JoinRuntime {
        left: vec![row(1, "a")],
        right: vec![row(2, "x")],
    };
    let mut sink = CollectSink::default();
    let error = Vm::new()
        .execute_dag(&plan, FragmentId(0), &mut runtime, &mut sink)
        .expect_err("non-hash outer join needs a host runtime");
    assert!(error.contains("requires a host runtime"), "{error}");
}
