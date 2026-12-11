use dendro_ir::exec_plan::{
    ExecOp, ExecutionPlan, Fragment, FragmentId, JoinKind, JoinType, Operator, PortRef, SinkKind,
    SourceKind,
};
use dendro_ir::scalar::Value;
use dendro_ir::vm::{Chunk, ChunkSource, FlowControl, Runtime, Sink, Vm, VmError};

struct VecSource {
    chunks: Vec<Chunk>,
    index: usize,
}

impl ChunkSource for VecSource {
    fn next(&mut self) -> Result<Option<Chunk>, VmError> {
        let chunk = self.chunks.get(self.index).cloned();
        self.index += 1;
        Ok(chunk)
    }
}

struct JoinRuntime;

impl Runtime for JoinRuntime {
    fn open_source(&mut self, operator: &Operator) -> Result<Box<dyn ChunkSource>, VmError> {
        let chunks = match operator.op {
            ExecOp::Source(SourceKind::CurrentPoint) => vec![Chunk::new(vec![
                vec![Value::Int(1), Value::Int(2)],
                vec![Value::Text("a".to_string()), Value::Text("b".to_string())],
            ])?],
            ExecOp::Source(SourceKind::Values) => vec![Chunk::new(vec![
                vec![Value::Int(2), Value::Int(3)],
                vec![Value::Text("x".to_string()), Value::Text("y".to_string())],
            ])?],
            _ => return Err("unexpected source".to_string()),
        };
        Ok(Box::new(VecSource { chunks, index: 0 }))
    }

    fn filter(&mut self, _operator: &Operator, _chunk: Chunk) -> Result<Chunk, VmError> {
        Err("filter not used".to_string())
    }

    fn project(&mut self, _operator: &Operator, _chunk: Chunk) -> Result<Chunk, VmError> {
        Err("project not used".to_string())
    }

    fn join(
        &mut self,
        _operator: &Operator,
        left: Vec<Chunk>,
        right: Vec<Chunk>,
    ) -> Result<Vec<Chunk>, VmError> {
        let mut left_columns = Vec::new();
        let mut right_columns = Vec::new();
        for chunk in left {
            for index in 0..chunk.len() {
                let row = chunk.row(index).unwrap();
                left_columns.push(row);
            }
        }
        for chunk in right {
            for index in 0..chunk.len() {
                let row = chunk.row(index).unwrap();
                right_columns.push(row);
            }
        }
        let mut columns: Vec<Vec<Value>> = vec![Vec::new(); 4];
        for left_row in &left_columns {
            for right_row in &right_columns {
                if left_row[0] == right_row[0] {
                    columns[0].push(left_row[0].clone());
                    columns[1].push(left_row[1].clone());
                    columns[2].push(right_row[0].clone());
                    columns[3].push(right_row[1].clone());
                }
            }
        }
        Ok(vec![Chunk::new(columns)?])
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

#[test]
fn dag_vm_executes_builtin_hash_join() {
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
    let mut runtime = JoinRuntime;
    let mut output = CollectSink::default();
    let stats = Vm::new()
        .execute_dag(&plan, FragmentId(0), &mut runtime, &mut output)
        .unwrap();
    assert_eq!(stats.rows, 1);
    let rows: Vec<Vec<Value>> = output
        .chunks
        .iter()
        .flat_map(|chunk| (0..chunk.len()).map(|index| chunk.row(index).unwrap()))
        .collect();
    assert_eq!(
        rows,
        vec![vec![
            Value::Int(2),
            Value::Text("b".to_string()),
            Value::Int(2),
            Value::Text("x".to_string()),
        ]]
    );
}
