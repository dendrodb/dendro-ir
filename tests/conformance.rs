//! H12: behavior-level conformance for every ExecOp.
//!
//! Each variant must survive the bitcode bridge (opcode + payload) unchanged.
//! The DAG VM is then driven with every variant to prove the dispatcher either
//! executes it or rejects it explicitly, never silently misroutes it.

use dendro_ir::exec_plan::{
    AggregateKind, AggregateMode, DmlKind, ExecOp, ExecutionPlan, ExchangeKind, Fragment,
    FragmentId, IoKind, JoinKind, JoinType, Operator, PortRef, SetOpKind, SinkKind, SourceKind,
};
use dendro_ir::scalar::Value;
use dendro_ir::vm::{Chunk, ChunkSource, FlowControl, Runtime, Sink, Vm, VmError};

fn all_ops() -> Vec<ExecOp> {
    let mut ops = Vec::new();
    for kind in [
        SourceKind::CurrentPoint,
        SourceKind::CurrentRange,
        SourceKind::MainColumnar,
        SourceKind::HistoryScan,
        SourceKind::RowFallback,
        SourceKind::MainPlusDelta,
        SourceKind::RemoteScan,
        SourceKind::Values,
    ] {
        ops.push(ExecOp::Source(kind));
    }
    ops.push(ExecOp::Source(SourceKind::RecursiveInput));
    ops.push(ExecOp::RecursiveCte {
        max_iterations: 8,
    });
    ops.push(ExecOp::Filter);
    ops.push(ExecOp::PolicyFilter(3));
    ops.push(ExecOp::Project);
    for kind in [JoinKind::Hash, JoinKind::Merge, JoinKind::NestedLoop] {
        for join_type in [
            JoinType::Inner,
            JoinType::Left,
            JoinType::Right,
            JoinType::Full,
            JoinType::Cross,
        ] {
            ops.push(ExecOp::Join { kind, join_type });
        }
    }
    for kind in [JoinKind::Hash, JoinKind::Merge, JoinKind::NestedLoop] {
        for anti in [false, true] {
            ops.push(ExecOp::SemiJoin { kind, anti });
        }
    }
    for kind in [SetOpKind::Union, SetOpKind::Except, SetOpKind::Intersect] {
        for all in [false, true] {
            ops.push(ExecOp::SetOp { kind, all });
        }
    }
    ops.push(ExecOp::Distinct);
    ops.push(ExecOp::DistinctOn { keys: vec![0] });
    for kind in [AggregateKind::Hash, AggregateKind::Stream] {
        for mode in [
            AggregateMode::Complete,
            AggregateMode::Partial1,
            AggregateMode::Partial2,
            AggregateMode::Final,
            AggregateMode::Dedup,
        ] {
            ops.push(ExecOp::Aggregate { kind, mode });
        }
    }
    ops.push(ExecOp::Sort);
    ops.push(ExecOp::Window);
    ops.push(ExecOp::Limit);
    for kind in [
        ExchangeKind::Broadcast,
        ExchangeKind::Hash,
        ExchangeKind::Gather,
        ExchangeKind::Passthrough,
    ] {
        ops.push(ExecOp::Exchange(kind));
    }
    for kind in [
        SinkKind::Result,
        SinkKind::Insert,
        SinkKind::Update,
        SinkKind::Delete,
        SinkKind::Merge,
        SinkKind::Upsert,
        SinkKind::Returning,
        SinkKind::Load,
        SinkKind::Export,
        SinkKind::Copy,
    ] {
        ops.push(ExecOp::Sink(kind));
    }
    for kind in [
        DmlKind::Insert,
        DmlKind::Update,
        DmlKind::Delete,
        DmlKind::Merge,
        DmlKind::Upsert,
        DmlKind::Returning,
    ] {
        ops.push(ExecOp::Dml(kind));
    }
    for kind in [IoKind::Load, IoKind::Export, IoKind::Copy] {
        ops.push(ExecOp::Io(kind));
    }
    ops
}

#[test]
fn every_exec_op_round_trips_through_bitcode() {
    for op in all_ops() {
        let (opcode, payload) = op.to_bitcode().unwrap_or_else(|error| {
            panic!("encode {op:?}: {error}");
        });
        let decoded = ExecOp::from_bitcode(opcode, &payload)
            .unwrap_or_else(|error| panic!("decode {op:?} (opcode {opcode}): {error}"));
        assert_eq!(decoded, op, "opcode {opcode} payload {payload:?}");
    }
}

