//! Distributed execution plan: fragments, operator DAGs, exchanges and sinks.
//!
//! This is the physical/distributed layer produced by exec.Factory and consumed
//! by the bitcode emitter / operator-level VM.  Logical placement stays on the
//! scan expression; this layer owns fragments, remote scans, exchange endpoints
//! and physical properties.
//!
//! v0 invariant: operator ids follow array order and every input must reference
//! an earlier operator in the same fragment.  That makes the DAG topologically
//! ordered and rejects cycles until an explicit recursive operator is added.

use crate::memo::PhysicalProperties;
use crate::policy::{PolicyCommand, PolicySpec};
use crate::scalar::ScalarProgram;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FragmentId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OperatorId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PortRef {
    pub operator: OperatorId,
    pub port: u16,
}

impl PortRef {
    pub const fn new(operator: OperatorId, port: u16) -> Self {
        Self { operator, port }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    CurrentPoint,
    CurrentRange,
    MainColumnar,
    HistoryScan,
    RowFallback,
    MainPlusDelta,
    RemoteScan,
    Values,
    /// Working table of the enclosing recursive CTE; supplied by the VM.
    RecursiveInput,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinKind {
    Hash,
    Merge,
    NestedLoop,
}

/// SQL join semantics, independent of the physical algorithm in [`JoinKind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinType {
    Inner,
    Left,
    Right,
    Full,
    Cross,
    /// Uncorrelated LATERAL: the right side is evaluated once and cross-joined.
    Lateral,
}

impl JoinType {
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Inner => 0,
            Self::Left => 1,
            Self::Right => 2,
            Self::Full => 3,
            Self::Cross => 4,
            Self::Lateral => 5,
        }
    }

    pub const fn from_u32(value: u32) -> Option<Self> {
        Some(match value {
            0 => Self::Inner,
            1 => Self::Left,
            2 => Self::Right,
            3 => Self::Full,
            4 => Self::Cross,
            5 => Self::Lateral,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetOpKind {
    Union,
    Except,
    Intersect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AggregateKind {
    Hash,
    Stream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AggregateMode {
    Complete,
    Partial1,
    Partial2,
    Final,
    Dedup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExchangeKind {
    Broadcast,
    Hash,
    Gather,
    Passthrough,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkKind {
    Result,
    Insert,
    Update,
    Delete,
    Merge,
    Upsert,
    Returning,
    Load,
    Export,
    Copy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IoKind {
    Load,
    Export,
    Copy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmlKind {
    Insert,
    Update,
    Delete,
    Merge,
    Upsert,
    Returning,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecOp {
    Source(SourceKind),
    Filter,
    PolicyFilter(u32),
    Project,
    Join {
        kind: JoinKind,
        join_type: JoinType,
    },
    /// Semi/anti join: payload is `[anti_flag, left_col, right_col, ...]`.
    SemiJoin { kind: JoinKind, anti: bool },
    SetOp {
        kind: SetOpKind,
        all: bool,
    },
    Distinct,
    /// Keep the first row per key set; `keys` are input column ordinals.
    DistinctOn {
        keys: Vec<u32>,
    },
    Aggregate {
        kind: AggregateKind,
        mode: AggregateMode,
    },
    Sort,
    /// Window function over partition/order keys; the spec lives in `payload`.
    Window,
    Limit,
    /// Fixed-point evaluation: `inputs = [base, step]`; `step` reads the
    /// working table through `Source(RecursiveInput)`.
    RecursiveCte {
        max_iterations: u32,
    },
    Exchange(ExchangeKind),
    Sink(SinkKind),
    Dml(DmlKind),
    Io(IoKind),
}

impl ExecOp {
    /// Bitcode opcode + opcode-local payload.  Exposed so conformance tests and
    /// hosts can inspect the wire form without building a whole plan.
    pub fn to_bitcode(&self) -> Result<(u32, Vec<u32>), String> {
        encode_exec_op(self)
    }

    pub fn from_bitcode(opcode: u32, payload: &[u32]) -> Result<Self, String> {
        decode_exec_op(opcode, payload)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operator {
    pub id: OperatorId,
    pub op: ExecOp,
    pub inputs: Vec<PortRef>,
    pub outputs: Vec<PortRef>,
    pub scalars: Vec<u32>,
    pub payload: Vec<u32>,
    pub properties: Option<PhysicalProperties>,
    /// Output columns when the plan carries a schema; `None` for legacy plans.
    pub output: Option<crate::model::RelType>,
}

impl Operator {
    pub fn new(id: OperatorId, op: ExecOp) -> Self {
        Self {
            id,
            op,
            inputs: Vec::new(),
            outputs: Vec::new(),
            scalars: Vec::new(),
            payload: Vec::new(),
            properties: None,
            output: None,
        }
    }

    /// Attach the operator's output schema (column names and types).
    pub fn with_output(mut self, output: crate::model::RelType) -> Self {
        self.output = Some(output);
        self
    }

    pub fn with_inputs(mut self, inputs: Vec<PortRef>) -> Self {
        self.inputs = inputs;
        self
    }

    pub fn with_outputs(mut self, outputs: Vec<PortRef>) -> Self {
        self.outputs = outputs;
        self
    }

    pub fn with_scalars(mut self, scalars: Vec<u32>) -> Self {
        self.scalars = scalars;
        self
    }

    pub fn with_payload(mut self, payload: Vec<u32>) -> Self {
        self.payload = payload;
        self
    }

    pub fn with_properties(mut self, properties: PhysicalProperties) -> Self {
        self.properties = Some(properties);
        self
    }

    /// Attach a typed scan payload (table/index/keys/ranges).
    pub fn with_scan_spec(mut self, spec: &crate::payload::ScanSpec) -> Self {
        self.payload = spec.encode();
        self
    }

    /// Decode the scan payload, when this operator is a source and carries one.
    pub fn scan_spec(&self) -> Result<Option<crate::payload::ScanSpec>, String> {
        if !matches!(self.op, ExecOp::Source(_)) || self.payload.is_empty() {
            return Ok(None);
        }
        crate::payload::ScanSpec::decode(&self.payload).map(Some)
    }

    /// Attach a DML token and RETURNING list.
    pub fn with_dml_spec(mut self, spec: &DmlSpec) -> Self {
        self.payload = spec.encode();
        self
    }

    /// Decode the DML spec when this operator is a DML or sink operator.
    pub fn dml_spec(&self) -> Result<Option<DmlSpec>, String> {
        let is_dml = matches!(self.op, ExecOp::Dml(_) | ExecOp::Sink(_));
        if !is_dml || self.payload.is_empty() {
            return Ok(None);
        }
        DmlSpec::decode(&self.payload).map(Some)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExchangeSpec {
    pub kind: ExchangeKind,
    pub partition_keys: Vec<u32>,
    pub source_fragment: FragmentId,
    pub target_fragment: FragmentId,
    pub source: OperatorId,
    pub target: OperatorId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fragment {
    pub id: FragmentId,
    pub operators: Vec<Operator>,
    pub sources: Vec<OperatorId>,
    pub sinks: Vec<OperatorId>,
    pub exchanges: Vec<ExchangeSpec>,
}

impl Fragment {
    pub fn new(id: FragmentId) -> Self {
        Self {
            id,
            operators: Vec::new(),
            sources: Vec::new(),
            sinks: Vec::new(),
            exchanges: Vec::new(),
        }
    }

    pub fn add_operator(&mut self, op: ExecOp) -> OperatorId {
        let id = OperatorId(self.operators.len() as u32);
        self.operators.push(Operator::new(id, op));
        id
    }

    pub fn operator(&self, id: OperatorId) -> &Operator {
        &self.operators[id.0 as usize]
    }

    pub fn operator_mut(&mut self, id: OperatorId) -> &mut Operator {
        &mut self.operators[id.0 as usize]
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.id.0 as usize >= u32::MAX as usize {
            return Err(format!("fragment {:?}: id overflow", self.id));
        }
        for (index, operator) in self.operators.iter().enumerate() {
            if operator.id.0 as usize != index {
                return Err(format!(
                    "fragment {:?}: operator {index} has id {:?}",
                    self.id, operator.id
                ));
            }
            for input in &operator.inputs {
                if input.operator.0 as usize >= self.operators.len() {
                    return Err(format!(
                        "fragment {:?}: operator {index} input references missing operator {:?}",
                        self.id, input.operator
                    ));
                }
                if input.operator.0 as usize >= index {
                    return Err(format!(
                        "fragment {:?}: operator {index} input {:?} is not topologically earlier",
                        self.id, input.operator
                    ));
                }
            }
            for output in &operator.outputs {
                if output.operator != operator.id {
                    return Err(format!(
                        "fragment {:?}: operator {index} output points at {:?}",
                        self.id, output.operator
                    ));
                }
            }
        }
        for source in &self.sources {
            if source.0 as usize >= self.operators.len() {
                return Err(format!("fragment {:?}: missing source {source:?}", self.id));
            }
        }
        for sink in &self.sinks {
            if sink.0 as usize >= self.operators.len() {
                return Err(format!("fragment {:?}: missing sink {sink:?}", self.id));
            }
        }
        Ok(())
    }
}

/// Git-like read/write context: the branch and the commit the plan is bound to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxnContext {
    pub branch: String,
    pub base: u64,
}

impl TxnContext {
    pub fn new(branch: impl Into<String>, base: u64) -> Self {
        Self {
            branch: branch.into(),
            base,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExecutionPlan {
    pub fragments: Vec<Fragment>,
    pub root: FragmentId,
    pub scalar_programs: Vec<ScalarProgram>,
    pub policies: Vec<PolicySpec>,
    /// Branch/commit the plan is bound to, when it is transactional.
    pub txn: Option<TxnContext>,
    /// Correlation id for logs/profiles; never affects plan semantics.
    pub trace_id: Option<String>,
}

impl ExecutionPlan {
    pub fn new(root: FragmentId) -> Self {
        Self {
            fragments: Vec::new(),
            root,
            scalar_programs: Vec::new(),
            policies: Vec::new(),
            txn: None,
            trace_id: None,
        }
    }

    pub fn with_trace_id(mut self, trace_id: impl Into<String>) -> Self {
        self.trace_id = Some(trace_id.into());
        self
    }

    pub fn add_policy(&mut self, policy: PolicySpec) -> u32 {
        let id = self.policies.len() as u32;
        self.policies.push(policy);
        id
    }

    pub fn add_scalar_program(&mut self, program: ScalarProgram) -> u32 {
        let id = self.scalar_programs.len() as u32;
        self.scalar_programs.push(program);
        id
    }

    pub fn add_fragment(&mut self, fragment: Fragment) -> FragmentId {
        let id = FragmentId(self.fragments.len() as u32);
        self.fragments.push(Fragment { id, ..fragment });
        id
    }

    pub fn fragment(&self, id: FragmentId) -> &Fragment {
        &self.fragments[id.0 as usize]
    }

    pub fn fragment_mut(&mut self, id: FragmentId) -> &mut Fragment {
        &mut self.fragments[id.0 as usize]
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.root.0 as usize >= self.fragments.len() {
            return Err(format!("root fragment {:?} is missing", self.root));
        }
        for (index, fragment) in self.fragments.iter().enumerate() {
            if fragment.id.0 as usize != index {
                return Err(format!(
                    "fragment {index} has id {:?}, expected {}",
                    fragment.id, index
                ));
            }
            fragment.validate()?;
            for operator in &fragment.operators {
                if let ExecOp::PolicyFilter(policy) = operator.op {
                    if policy as usize >= self.policies.len() {
                        return Err(format!(
                            "fragment {index}: operator {:?} references missing policy {policy}",
                            operator.id
                        ));
                    }
                }
                for scalar in &operator.scalars {
                    if *scalar as usize >= self.scalar_programs.len() {
                        return Err(format!(
                            "fragment {index}: operator {:?} references missing scalar {scalar}",
                            operator.id
                        ));
                    }
                    // Predicates must be boolean.  Legacy/decoded programs may
                    // not carry a result type, so only reject proven mismatches.
                    if matches!(
                        operator.op,
                        ExecOp::Filter | ExecOp::PolicyFilter(_) | ExecOp::Join { .. }
                    ) && scalar == &operator.scalars[0]
                    {
                        if let Some(ty) = &self.scalar_programs[*scalar as usize].result_type {
                            if !matches!(ty, crate::model::Type::Bool | crate::model::Type::Other(_))
                            {
                                return Err(format!(
                                    "fragment {index}: operator {:?} predicate is {ty:?}, expected bool",
                                    operator.id
                                ));
                            }
                        }
                    }
                }
            }
            for exchange in &fragment.exchanges {
                if exchange.source_fragment.0 as usize >= self.fragments.len() {
                    return Err(format!(
                        "fragment {index}: exchange source fragment {:?} is missing",
                        exchange.source_fragment
                    ));
                }
                if exchange.target_fragment.0 as usize >= self.fragments.len() {
                    return Err(format!(
                        "fragment {index}: exchange target fragment {:?} is missing",
                        exchange.target_fragment
                    ));
                }
                if exchange.source.0 as usize
                    >= self.fragments[exchange.source_fragment.0 as usize]
                        .operators
                        .len()
                {
                    return Err(format!(
                        "fragment {index}: exchange source operator {:?} is missing",
                        exchange.source
                    ));
                }
                if exchange.target.0 as usize
                    >= self.fragments[exchange.target_fragment.0 as usize]
                        .operators
                        .len()
                {
                    return Err(format!(
                        "fragment {index}: exchange target operator {:?} is missing",
                        exchange.target
                    ));
                }
            }
        }
        // Leakproof policy filters must stay above their scans.
        crate::rls::check_barriers(self)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Bitcode bridge (v0: operators/ports; exchanges and properties are not yet
// encoded, so conversion rejects those rather than silently dropping them).
// ---------------------------------------------------------------------------

impl ExecutionPlan {
    pub fn to_bitcode(&self) -> Result<crate::bitcode::BitcodeProgram, String> {
        self.validate()?;
        let mut program = crate::bitcode::BitcodeProgram::new();
        program.scalar_programs = self.scalar_programs.clone();
        program.policies = self.policies.iter().map(policy_to_bitcode).collect();
        if let Some(txn) = &self.txn {
            program.annotations.push(crate::bitcode::BitcodeAnnotation {
                key: "txn".to_string(),
                value: format!("{}:{:016x}", txn.branch, txn.base),
            });
        }
        for fragment in &self.fragments {
            for exchange in &fragment.exchanges {
                program.exchanges.push(crate::bitcode::BitcodeExchange {
                    kind: encode_exchange_kind(exchange.kind),
                    partition_keys: exchange.partition_keys.clone(),
                    source_fragment: exchange.source_fragment.0,
                    target_fragment: exchange.target_fragment.0,
                    source: exchange.source.0,
                    target: exchange.target.0,
                });
            }
        }
        for fragment in &self.fragments {
            let mut bitcode_fragment = crate::bitcode::BitcodeFragment {
                id: fragment.id.0,
                operators: Vec::new(),
            };
            for operator in &fragment.operators {
                let (opcode, mut payload) = encode_exec_op(&operator.op)?;
                payload.extend(operator.payload.iter().copied());
                bitcode_fragment
                    .operators
                    .push(crate::bitcode::BitcodeOperator {
                        id: operator.id.0,
                        opcode,
                        inputs: operator
                            .inputs
                            .iter()
                            .map(|port| crate::bitcode::PortRefRecord {
                                operator: port.operator.0,
                                port: port.port,
                            })
                            .collect(),
                        outputs: operator
                            .outputs
                            .iter()
                            .map(|port| crate::bitcode::PortRefRecord {
                                operator: port.operator.0,
                                port: port.port,
                            })
                            .collect(),
                        payload,
                        scalars: operator.scalars.clone(),
                    });
            }
            program.fragments.push(bitcode_fragment);
        }
        for fragment in &self.fragments {
            for operator in &fragment.operators {
                if let Some(output) = &operator.output {
                    program
                        .columns
                        .push((fragment.id.0, operator.id.0, output.clone()));
                }
            }
        }
        program.validate()?;
        Ok(program)
    }

    pub fn from_bitcode(program: &crate::bitcode::BitcodeProgram) -> Result<Self, String> {
        program.validate()?;
        let mut plan = ExecutionPlan::new(FragmentId(0));
        plan.scalar_programs = program.scalar_programs.clone();
        if let Some(annotation) = program.annotations.iter().find(|a| a.key == "txn") {
            if let Some((branch, base)) = annotation.value.rsplit_once(':') {
                plan.txn = Some(TxnContext::new(
                    branch.to_string(),
                    u64::from_str_radix(base, 16)
                        .map_err(|error| format!("txn annotation: {error}"))?,
                ));
            }
        }
        plan.policies = program
            .policies
            .iter()
            .map(policy_from_bitcode)
            .collect::<Result<_, _>>()?;
        for bitcode_fragment in &program.fragments {
            let mut fragment = Fragment::new(FragmentId(bitcode_fragment.id));
            for bitcode_operator in &bitcode_fragment.operators {
                let op = decode_exec_op(bitcode_operator.opcode, &bitcode_operator.payload)?;
                let mut payload = bitcode_operator.payload.clone();
                if matches!(op, ExecOp::Aggregate { .. }) && !payload.is_empty() {
                    payload.remove(0);
                }
                let mut operator = Operator::new(OperatorId(bitcode_operator.id), op);
                operator.payload = payload;
                operator.inputs = bitcode_operator
                    .inputs
                    .iter()
                    .map(|port| PortRef::new(OperatorId(port.operator), port.port))
                    .collect();
                operator.outputs = bitcode_operator
                    .outputs
                    .iter()
                    .map(|port| PortRef::new(OperatorId(port.operator), port.port))
                    .collect();
                operator.scalars = bitcode_operator.scalars.clone();
                fragment.operators.push(operator);
            }
            fragment.sources = fragment
                .operators
                .iter()
                .filter(|operator| matches!(operator.op, ExecOp::Source(_)))
                .map(|operator| operator.id)
                .collect();
            fragment.sinks = fragment
                .operators
                .iter()
                .filter(|operator| {
                    matches!(
                        operator.op,
                        ExecOp::Sink(_) | ExecOp::Dml(_) | ExecOp::Io(_)
                    )
                })
                .map(|operator| operator.id)
                .collect();
            for exchange in program
                .exchanges
                .iter()
                .filter(|exchange| exchange.source_fragment == bitcode_fragment.id)
            {
                let kind = decode_exchange_kind(exchange.kind)?;
                fragment.exchanges.push(ExchangeSpec {
                    kind,
                    partition_keys: exchange.partition_keys.clone(),
                    source_fragment: FragmentId(exchange.source_fragment),
                    target_fragment: FragmentId(exchange.target_fragment),
                    source: OperatorId(exchange.source),
                    target: OperatorId(exchange.target),
                });
            }
            plan.fragments.push(fragment);
        }
        for (fragment_id, operator_id, columns) in &program.columns {
            if let Some(fragment) = plan.fragments.get_mut(*fragment_id as usize) {
                if let Some(operator) = fragment.operators.get_mut(*operator_id as usize) {
                    operator.output = Some(columns.clone());
                }
            }
        }
        plan.validate()?;
        Ok(plan)
    }
}


impl ExecutionPlan {
    /// Cache key for this plan: stable hash over the canonical encoding plus
    /// the catalog version and branch it was bound against.
    pub fn plan_key(
        &self,
        catalog_version: impl Into<String>,
        branch: impl Into<String>,
    ) -> Result<crate::plan_key::PlanKey, String> {
        let program = self.to_bitcode()?;
        let key = crate::plan_key::PlanKey::for_plan(&program, catalog_version, branch)?;
        Ok(match &self.txn {
            Some(txn) => key.with_snapshot(txn.base),
            None => key,
        })
    }

    /// Encode with metadata carrying the plan hash, so a decoded plan reports
    /// the same key it was cached under.
    pub fn to_bitcode_with_key(
        &self,
        catalog_version: impl Into<String>,
        branch: impl Into<String>,
    ) -> Result<crate::bitcode::BitcodeProgram, String> {
        let mut program = self.to_bitcode()?;
        let key = crate::plan_key::PlanKey::for_plan(&program, catalog_version, branch)?;
        program.metadata = Some(crate::bitcode::BitcodeMetadata {
            catalog_version: key.catalog_version.clone(),
            stats_version: program
                .metadata
                .as_ref()
                .map(|metadata| metadata.stats_version.clone())
                .unwrap_or_default(),
            plan_hash: key.hash_hex(),
        });
        Ok(program)
    }
}

/// DML statement identity plus the RETURNING column list.  Both are carried in
/// the operator payload so a cached plan can be re-executed with the same token
/// and the executor knows which columns to emit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConstraintKind {
    Unique,
    ForeignKey { parent: u32 },
    Check,
}

/// A constraint the DML must validate before committing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConstraintRef {
    pub kind: ConstraintKind,
    /// Column ordinals in the written row.
    pub columns: Vec<u32>,
}

/// Host hook for constraint validation (UNIQUE/FK/CHECK).
pub trait ConstraintValidator {
    fn validate(
        &self,
        table: u32,
        check: &ConstraintRef,
        rows: &[Vec<crate::scalar::Value>],
    ) -> Result<(), String>;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DmlSpec {
    pub token: u32,
    pub returning: Vec<u32>,
    pub checks: Vec<ConstraintRef>,
}

impl DmlSpec {
    pub fn new(token: u32) -> Self {
        Self {
            token,
            returning: Vec::new(),
            checks: Vec::new(),
        }
    }

    pub fn with_check(mut self, check: ConstraintRef) -> Self {
        self.checks.push(check);
        self
    }

    /// Run every referenced constraint through the host validator.
    pub fn validate_rows(
        &self,
        rows: &[Vec<crate::scalar::Value>],
        validator: &dyn ConstraintValidator,
    ) -> Result<(), String> {
        for check in &self.checks {
            validator.validate(self.token, check, rows)?;
        }
        Ok(())
    }

    pub fn returning(mut self, columns: impl IntoIterator<Item = u32>) -> Self {
        self.returning = columns.into_iter().collect();
        self
    }

    pub fn encode(&self) -> Vec<u32> {
        let mut out = vec![self.token, self.returning.len() as u32];
        out.extend(self.returning.iter().copied());
        out.push(self.checks.len() as u32);
        for check in &self.checks {
            let (kind, parent) = match check.kind {
                ConstraintKind::Unique => (0, u32::MAX),
                ConstraintKind::ForeignKey { parent } => (1, parent),
                ConstraintKind::Check => (2, u32::MAX),
            };
            out.push(kind);
            out.push(parent);
            out.push(check.columns.len() as u32);
            out.extend(check.columns.iter().copied());
        }
        out
    }

    pub fn decode(payload: &[u32]) -> Result<Self, String> {
        let [token, len, rest @ ..] = payload else {
            return Err("payload: dml spec truncated".to_string());
        };
        let len = *len as usize;
        if rest.len() < len {
            return Err("payload: dml returning truncated".to_string());
        }
        let returning = rest[..len].to_vec();
        let mut cursor = len;
        let mut checks = Vec::new();
        if cursor < rest.len() {
            let count = rest[cursor] as usize;
            cursor += 1;
            for _ in 0..count {
                if cursor + 3 > rest.len() {
                    return Err("payload: dml constraint truncated".to_string());
                }
                let kind = match rest[cursor] {
                    0 => ConstraintKind::Unique,
                    1 => ConstraintKind::ForeignKey {
                        parent: rest[cursor + 1],
                    },
                    2 => ConstraintKind::Check,
                    other => {
                        return Err(format!("payload: unknown constraint kind {other}"));
                    }
                };
                let columns_len = rest[cursor + 2] as usize;
                cursor += 3;
                if cursor + columns_len > rest.len() {
                    return Err("payload: dml constraint columns truncated".to_string());
                }
                checks.push(ConstraintRef {
                    kind,
                    columns: rest[cursor..cursor + columns_len].to_vec(),
                });
                cursor += columns_len;
            }
        }
        if cursor != rest.len() {
            return Err("payload: dml spec has trailing words".to_string());
        }
        Ok(Self {
            token: *token,
            returning,
            checks,
        })
    }
}

fn policy_to_bitcode(policy: &PolicySpec) -> crate::bitcode::BitcodePolicy {
    crate::bitcode::BitcodePolicy {
        policy_id: policy.policy_id,
        table: policy.table.clone(),
        command: policy.command.as_u32(),
        permissive: policy.permissive,
        uses_barrier: policy.uses_barrier,
        catalog_version: policy.catalog_version.clone(),
        using_scalar: policy.using_scalar,
        check_scalar: policy.check_scalar,
        roles: policy.roles.clone(),
        members: policy.members.clone(),
    }
}

fn policy_from_bitcode(policy: &crate::bitcode::BitcodePolicy) -> Result<PolicySpec, String> {
    Ok(PolicySpec {
        policy_id: policy.policy_id,
        table: policy.table.clone(),
        command: PolicyCommand::from_u32(policy.command)?,
        permissive: policy.permissive,
        uses_barrier: policy.uses_barrier,
        catalog_version: policy.catalog_version.clone(),
        using_scalar: policy.using_scalar,
        check_scalar: policy.check_scalar,
        roles: policy.roles.clone(),
        members: policy.members.clone(),
    })
}

fn encode_exchange_kind(kind: ExchangeKind) -> u32 {
    match kind {
        ExchangeKind::Broadcast => 0,
        ExchangeKind::Hash => 1,
        ExchangeKind::Gather => 2,
        ExchangeKind::Passthrough => 3,
    }
}

fn decode_exchange_kind(value: u32) -> Result<ExchangeKind, String> {
    match value {
        0 => Ok(ExchangeKind::Broadcast),
        1 => Ok(ExchangeKind::Hash),
        2 => Ok(ExchangeKind::Gather),
        3 => Ok(ExchangeKind::Passthrough),
        other => Err(format!("bitcode: unknown exchange kind {other}")),
    }
}

fn encode_exec_op(op: &ExecOp) -> Result<(u32, Vec<u32>), String> {
    use crate::bitcode::Opcode as B;
    let (opcode, payload) = match op {
        ExecOp::Source(kind) => (
            match kind {
                SourceKind::CurrentPoint => B::SourceCurrentPoint,
                SourceKind::CurrentRange => B::SourceCurrentRange,
                SourceKind::MainColumnar => B::SourceMainColumnar,
                SourceKind::HistoryScan => B::SourceHistoryScan,
                SourceKind::RowFallback => B::SourceRowFallback,
                SourceKind::MainPlusDelta => B::SourceMainPlusDelta,
                SourceKind::RemoteScan => B::SourceRemoteScan,
                SourceKind::Values => B::SourceValues,
                SourceKind::RecursiveInput => B::SourceRecursiveInput,
            },
            Vec::new(),
        ),
        ExecOp::Filter => (B::Filter, Vec::new()),
        ExecOp::PolicyFilter(policy) => (B::PolicyFilter, vec![*policy]),
        ExecOp::Project => (B::Project, Vec::new()),
        ExecOp::Join { kind, join_type } => (
            match kind {
                JoinKind::Hash => B::JoinHash,
                JoinKind::Merge => B::JoinMerge,
                JoinKind::NestedLoop => B::JoinNestedLoop,
            },
            match join_type {
                // Keep inner joins byte-identical to the pre-join-type wire form.
                JoinType::Inner => Vec::new(),
                other => vec![other.as_u32()],
            },
        ),
        ExecOp::Aggregate { kind, mode } => (
            match kind {
                AggregateKind::Hash => B::AggregateHash,
                AggregateKind::Stream => B::AggregateStream,
            },
            vec![match mode {
                AggregateMode::Complete => 0,
                AggregateMode::Partial1 => 1,
                AggregateMode::Partial2 => 2,
                AggregateMode::Final => 3,
                AggregateMode::Dedup => 4,
            }],
        ),
        ExecOp::SemiJoin { kind, anti } => (
            B::SemiJoin,
            vec![
                match kind {
                    JoinKind::Hash => 0,
                    JoinKind::Merge => 1,
                    JoinKind::NestedLoop => 2,
                },
                u32::from(*anti),
            ],
        ),
        ExecOp::SetOp { kind, all } => (
            match kind {
                SetOpKind::Union => B::SetOpUnion,
                SetOpKind::Except => B::SetOpExcept,
                SetOpKind::Intersect => B::SetOpIntersect,
            },
            vec![u32::from(*all)],
        ),
        ExecOp::Distinct => (B::Distinct, Vec::new()),
        ExecOp::DistinctOn { keys } => (B::DistinctOn, keys.clone()),
        ExecOp::Sort => (B::Sort, Vec::new()),
        ExecOp::RecursiveCte { max_iterations } => (B::RecursiveCte, vec![*max_iterations]),
        ExecOp::Window => (B::Window, Vec::new()),
        ExecOp::Limit => (B::Limit, Vec::new()),
        ExecOp::Exchange(kind) => (
            match kind {
                ExchangeKind::Broadcast => B::ExchangeBroadcast,
                ExchangeKind::Hash => B::ExchangeHash,
                ExchangeKind::Gather => B::ExchangeGather,
                ExchangeKind::Passthrough => B::ExchangePassthrough,
            },
            Vec::new(),
        ),
        ExecOp::Sink(kind) => (
            match kind {
                SinkKind::Result => B::SinkResult,
                SinkKind::Insert => B::SinkInsert,
                SinkKind::Update => B::SinkUpdate,
                SinkKind::Delete => B::SinkDelete,
                SinkKind::Merge => B::SinkMerge,
                SinkKind::Upsert => B::SinkUpsert,
                SinkKind::Returning => B::SinkReturning,
                SinkKind::Load => B::SinkLoad,
                SinkKind::Export => B::SinkExport,
                SinkKind::Copy => B::SinkCopy,
            },
            Vec::new(),
        ),
        ExecOp::Dml(kind) => (
            match kind {
                DmlKind::Insert => B::DmlInsert,
                DmlKind::Update => B::DmlUpdate,
                DmlKind::Delete => B::DmlDelete,
                DmlKind::Merge => B::DmlMerge,
                DmlKind::Upsert => B::DmlUpsert,
                DmlKind::Returning => B::DmlReturning,
            },
            Vec::new(),
        ),
        ExecOp::Io(kind) => (
            match kind {
                IoKind::Load => B::IoLoad,
                IoKind::Export => B::IoExport,
                IoKind::Copy => B::IoCopy,
            },
            Vec::new(),
        ),
    };
    Ok((opcode.as_u32(), payload))
}

fn decode_exec_op(opcode: u32, payload: &[u32]) -> Result<ExecOp, String> {
    use crate::bitcode::Opcode as B;
    let opcode = B::from_u32(opcode)?;
    let op = match opcode {
        B::SourceCurrentPoint => ExecOp::Source(SourceKind::CurrentPoint),
        B::SourceCurrentRange => ExecOp::Source(SourceKind::CurrentRange),
        B::SourceMainColumnar => ExecOp::Source(SourceKind::MainColumnar),
        B::SourceHistoryScan => ExecOp::Source(SourceKind::HistoryScan),
        B::SourceRowFallback => ExecOp::Source(SourceKind::RowFallback),
        B::SourceMainPlusDelta => ExecOp::Source(SourceKind::MainPlusDelta),
        B::SourceRemoteScan => ExecOp::Source(SourceKind::RemoteScan),
        B::SourceValues => ExecOp::Source(SourceKind::Values),
        B::SourceRecursiveInput => ExecOp::Source(SourceKind::RecursiveInput),
        B::Filter => ExecOp::Filter,
        B::PolicyFilter => ExecOp::PolicyFilter(payload.first().copied().unwrap_or(0)),
        B::Project => ExecOp::Project,
        B::JoinHash | B::JoinMerge | B::JoinNestedLoop => {
            let join_type = match payload.first().copied() {
                None => JoinType::Inner,
                Some(value) => JoinType::from_u32(value)
                    .ok_or_else(|| format!("bitcode: unknown join type {value}"))?,
            };
            ExecOp::Join {
                kind: match opcode {
                    B::JoinMerge => JoinKind::Merge,
                    B::JoinNestedLoop => JoinKind::NestedLoop,
                    _ => JoinKind::Hash,
                },
                join_type,
            }
        }
        B::AggregateHash | B::AggregateStream => {
            let mode = match payload.first().copied().unwrap_or(0) {
                0 => AggregateMode::Complete,
                1 => AggregateMode::Partial1,
                2 => AggregateMode::Partial2,
                3 => AggregateMode::Final,
                4 => AggregateMode::Dedup,
                other => return Err(format!("bitcode: unknown aggregate mode {other}")),
            };
            ExecOp::Aggregate {
                kind: if opcode == B::AggregateStream {
                    AggregateKind::Stream
                } else {
                    AggregateKind::Hash
                },
                mode,
            }
        }
        B::SemiJoin => ExecOp::SemiJoin {
            kind: match payload.first().copied().unwrap_or(0) {
                1 => JoinKind::Merge,
                2 => JoinKind::NestedLoop,
                _ => JoinKind::Hash,
            },
            anti: payload.get(1).copied().unwrap_or(0) != 0,
        },
        B::SetOpUnion => ExecOp::SetOp {
            kind: SetOpKind::Union,
            all: payload.first().copied().unwrap_or(0) != 0,
        },
        B::SetOpExcept => ExecOp::SetOp {
            kind: SetOpKind::Except,
            all: payload.first().copied().unwrap_or(0) != 0,
        },
        B::SetOpIntersect => ExecOp::SetOp {
            kind: SetOpKind::Intersect,
            all: payload.first().copied().unwrap_or(0) != 0,
        },
        B::Distinct => ExecOp::Distinct,
        B::DistinctOn => ExecOp::DistinctOn {
            keys: payload.to_vec(),
        },
        B::Sort => ExecOp::Sort,
        B::RecursiveCte => ExecOp::RecursiveCte {
            max_iterations: payload.first().copied().unwrap_or(0),
        },
        B::Window => ExecOp::Window,
        B::Limit => ExecOp::Limit,
        B::ExchangeBroadcast => ExecOp::Exchange(ExchangeKind::Broadcast),
        B::ExchangeHash => ExecOp::Exchange(ExchangeKind::Hash),
        B::ExchangeGather => ExecOp::Exchange(ExchangeKind::Gather),
        B::ExchangePassthrough => ExecOp::Exchange(ExchangeKind::Passthrough),
        B::DmlInsert => ExecOp::Dml(DmlKind::Insert),
        B::DmlUpdate => ExecOp::Dml(DmlKind::Update),
        B::DmlDelete => ExecOp::Dml(DmlKind::Delete),
        B::DmlMerge => ExecOp::Dml(DmlKind::Merge),
        B::DmlUpsert => ExecOp::Dml(DmlKind::Upsert),
        B::DmlReturning => ExecOp::Dml(DmlKind::Returning),
        B::SinkResult => ExecOp::Sink(SinkKind::Result),
        B::SinkInsert => ExecOp::Sink(SinkKind::Insert),
        B::SinkUpdate => ExecOp::Sink(SinkKind::Update),
        B::SinkDelete => ExecOp::Sink(SinkKind::Delete),
        B::SinkMerge => ExecOp::Sink(SinkKind::Merge),
        B::SinkUpsert => ExecOp::Sink(SinkKind::Upsert),
        B::SinkReturning => ExecOp::Sink(SinkKind::Returning),
        B::SinkLoad => ExecOp::Sink(SinkKind::Load),
        B::SinkExport => ExecOp::Sink(SinkKind::Export),
        B::SinkCopy => ExecOp::Sink(SinkKind::Copy),
        B::IoLoad => ExecOp::Io(IoKind::Load),
        B::IoExport => ExecOp::Io(IoKind::Export),
        B::IoCopy => ExecOp::Io(IoKind::Copy),
    };
    Ok(op)
}
