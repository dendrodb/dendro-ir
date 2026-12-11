//! T4: ORDER BY NULLS FIRST/LAST reaches the reference VM sort.

use dendro_ir::exec_plan::{
    ExecOp, ExecutionPlan, Fragment, FragmentId, PortRef, SinkKind, SourceKind,
};
use dendro_ir::memo::{PhysicalProperties, SortKey};
use dendro_ir::scalar::Value;
use dendro_ir::vm::{Chunk, ChunkSource, FlowControl, Runtime, Sink, Vm, VmError};

struct Fixed(Option<Chunk>);

impl ChunkSource for Fixed {
    fn next(&mut self) -> Result<Option<Chunk>, VmError> {
        Ok(self.0.take())
    }
}

struct Rows;

impl Runtime for Rows {
    fn open_source(&mut self, _operator: &dendro_ir::exec_plan::Operator) -> Result<Box<dyn ChunkSource>, VmError> {
        Ok(Box::new(Fixed(Some(
            Chunk::new(vec![vec![Value::Null, Value::Int(1), Value::Int(2)]]).unwrap(),
        ))))
    }

    fn filter(&mut self, _operator: &dendro_ir::exec_plan::Operator, chunk: Chunk) -> Result<Chunk, VmError> {
        Ok(chunk)
    }

    fn project(&mut self, _operator: &dendro_ir::exec_plan::Operator, chunk: Chunk) -> Result<Chunk, VmError> {
        Ok(chunk)
    }
}

#[derive(Default)]
struct Collect(Vec<Value>);

impl Sink for Collect {
    fn push(&mut self, chunk: Chunk) -> Result<FlowControl, VmError> {
        for index in 0..chunk.len() {
            self.0.push(chunk.row(index).unwrap()[0].clone());
        }
        Ok(FlowControl::Continue)
    }
}

fn run(descending: bool, nulls_first: bool) -> Vec<Value> {
    let mut fragment = Fragment::new(FragmentId(0));
    let source = fragment.add_operator(ExecOp::Source(SourceKind::Values));
    let sort = fragment.add_operator(ExecOp::Sort);
    fragment.operator_mut(sort).inputs = vec![PortRef::new(source, 0)];
    fragment.operator_mut(sort).properties = Some(PhysicalProperties::ordered(vec![SortKey {
        column: 0,
        descending,
        nulls_first,
    }]));
    let sink = fragment.add_operator(ExecOp::Sink(SinkKind::Result));
    fragment.operator_mut(sink).inputs = vec![PortRef::new(sort, 0)];
    fragment.sources.push(source);
    fragment.sinks.push(sink);
    let mut plan = ExecutionPlan::new(FragmentId(0));
    plan.add_fragment(fragment);

    let mut sink = Collect::default();
    Vm::new()
        .execute_dag(&plan, FragmentId(0), &mut Rows, &mut sink)
        .expect("sort executes");
    sink.0
}

#[test]
fn nulls_first_ascending() {
    assert_eq!(
        run(false, true),
        vec![Value::Null, Value::Int(1), Value::Int(2)]
    );
}

#[test]
fn nulls_last_ascending() {
    assert_eq!(
        run(false, false),
        vec![Value::Int(1), Value::Int(2), Value::Null]
    );
}

#[test]
fn nulls_first_descending() {
    assert_eq!(
        run(true, true),
        vec![Value::Null, Value::Int(2), Value::Int(1)]
    );
}

#[test]
fn nulls_last_descending() {
    assert_eq!(
        run(true, false),
        vec![Value::Int(2), Value::Int(1), Value::Null]
    );
}
