use dendro_ir::exec_plan::{
    ExecOp, ExecutionPlan, Fragment, FragmentId, OperatorId, PortRef, SinkKind, SourceKind,
};
use dendro_ir::policy::{PolicyCatalog, PolicyCommand, PolicySession, PolicySpec};
use dendro_ir::rls;
use dendro_ir::scalar::{CompareOp, ScalarProgram, ScalarStep, Value};
use dendro_ir::vm::{Chunk, ChunkSource, FlowControl, Runtime, Sink, Vm, VmError};

struct Table {
    chunks: Vec<Chunk>,
    next: usize,
}

impl ChunkSource for Table {
    fn next(&mut self) -> Result<Option<Chunk>, VmError> {
        let chunk = self.chunks.get(self.next).cloned();
        self.next += 1;
        Ok(chunk)
    }
}

struct ScanRuntime;

impl Runtime for ScanRuntime {
    fn open_source(
        &mut self,
        _operator: &dendro_ir::exec_plan::Operator,
    ) -> Result<Box<dyn ChunkSource>, VmError> {
        let chunk = Chunk::new(vec![
            vec![Value::Int(1), Value::Int(2), Value::Int(3)],
            vec![
                Value::Text("a".to_string()),
                Value::Text("b".to_string()),
                Value::Text("c".to_string()),
            ],
            vec![Value::Bool(true), Value::Bool(true), Value::Bool(false)],
        ])?;
        Ok(Box::new(Table {
            chunks: vec![chunk],
            next: 0,
        }))
    }

    fn filter(
        &mut self,
        _operator: &dendro_ir::exec_plan::Operator,
        chunk: Chunk,
    ) -> Result<Chunk, VmError> {
        Ok(chunk)
    }

    fn project(
        &mut self,
        _operator: &dendro_ir::exec_plan::Operator,
        chunk: Chunk,
    ) -> Result<Chunk, VmError> {
        Ok(chunk)
    }
}

#[derive(Default)]
struct Collect {
    chunks: Vec<Chunk>,
}

impl Sink for Collect {
    fn push(&mut self, chunk: Chunk) -> Result<FlowControl, VmError> {
        self.chunks.push(chunk);
        Ok(FlowControl::Continue)
    }
}

fn scan_plan() -> (ExecutionPlan, FragmentId, OperatorId) {
    let mut fragment = Fragment::new(FragmentId(0));
    let scan = fragment.add_operator(ExecOp::Source(SourceKind::CurrentPoint));
    let sink = fragment.add_operator(ExecOp::Sink(SinkKind::Result));
    fragment.operator_mut(sink).inputs = vec![PortRef::new(scan, 0)];
    fragment.sources.push(scan);
    fragment.sinks.push(sink);
    let mut plan = ExecutionPlan::new(FragmentId(0));
    let id = plan.add_fragment(fragment);
    (plan, id, scan)
}

fn session() -> PolicySession {
    PolicySession {
        role: "app".to_string(),
        is_owner: false,
        has_bypass: false,
        row_security_enabled: true,
    }
}

fn eq_text(column: u32, text: &str) -> ScalarProgram {
    ScalarProgram::new(vec![
        ScalarStep::Column(column),
        ScalarStep::Const(Value::Text(text.to_string())),
        ScalarStep::Compare(CompareOp::Eq),
        ScalarStep::Return,
    ])
}

fn is_true(column: u32) -> ScalarProgram {
    ScalarProgram::new(vec![
        ScalarStep::Column(column),
        ScalarStep::Const(Value::Bool(true)),
        ScalarStep::Compare(CompareOp::Eq),
        ScalarStep::Return,
    ])
}

fn ids(sink: &Collect) -> Vec<i64> {
    sink.chunks
        .iter()
        .flat_map(|chunk| (0..chunk.len()).map(move |index| chunk.row(index).unwrap()))
        .map(|row| row[0].as_i64().unwrap())
        .collect()
}

fn run(plan: &ExecutionPlan) -> Vec<i64> {
    let mut sink = Collect::default();
    Vm::new()
        .execute(plan, FragmentId(0), &mut ScanRuntime, &mut sink)
        .unwrap();
    ids(&sink)
}