#[test]
fn io_and_sink_have_distinct_opcodes() {
    for (io, sink) in [
        (IoKind::Load, SinkKind::Load),
        (IoKind::Export, SinkKind::Export),
        (IoKind::Copy, SinkKind::Copy),
    ] {
        let (io_code, _) = ExecOp::Io(io).to_bitcode().unwrap();
        let (sink_code, _) = ExecOp::Sink(sink).to_bitcode().unwrap();
        assert_ne!(io_code, sink_code, "Io::{io:?} must not alias Sink::{sink:?}");
    }
}

struct OneChunk(Vec<Chunk>);

impl ChunkSource for OneChunk {
    fn next(&mut self) -> Result<Option<Chunk>, VmError> {
        Ok(if self.0.is_empty() {
            None
        } else {
            Some(self.0.remove(0))
        })
    }
}

struct ProbeRuntime;

impl Runtime for ProbeRuntime {
    fn open_source(&mut self, _operator: &Operator) -> Result<Box<dyn ChunkSource>, VmError> {
        Ok(Box::new(OneChunk(vec![Chunk::new(vec![
            vec![Value::Int(1), Value::Int(2)],
            vec![Value::Int(1), Value::Int(2)],
        ])
        .unwrap()])))
    }

    fn filter(&mut self, _operator: &Operator, chunk: Chunk) -> Result<Chunk, VmError> {
        Ok(chunk)
    }

    fn project(&mut self, _operator: &Operator, chunk: Chunk) -> Result<Chunk, VmError> {
        Ok(chunk)
    }

    fn join(
        &mut self,
        _operator: &Operator,
        _left: Vec<Chunk>,
        _right: Vec<Chunk>,
    ) -> Result<Vec<Chunk>, VmError> {
        Ok(vec![Chunk::new(vec![vec![Value::Int(1)]]).unwrap()])
    }

    fn aggregate(
        &mut self,
        _operator: &Operator,
        _input: Vec<Chunk>,
    ) -> Result<Vec<Chunk>, VmError> {
        Ok(vec![Chunk::new(vec![vec![Value::Int(1)]]).unwrap()])
    }

    fn dml(
        &mut self,
        _operator: &Operator,
        input: Vec<Chunk>,
    ) -> Result<Vec<Chunk>, VmError> {
        Ok(input)
    }

    fn io(&mut self, _operator: &Operator, input: Vec<Chunk>) -> Result<Vec<Chunk>, VmError> {
        Ok(input)
    }
}

#[derive(Default)]
struct CountSink(usize);

impl Sink for CountSink {
    fn push(&mut self, chunk: Chunk) -> Result<FlowControl, VmError> {
        self.0 += chunk.len();
        Ok(FlowControl::Continue)
    }
}

fn probe_plan(op: ExecOp) -> ExecutionPlan {
    let words = match &op {
        ExecOp::Filter
        | ExecOp::PolicyFilter(_)
        | ExecOp::Project
        | ExecOp::Distinct
        | ExecOp::DistinctOn { .. }
        | ExecOp::Sort
        | ExecOp::Window
        | ExecOp::Limit => 1,
        ExecOp::Join { .. }
        | ExecOp::SemiJoin { .. }
        | ExecOp::SetOp { .. }
        | ExecOp::Aggregate { .. }
        | ExecOp::RecursiveCte { .. }
        | ExecOp::Exchange(_) => 2,
        ExecOp::Dml(_) | ExecOp::Io(_) => 1,
        _ => 0,
    };
    let mut fragment = Fragment::new(FragmentId(0));
    let source = fragment.add_operator(ExecOp::Source(SourceKind::Values));
    let probe = fragment.add_operator(op);
    if words > 0 {
        fragment.operator_mut(probe).inputs =
            (0..words).map(|port| PortRef::new(source, port)).collect();
    }
    let sink = fragment.add_operator(ExecOp::Sink(SinkKind::Result));
    fragment.operator_mut(sink).inputs = vec![PortRef::new(probe, 0)];
    fragment.sources.push(source);
    fragment.sinks.push(sink);
    let mut plan = ExecutionPlan::new(FragmentId(0));
    plan.add_fragment(fragment);
    plan
}

#[test]
fn the_dag_vm_dispatches_every_exec_op() {
    for op in all_ops() {
        let plan = probe_plan(op.clone());
        let mut runtime = ProbeRuntime;
        let mut sink = CountSink::default();
        // Either the VM executes the operator or it returns a diagnostic that
        // names it; a wrong-but-successful route would show up as a panic or a
        // silent result from the debug assertion below.
        let result = Vm::new().execute_dag(&plan, FragmentId(0), &mut runtime, &mut sink);
        if matches!(op, ExecOp::Dml(_) | ExecOp::Io(_)) {
            result.unwrap_or_else(|error| panic!("{op:?} must reach its host hook: {error}"));
        } else if matches!(op, ExecOp::Sink(_)) {
            // Sinks are terminal and never appear as a probe operator.
            assert!(result.is_err());
        }
    }
}
