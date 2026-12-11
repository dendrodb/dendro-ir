//! A10: the Arrow executor states its unsupported surface explicitly.

use dendro_ir::arrow_chunk::ArrowChunk;
use dendro_ir::exec_plan::{
    ExecOp, ExecutionPlan, Fragment, FragmentId, JoinKind, JoinType, Operator, PortRef, SinkKind,
    SourceKind,
};
use dendro_ir::scalar::Value;
use dendro_ir::vm::{
    ArrowChunkSource, ArrowRuntime, ArrowSink, ArrowVm, Chunk, FlowControl, VmError,
};

struct Empty;
impl ArrowChunkSource for Empty {
    fn next(&mut self) -> Result<Option<ArrowChunk>, VmError> {
        Ok(None)
    }
}

struct Runtime;
impl ArrowRuntime for Runtime {
    fn open_source(&mut self, _operator: &Operator) -> Result<Box<dyn ArrowChunkSource>, VmError> {
        Ok(Box::new(Empty))
    }
    fn filter(&mut self, _operator: &Operator, chunk: ArrowChunk) -> Result<ArrowChunk, VmError> {
        Ok(chunk)
    }
    fn project(&mut self, _operator: &Operator, chunk: ArrowChunk) -> Result<ArrowChunk, VmError> {
        Ok(chunk)
    }
}

#[derive(Default)]
struct Sink(usize);
impl ArrowSink for Sink {
    fn push(&mut self, chunk: ArrowChunk) -> Result<FlowControl, VmError> {
        self.0 += chunk.to_value_chunk()?.len();
        Ok(FlowControl::Continue)
    }
}

fn probe(op: ExecOp, inputs: usize) -> ExecutionPlan {
    let mut fragment = Fragment::new(FragmentId(0));
    let source = fragment.add_operator(ExecOp::Source(SourceKind::Values));
    let probe = fragment.add_operator(op);
    fragment.operator_mut(probe).inputs =
        (0..inputs).map(|port| PortRef::new(source, port as u16)).collect();
    let sink = fragment.add_operator(ExecOp::Sink(SinkKind::Result));
    fragment.operator_mut(sink).inputs = vec![PortRef::new(probe, 0)];
    fragment.sources.push(source);
    fragment.sinks.push(sink);
    let mut plan = ExecutionPlan::new(FragmentId(0));
    plan.add_fragment(fragment);
    plan
}

fn error_of(plan: &ExecutionPlan) -> String {
    let mut sink = Sink::default();
    ArrowVm::new()
        .execute_dag(plan, FragmentId(0), &mut Runtime, &mut sink)
        .expect_err("operator must be explicitly unsupported")
}

#[test]
fn recursive_cte_is_explicitly_unsupported_in_arrow() {
    let plan = probe(
        ExecOp::RecursiveCte {
            max_iterations: 4,
        },
        2,
    );
    assert!(error_of(&plan).contains("not implemented"));
}

#[test]
fn distinct_on_is_explicitly_unsupported_in_arrow() {
    let plan = probe(ExecOp::DistinctOn { keys: vec![0] }, 1);
    assert!(error_of(&plan).contains("not implemented"));
}

#[test]
fn every_non_inner_join_requires_a_host_runtime_in_arrow() {
    for join_type in [
        JoinType::Left,
        JoinType::Right,
        JoinType::Full,
        JoinType::Cross,
        JoinType::Lateral,
    ] {
        let plan = probe(
            ExecOp::Join {
                kind: JoinKind::Hash,
                join_type,
            },
            2,
        );
        assert!(
            error_of(&plan).contains("host runtime"),
            "{join_type:?} must be explicit"
        );
    }
}

#[test]
fn array_values_are_explicitly_unsupported_in_arrow() {
    let chunk = Chunk::new(vec![vec![Value::Array(vec![Value::Int(1)])]]).unwrap();
    let error = ArrowChunk::from_value_chunk(&chunk).expect_err("arrays are not columnar");
    assert!(error.contains("array values"), "{error}");
}

#[test]
fn recursive_input_is_rejected_outside_a_cte_in_arrow() {
    let plan = probe(ExecOp::Source(SourceKind::RecursiveInput), 0);
    assert!(error_of(&plan).contains("recursive CTE"));
}