fn inject(
    plan: &mut ExecutionPlan,
    fragment: FragmentId,
    scan: OperatorId,
    catalog: &PolicyCatalog,
) -> Result<Option<rls::RlsInjection>, String> {
    rls::inject(
        plan,
        fragment,
        scan,
        catalog,
        &session(),
        "docs",
        PolicyCommand::Select,
    )
}

#[test]
fn permissive_policies_combine_with_or() {
    let (mut plan, fragment, scan) = scan_plan();
    let owner_a = plan.add_scalar_program(eq_text(1, "a"));
    let owner_b = plan.add_scalar_program(eq_text(1, "b"));
    let mut catalog = PolicyCatalog::new();
    catalog.set_table_security("docs", true, false);
    catalog.add(PolicySpec::new(1, "docs", PolicyCommand::Select).with_using(owner_a));
    catalog.add(PolicySpec::new(2, "docs", PolicyCommand::Select).with_using(owner_b));
    let injection = inject(&mut plan, fragment, scan, &catalog).unwrap().unwrap();
    assert_eq!(injection.policy_ids, vec![1, 2]);
    assert!(!injection.denied);
    assert!(injection.uses_barrier);
    assert_eq!(run(&plan), vec![1, 2]);
}

#[test]
fn restrictive_policies_combine_with_and() {
    let (mut plan, fragment, scan) = scan_plan();
    let any = plan.add_scalar_program(ScalarProgram::constant(true));
    let flag = plan.add_scalar_program(is_true(2));
    let mut restrictive = PolicySpec::new(2, "docs", PolicyCommand::Select).with_using(flag);
    restrictive.permissive = false;
    let mut catalog = PolicyCatalog::new();
    catalog.set_table_security("docs", true, false);
    catalog.add(PolicySpec::new(1, "docs", PolicyCommand::Select).with_using(any));
    catalog.add(restrictive);
    let injection = inject(&mut plan, fragment, scan, &catalog).unwrap().unwrap();
    assert_eq!(injection.policy_ids, vec![1, 2]);
    assert_eq!(run(&plan), vec![1, 2]);
}

#[test]
fn enabled_table_without_policies_denies_everything() {
    let (mut plan, fragment, scan) = scan_plan();
    let mut catalog = PolicyCatalog::new();
    catalog.set_table_security("docs", true, false);
    let injection = inject(&mut plan, fragment, scan, &catalog).unwrap().unwrap();
    assert!(injection.denied);
    assert!(run(&plan).is_empty());
}

#[test]
fn owner_is_exempt_and_row_security_off_is_an_error() {
    let (mut plan, fragment, scan) = scan_plan();
    let mut catalog = PolicyCatalog::new();
    catalog.set_table_security("docs", true, false);
    let mut owner = session();
    owner.is_owner = true;
    let exempt = rls::inject(
        &mut plan,
        fragment,
        scan,
        &catalog,
        &owner,
        "docs",
        PolicyCommand::Select,
    )
    .unwrap();
    assert!(exempt.is_none());

    let mut closed = session();
    closed.row_security_enabled = false;
    assert!(rls::inject(
        &mut plan,
        fragment,
        scan,
        &catalog,
        &closed,
        "docs",
        PolicyCommand::Select,
    )
    .is_err());
}

#[test]
fn injection_rewires_existing_consumers() {
    let mut fragment = Fragment::new(FragmentId(0));
    let scan = fragment.add_operator(ExecOp::Source(SourceKind::CurrentPoint));
    let project = fragment.add_operator(ExecOp::Project);
    fragment.operator_mut(project).inputs = vec![PortRef::new(scan, 0)];
    let sink = fragment.add_operator(ExecOp::Sink(SinkKind::Result));
    fragment.operator_mut(sink).inputs = vec![PortRef::new(project, 0)];
    fragment.sources.push(scan);
    fragment.sinks.push(sink);
    let mut plan = ExecutionPlan::new(FragmentId(0));
    let fragment = plan.add_fragment(fragment);

    let owner_a = plan.add_scalar_program(eq_text(1, "a"));
    let mut catalog = PolicyCatalog::new();
    catalog.set_table_security("docs", true, false);
    catalog.add(PolicySpec::new(1, "docs", PolicyCommand::Select).with_using(owner_a));
    let injection = inject(&mut plan, fragment, scan, &catalog).unwrap().unwrap();
    assert_eq!(injection.operator, OperatorId(1));
    assert_eq!(
        plan.fragment(fragment).operator(OperatorId(2)).inputs,
        vec![PortRef::new(OperatorId(1), 0)]
    );
    assert_eq!(plan.fragment(fragment).sinks, vec![OperatorId(3)]);
    assert!(plan.validate().is_ok());
    assert_eq!(run(&plan), vec![1]);
}

