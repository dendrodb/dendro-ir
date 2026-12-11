use dendro_ir::arrow_chunk::ArrowChunk;
use dendro_ir::exec_plan::{
    AggregateKind, AggregateMode, ExecOp, ExecutionPlan, Fragment, FragmentId, JoinKind, JoinType,
    Operator, PortRef, SinkKind, SourceKind,
};
use dendro_ir::scalar::Value;
use dendro_ir::vm::{
    ArrowChunkSource, ArrowRuntime, ArrowSink, ArrowVm, Chunk, FlowControl, VmError,
};

struct Source {
    chunks: Vec<ArrowChunk>,
    index: usize,
}

impl ArrowChunkSource for Source {
    fn next(&mut self) -> Result<Option<ArrowChunk>, VmError> {
        let chunk = self.chunks.get(self.index).cloned();
        self.index += 1;
        Ok(chunk)
    }
}

struct Runtime;

impl ArrowRuntime for Runtime {
    fn open_source(&mut self, operator: &Operator) -> Result<Box<dyn ArrowChunkSource>, VmError> {
        let chunk = match operator.op {
            ExecOp::Source(SourceKind::CurrentPoint) => Chunk::new(vec![vec![
                Value::Int(1),
                Value::Int(2),
            ]])?,
            ExecOp::Source(SourceKind::Values) => Chunk::new(vec![vec![
                Value::Int(2),
                Value::Int(3),
            ]])?,
            _ => return Err("unexpected source".to_string()),
        };
        Ok(Box::new(Source {
            chunks: vec![ArrowChunk::from_value_chunk(&chunk)?],
            index: 0,
        }))
    }

    fn filter(
        &mut self,
        _operator: &Operator,
        chunk: ArrowChunk,
    ) -> Result<ArrowChunk, VmError> {
        Ok(chunk)
    }

    fn project(
        &mut self,
        _operator: &Operator,
        chunk: ArrowChunk,
    ) -> Result<ArrowChunk, VmError> {
        Ok(chunk)
    }

    fn join(
        &mut self,
        _operator: &Operator,
        left: Vec<ArrowChunk>,
        right: Vec<ArrowChunk>,
    ) -> Result<Vec<ArrowChunk>, VmError> {
        let left_values = left[0].to_value_chunk()?;
        let right_values = right[0].to_value_chunk()?;
        let mut rows = Vec::new();
        for left_index in 0..left_values.len() {
            let left_row = left_values.row(left_index).unwrap();
            for right_index in 0..right_values.len() {
                let right_row = right_values.row(right_index).unwrap();
                if left_row[0] == right_row[0] {
                    rows.push(vec![left_row[0].clone(), right_row[0].clone()]);
                }
            }
        }
        let columns = if rows.is_empty() {
            vec![Vec::new(), Vec::new()]
        } else {
            vec![
                rows.iter().map(|row| row[0].clone()).collect(),
                rows.iter().map(|row| row[1].clone()).collect(),
            ]
        };
        Ok(vec![ArrowChunk::from_value_chunk(&Chunk::new(columns)?)?])
    }

    fn aggregate(
        &mut self,
        _operator: &Operator,
        input: Vec<ArrowChunk>,
    ) -> Result<Vec<ArrowChunk>, VmError> {
        Ok(input)
    }
}

#[derive(Default)]
struct Sink {
    chunks: Vec<ArrowChunk>,
}

impl ArrowSink for Sink {
    fn push(&mut self, chunk: ArrowChunk) -> Result<FlowControl, VmError> {
        self.chunks.push(chunk);
        Ok(FlowControl::Continue)
    }
}

fn join_plan() -> ExecutionPlan {
    let mut fragment = Fragment::new(FragmentId(0));
    let left = fragment.add_operator(ExecOp::Source(SourceKind::CurrentPoint));
    let right = fragment.add_operator(ExecOp::Source(SourceKind::Values));
    let join = fragment.add_operator(ExecOp::Join {
        kind: JoinKind::Hash,
        join_type: JoinType::Inner,
    });
    fragment.operator_mut(join).inputs = vec![PortRef::new(left, 0), PortRef::new(right, 0)];
    let sink = fragment.add_operator(ExecOp::Sink(SinkKind::Result));
    fragment.operator_mut(sink).inputs = vec![PortRef::new(join, 0)];
    fragment.sources.push(left);
    fragment.sources.push(right);
    fragment.sinks.push(sink);
    let mut plan = ExecutionPlan::new(FragmentId(0));
    plan.add_fragment(fragment);
    plan
}

#[test]
fn arrow_dag_vm_join() {
    let plan = join_plan();
    let mut sink = Sink::default();
    let stats = ArrowVm::new()
        .execute_dag(&plan, FragmentId(0), &mut Runtime, &mut sink)
        .unwrap();
    assert_eq!(stats.rows, 1);
    assert_eq!(sink.chunks.len(), 1);
}

#[test]
fn arrow_dag_vm_aggregate() {
    let mut fragment = Fragment::new(FragmentId(0));
    let source = fragment.add_operator(ExecOp::Source(SourceKind::Values));
    let aggregate = fragment.add_operator(ExecOp::Aggregate {
        kind: AggregateKind::Hash,
        mode: AggregateMode::Complete,
    });
    fragment.operator_mut(aggregate).inputs = vec![PortRef::new(source, 0)];
    let sink = fragment.add_operator(ExecOp::Sink(SinkKind::Result));
    fragment.operator_mut(sink).inputs = vec![PortRef::new(aggregate, 0)];
    fragment.sources.push(source);
    fragment.sinks.push(sink);
    let mut plan = ExecutionPlan::new(FragmentId(0));
    plan.add_fragment(fragment);

    let mut sink = Sink::default();
    let stats = ArrowVm::new()
        .execute_dag(&plan, FragmentId(0), &mut Runtime, &mut sink)
        .unwrap();
    assert_eq!(stats.rows, 2);
}