#[test]
fn injected_plan_survives_bitcode_roundtrip() {
    let (mut plan, fragment, scan) = scan_plan();
    let owner_a = plan.add_scalar_program(eq_text(1, "a"));
    let owner_c = plan.add_scalar_program(eq_text(1, "c"));
    let mut catalog = PolicyCatalog::new();
    catalog.set_table_security("docs", true, false);
    catalog.add(PolicySpec::new(7, "docs", PolicyCommand::Select).with_using(owner_a));
    catalog.add(PolicySpec::new(8, "docs", PolicyCommand::Select).with_using(owner_c));
    inject(&mut plan, fragment, scan, &catalog).unwrap().unwrap();
    let program = plan.to_bitcode().unwrap();
    assert_eq!(program.policies[0].members, vec![7, 8]);
    let bytes = dendro_ir::bitcode::encode(&program).unwrap();
    let decoded = dendro_ir::bitcode::decode(&bytes).unwrap();
    assert_eq!(decoded.policies[0].members, vec![7, 8]);
    let restored = ExecutionPlan::from_bitcode(&decoded).unwrap();
    assert_eq!(run(&restored), vec![1, 3]);
}

#[test]
fn barrier_filter_must_stay_above_the_scan() {
    use dendro_ir::exec_plan::{ExecOp, JoinKind, OperatorId, PortRef, SinkKind, SourceKind};

    // Healthy plan: scan -> barrier filter -> sink.
    let (mut plan, fragment, scan) = scan_plan();
    let policy = plan.add_policy(PolicySpec::new(1, "docs", PolicyCommand::Select).with_using(0));
    plan.add_scalar_program(ScalarProgram::constant(true));
    let filter = plan.fragment_mut(fragment).add_operator(ExecOp::PolicyFilter(policy));
    plan.fragment_mut(fragment).operator_mut(filter).inputs = vec![PortRef::new(scan, 0)];
    plan.fragment_mut(fragment).operator_mut(filter).payload = vec![policy, 1];
    let sink = plan.fragment(fragment).sinks[0];
    plan.fragment_mut(fragment).operator_mut(sink).inputs = vec![PortRef::new(filter, 0)];
    rls::check_barriers(&plan).unwrap();

    // Barrier filter pushed below a join must be rejected.
    let mut plan = ExecutionPlan::new(FragmentId(0));
    let mut fragment = Fragment::new(FragmentId(0));
    let left = fragment.add_operator(ExecOp::Source(SourceKind::CurrentPoint));
    let right = fragment.add_operator(ExecOp::Source(SourceKind::Values));
    let join = fragment.add_operator(ExecOp::Join {
        kind: JoinKind::Hash,
        join_type: dendro_ir::exec_plan::JoinType::Inner,
    });
    fragment.operator_mut(join).inputs = vec![PortRef::new(left, 0), PortRef::new(right, 0)];
    let policy = plan.add_policy(PolicySpec::new(1, "docs", PolicyCommand::Select));
    let filter = fragment.add_operator(ExecOp::PolicyFilter(policy));
    fragment.operator_mut(filter).inputs = vec![PortRef::new(join, 0)];
    fragment.operator_mut(filter).payload = vec![policy, 1];
    let sink = fragment.add_operator(ExecOp::Sink(SinkKind::Result));
    fragment.operator_mut(sink).inputs = vec![PortRef::new(filter, 0)];
    fragment.sources.push(left);
    fragment.sources.push(right);
    fragment.sinks.push(sink);
    plan.add_fragment(fragment);
    let error = rls::check_barriers(&plan).expect_err("barrier below join");
    assert!(error.contains("barrier"), "{error}");

    // The same shape without the barrier flag is allowed.
    plan.fragment_mut(FragmentId(0))
        .operator_mut(OperatorId(3))
        .payload = vec![policy, 0];
    rls::check_barriers(&plan).unwrap();
}
