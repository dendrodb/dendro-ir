//! Row/columnar reference VM for a linear ExecutionPlan fragment.
//!
//! This is intentionally a reference interpreter, not the final Arrow engine:
//! Chunk stores typed Values column-by-column, and Filter/Project are delegated
//! to a Runtime so scalar programs can be plugged in without changing the VM
//! loop.  The bitcode program is decoded into an ExecutionPlan and executed
//! through the same path.
//!
//! The linear path supports Source -> Filter/Project/Limit -> Sink, plus a
//! buffered Window (the one pipeline breaker it accepts); the DAG path adds
//! joins and aggregates through Runtime hooks.

use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

use crate::exec_plan::{
    AggregateKind, AggregateMode, ConstraintValidator, DmlSpec, ExecOp, ExecutionPlan, Fragment,
    FragmentId, JoinKind, JoinType, Operator, OperatorId, SourceKind,
};
use crate::scalar::{ScalarProgram, Value};

pub type VmError = String;

#[derive(Clone, Debug, PartialEq)]
pub struct Chunk {
    columns: Vec<Vec<Value>>,
    len: usize,
}

impl Chunk {
    pub fn new(columns: Vec<Vec<Value>>) -> Result<Self, VmError> {
        let len = columns.first().map_or(0, Vec::len);
        if columns.iter().any(|column| column.len() != len) {
            return Err("chunk: columns have different lengths".to_string());
        }
        Ok(Self { columns, len })
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn column_count(&self) -> usize {
        self.columns.len()
    }

    pub fn column(&self, index: usize) -> Option<&[Value]> {
        self.columns.get(index).map(Vec::as_slice)
    }

    pub fn row(&self, index: usize) -> Option<Vec<Value>> {
        if index >= self.len {
            return None;
        }
        Some(
            self.columns
                .iter()
                .map(|column| column[index].clone())
                .collect(),
        )
    }

    pub fn filter_rows(&self, keep: &[bool]) -> Result<Self, VmError> {
        if keep.len() != self.len {
            return Err("chunk: filter mask length mismatch".to_string());
        }
        let columns = self
            .columns
            .iter()
            .map(|column| {
                column
                    .iter()
                    .zip(keep)
                    .filter_map(|(value, keep)| keep.then_some(value.clone()))
                    .collect()
            })
            .collect();
        Chunk::new(columns)
    }

    /// Row window `[offset, offset + length)` across every column.
    pub fn slice_rows(&self, offset: usize, length: usize) -> Result<Self, VmError> {
        let mut columns = Vec::with_capacity(self.column_count());
        for index in 0..self.column_count() {
            let column = self
                .columns
                .get(index)
                .ok_or_else(|| format!("chunk: column {index} out of range"))?;
            let start = offset.min(column.len());
            let end = (start + length).min(column.len());
            columns.push(column[start..end].to_vec());
        }
        Chunk::new(columns)
    }

    pub fn project(&self, indices: &[usize]) -> Result<Self, VmError> {
        let mut columns = Vec::with_capacity(indices.len());
        for index in indices {
            let column = self
                .columns
                .get(*index)
                .ok_or_else(|| format!("chunk: projection column {index} out of range"))?;
            columns.push(column.clone());
        }
        Chunk::new(columns)
    }

    /// Apply column masks to this chunk (sink-side enforcement).
    pub fn mask(
        &self,
        masks: &[crate::security::ColumnMask],
        roles: &[String],
    ) -> Self {
        let columns = self
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                match masks
                    .iter()
                    .find(|mask| mask.column as usize == index && mask.applies_to(roles))
                {
                    Some(mask) => column.iter().map(|value| mask.mask(value)).collect(),
                    None => column.clone(),
                }
            })
            .collect();
        Self {
            columns,
            len: self.len,
        }
    }

    pub fn limit(&self, limit: usize) -> Result<Self, VmError> {
        if limit >= self.len {
            return Ok(self.clone());
        }
        Chunk::new(
            self.columns
                .iter()
                .map(|column| column[..limit].to_vec())
                .collect(),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowControl {
    Continue,
    Stop,
}

pub trait ChunkSource {
    fn next(&mut self) -> Result<Option<Chunk>, VmError>;
}

pub trait Sink {
    fn push(&mut self, chunk: Chunk) -> Result<FlowControl, VmError>;
}

/// Sink for DML statements: buffers every row the VM produces and runs the
/// statement's constraint checks once, at `finish`, so UNIQUE/FK/CHECK see the
/// whole write set rather than one batch.
///
/// The host performs the actual insert/update/delete after `finish` succeeds;
/// this type is the execution hook that keeps validation on the same path as
/// the plan instead of a separate caller convention.
pub struct DmlSink<'a> {
    spec: &'a DmlSpec,
    validator: &'a dyn ConstraintValidator,
    rows: Vec<Vec<Value>>,
}

impl<'a> DmlSink<'a> {
    pub fn new(spec: &'a DmlSpec, validator: &'a dyn ConstraintValidator) -> Self {
        Self {
            spec,
            validator,
            rows: Vec::new(),
        }
    }

    pub fn rows(&self) -> usize {
        self.rows.len()
    }

    /// Validate the buffered rows; returns the row count on success.
    pub fn finish(self) -> Result<usize, VmError> {
        let rows = self.rows.len();
        self.spec
            .validate_rows(&self.rows, self.validator)
            .map_err(|error| format!("dml: {error}"))?;
        Ok(rows)
    }
}

/// Sink adapter that applies column masks before forwarding to another sink.
pub struct MaskedSink<'a, S: Sink + ?Sized> {
    inner: &'a mut S,
    masks: &'a [crate::security::ColumnMask],
    roles: &'a [String],
}

impl<'a, S: Sink + ?Sized> MaskedSink<'a, S> {
    pub fn new(
        inner: &'a mut S,
        masks: &'a [crate::security::ColumnMask],
        roles: &'a [String],
    ) -> Self {
        Self {
            inner,
            masks,
            roles,
        }
    }
}

impl<S: Sink + ?Sized> Sink for MaskedSink<'_, S> {
    fn push(&mut self, chunk: Chunk) -> Result<FlowControl, VmError> {
        self.inner.push(chunk.mask(self.masks, self.roles))
    }
}

impl Sink for DmlSink<'_> {
    fn push(&mut self, chunk: Chunk) -> Result<FlowControl, VmError> {
        let start = self.rows.len();
        self.rows.reserve(chunk.len());
        for index in 0..chunk.len() {
            let row = chunk
                .row(index)
                .ok_or_else(|| "dml: row out of range".to_string())?;
            self.rows.push(row);
        }
        debug_assert_eq!(self.rows.len(), start + chunk.len());
        Ok(FlowControl::Continue)
    }
}

pub trait ArrowSink {
    fn push(&mut self, chunk: crate::arrow_chunk::ArrowChunk) -> Result<FlowControl, VmError>;
}

struct ArrowSinkAdapter<'a> {
    sink: &'a mut dyn ArrowSink,
}

impl Sink for ArrowSinkAdapter<'_> {
    fn push(&mut self, chunk: Chunk) -> Result<FlowControl, VmError> {
        let arrow = crate::arrow_chunk::ArrowChunk::from_value_chunk(&chunk)?;
        self.sink.push(arrow)
    }
}

pub trait Runtime {
    fn open_source(&mut self, operator: &Operator) -> Result<Box<dyn ChunkSource>, VmError>;
    fn filter(&mut self, operator: &Operator, chunk: Chunk) -> Result<Chunk, VmError>;
    fn project(&mut self, operator: &Operator, chunk: Chunk) -> Result<Chunk, VmError>;

    fn join(
        &mut self,
        _operator: &Operator,
        _left: Vec<Chunk>,
        _right: Vec<Chunk>,
    ) -> Result<Vec<Chunk>, VmError> {
        Err("vm: runtime does not implement join".to_string())
    }

    fn aggregate(
        &mut self,
        _operator: &Operator,
        _input: Vec<Chunk>,
    ) -> Result<Vec<Chunk>, VmError> {
        Err("vm: runtime does not implement aggregate".to_string())
    }

    /// Host hook for DML: the runtime performs the write and returns RETURNING
    /// rows (empty when the statement returns nothing).
    fn dml(
        &mut self,
        _operator: &Operator,
        _input: Vec<Chunk>,
    ) -> Result<Vec<Chunk>, VmError> {
        Err("vm: runtime does not implement dml".to_string())
    }

    /// Host hook for load/export/copy.
    fn io(
        &mut self,
        _operator: &Operator,
        _input: Vec<Chunk>,
    ) -> Result<Vec<Chunk>, VmError> {
        Err("vm: runtime does not implement io".to_string())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VmStats {
    pub batches: usize,
    pub rows: usize,
    pub elapsed_us: u64,
    /// Per-operator elapsed microseconds, in execution order.
    pub operator_elapsed_us: Vec<(u32, u64)>,
}

#[derive(Default)]
pub struct Vm {
    max_batches: Option<usize>,
}

impl Vm {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_batches(mut self, max_batches: usize) -> Self {
        self.max_batches = Some(max_batches);
        self
    }

    /// Execute one fragment of a plan.  The fragment must be a single linear
    /// chain ending in exactly one sink.
    pub fn execute(
        &self,
        plan: &ExecutionPlan,
        fragment_id: FragmentId,
        runtime: &mut dyn Runtime,
        sink: &mut dyn Sink,
    ) -> Result<VmStats, VmError> {
        plan.validate()?;
        let started = Instant::now();
        let fragment = plan.fragment(fragment_id);
        if fragment.sinks.len() != 1 {
            return Err(format!(
                "vm: fragment {:?} must have exactly one sink",
                fragment_id
            ));
        }
        let mut chain = linear_chain(fragment, fragment.sinks[0])?;
        let _sink = chain
            .pop()
            .ok_or_else(|| "vm: empty operator chain".to_string())?;
        let source = chain
            .first()
            .ok_or_else(|| "vm: empty operator chain".to_string())?;
        let source_operator = fragment.operator(*source);
        if !matches!(source_operator.op, ExecOp::Source(_)) {
            return Err("vm: chain does not start at a Source".to_string());
        }
        let mut source = runtime.open_source(source_operator)?;
        let mut stats = VmStats::default();
        let mut limit_state = chain
            .iter()
            .map(|id| fragment.operator(*id))
            .find(|operator| matches!(operator.op, ExecOp::Limit))
            .map(|operator| LimitState::from_payload(&operator.payload))
            .unwrap_or(LimitState {
                skip: 0,
                take: usize::MAX,
                active: false,
            });

        while let Some(chunk) = source.next()? {
            if let Some(max) = self.max_batches {
                if stats.batches >= max {
                    return Err(format!("vm: exceeded {max} batches"));
                }
            }
            stats.batches += 1;
            let mut current = chunk;
            for operator_id in chain.iter().skip(1) {
                let operator = fragment.operator(*operator_id);
                let operator_started = Instant::now();
                match &operator.op {
                    ExecOp::Filter | ExecOp::PolicyFilter(_) => {
                        if let ExecOp::PolicyFilter(policy) = operator.op {
                            if plan.policies.get(policy as usize).is_none() {
                                return Err(format!(
                                    "vm: missing policy {policy} on operator {:?}",
                                    operator.id
                                ));
                            }
                        }
                        let scalar = operator.scalars.first().copied().or_else(|| {
                            if let ExecOp::PolicyFilter(policy) = operator.op {
                                plan.policies
                                    .get(policy as usize)
                                    .and_then(|policy| policy.using_scalar)
                            } else {
                                None
                            }
                        });
                        current = if let Some(scalar) = scalar {
                            eval_filter(&plan.scalar_programs, scalar, &current)?
                        } else {
                            runtime.filter(operator, current)?
                        };
                    }
                    ExecOp::Project => {
                        current = if !operator.scalars.is_empty() {
                            eval_project(&plan.scalar_programs, &operator.scalars, &current)?
                        } else {
                            runtime.project(operator, current)?
                        };
                    }
                    ExecOp::Limit => {
                        current = limit_state.apply(current)?;
                    }
                    ExecOp::Sink(_) => {
                        return Err("vm: sink must be the last operator".to_string());
                    }
                    other => {
                        return Err(format!(
                            "vm: operator {:?} is not supported in the linear VM",
                            other
                        ));
                    }
                }
                stats
                    .operator_elapsed_us
                    .push((operator.id.0, operator_started.elapsed().as_micros() as u64));
            }
            stats.rows += current.len();
            if sink.push(current)? == FlowControl::Stop {
                break;
            }
        }
        stats.elapsed_us = started.elapsed().as_micros() as u64;
        Ok(stats)
    }

    /// Execute with column masks applied at the sink boundary.
    pub fn execute_masked(
        &self,
        plan: &ExecutionPlan,
        fragment_id: FragmentId,
        runtime: &mut dyn Runtime,
        sink: &mut dyn Sink,
        masks: &[crate::security::ColumnMask],
        roles: &[String],
    ) -> Result<VmStats, VmError> {
        let mut masked = MaskedSink::new(sink, masks, roles);
        self.execute(plan, fragment_id, runtime, &mut masked)
    }

    /// Execute a bitcode program: decode to ExecutionPlan, then run fragment 0.
    pub fn execute_bitcode(
        &self,
        program: &crate::bitcode::BitcodeProgram,
        runtime: &mut dyn Runtime,
        sink: &mut dyn Sink,
    ) -> Result<VmStats, VmError> {
        let plan = ExecutionPlan::from_bitcode(program)?;
        self.execute(&plan, FragmentId(0), runtime, sink)
    }
}

fn linear_chain(
    fragment: &crate::exec_plan::Fragment,
    sink: OperatorId,
) -> Result<Vec<OperatorId>, VmError> {
    let mut chain = Vec::new();
    let mut current = sink;
    loop {
        chain.push(current);
        let operator = fragment.operator(current);
        if matches!(operator.op, ExecOp::Sink(_)) && operator.inputs.len() != 1 {
            return Err("vm: sink must have exactly one input".to_string());
        }
        if matches!(operator.op, ExecOp::Source(_)) {
            break;
        }
        if operator.inputs.len() != 1 {
            return Err(format!(
                "vm: operator {:?} is not a linear single-input operator",
                operator.id
            ));
        }
        current = operator.inputs[0].operator;
    }
    chain.reverse();
    Ok(chain)
}

pub fn source_kind(operator: &Operator) -> Result<SourceKind, VmError> {
    match operator.op {
        ExecOp::Source(kind) => Ok(kind),
        _ => Err(format!("vm: operator {:?} is not a Source", operator.id)),
    }
}

fn eval_filter(programs: &[ScalarProgram], scalar: u32, chunk: &Chunk) -> Result<Chunk, VmError> {
    let program = programs
        .get(scalar as usize)
        .ok_or_else(|| format!("vm: missing scalar program {scalar}"))?;
    // Fast path: evaluate a simple column comparison straight off the column,
    // without building a row buffer per record.
    if let Some((column, _, _)) = program.as_column_compare() {
        if let Some(values) = chunk.column(column as usize) {
            if let Some(keep) = program.filter_column(values) {
                return chunk.filter_rows(&keep);
            }
        }
    }
    let mut keep = Vec::with_capacity(chunk.len());
    for index in 0..chunk.len() {
        let row = chunk
            .row(index)
            .ok_or_else(|| "vm: row out of range".to_string())?;
        let value = program.eval_row(&row, &[])?;
        keep.push(value.as_bool().unwrap_or(false));
    }
    chunk.filter_rows(&keep)
}

fn eval_project(
    programs: &[ScalarProgram],
    scalars: &[u32],
    chunk: &Chunk,
) -> Result<Chunk, VmError> {
    let mut columns: Vec<Vec<Value>> = Vec::with_capacity(scalars.len());
    for scalar in scalars {
        let program = programs
            .get(*scalar as usize)
            .ok_or_else(|| format!("vm: missing scalar program {scalar}"))?;
        let mut column = Vec::with_capacity(chunk.len());
        for index in 0..chunk.len() {
            let row = chunk
                .row(index)
                .ok_or_else(|| "vm: row out of range".to_string())?;
            column.push(program.eval_row(&row, &[])?);
        }
        columns.push(column);
    }
    Chunk::new(columns)
}

impl Vm {
    /// Execute a fragment as a DAG, materializing each operator output.  This is
    /// the reference path for multi-input operators; it is deliberately not
    /// streaming across joins yet.
    pub fn execute_dag(
        &self,
        plan: &ExecutionPlan,
        fragment_id: FragmentId,
        runtime: &mut dyn Runtime,
        sink: &mut dyn Sink,
    ) -> Result<VmStats, VmError> {
        plan.validate()?;
        let started = Instant::now();
        let fragment = plan.fragment(fragment_id);
        if fragment.sinks.len() != 1 {
            return Err(format!(
                "vm: fragment {:?} must have exactly one sink",
                fragment_id
            ));
        }
        let mut cache = BTreeMap::new();
        let chunks = eval_operator(
            plan,
            fragment,
            fragment.sinks[0],
            runtime,
            &mut cache,
            self.max_batches,
        )?;
        let mut stats = VmStats::default();
        for chunk in chunks {
            stats.batches += 1;
            stats.rows += chunk.len();
            if sink.push(chunk)? == FlowControl::Stop {
                break;
            }
        }
        stats.elapsed_us = started.elapsed().as_micros() as u64;
        Ok(stats)
    }
}

fn eval_operator(
    plan: &ExecutionPlan,
    fragment: &Fragment,
    operator_id: OperatorId,
    runtime: &mut dyn Runtime,
    cache: &mut BTreeMap<OperatorId, Vec<Chunk>>,
    max_batches: Option<usize>,
) -> Result<Vec<Chunk>, VmError> {
    if let Some(chunks) = cache.get(&operator_id) {
        return Ok(chunks.clone());
    }
    let operator = fragment.operator(operator_id);
    let chunks = match &operator.op {
        ExecOp::Source(SourceKind::RecursiveInput) => {
            return Err("vm: recursive input is only valid inside a recursive CTE".to_string());
        }
        ExecOp::Source(_) => {
            let mut source = runtime.open_source(operator)?;
            let mut chunks = Vec::new();
            while let Some(chunk) = source.next()? {
                if let Some(max) = max_batches {
                    if chunks.len() >= max {
                        return Err(format!("vm: exceeded {max} batches"));
                    }
                }
                chunks.push(chunk);
            }
            chunks
        }
        ExecOp::Sink(_) => {
            if operator.inputs.len() != 1 {
                return Err("vm: sink must have one input".to_string());
            }
            eval_operator(
                plan,
                fragment,
                operator.inputs[0].operator,
                runtime,
                cache,
                max_batches,
            )?
        }
        ExecOp::Filter | ExecOp::PolicyFilter(_) => {
            let input = single_input(plan, fragment, operator, runtime, cache, max_batches)?;
            let mut out = Vec::new();
            for chunk in input {
                let filtered = if let Some(scalar) = operator.scalars.first() {
                    eval_filter(&plan.scalar_programs, *scalar, &chunk)?
                } else {
                    runtime.filter(operator, chunk)?
                };
                out.push(filtered);
            }
            out
        }
        ExecOp::Project => {
            let input = single_input(plan, fragment, operator, runtime, cache, max_batches)?;
            let mut out = Vec::new();
            for chunk in input {
                out.push(if !operator.scalars.is_empty() {
                    eval_project(&plan.scalar_programs, &operator.scalars, &chunk)?
                } else {
                    runtime.project(operator, chunk)?
                });
            }
            out
        }
        ExecOp::Limit => {
            let input = single_input(plan, fragment, operator, runtime, cache, max_batches)?;
            apply_limit(input, &operator.payload)?
        }
        ExecOp::Join { kind, join_type } => {
            if operator.inputs.len() != 2 {
                return Err("vm: join requires two inputs".to_string());
            }
            let left = eval_operator(
                plan,
                fragment,
                operator.inputs[0].operator,
                runtime,
                cache,
                max_batches,
            )?;
            let right = eval_operator(
                plan,
                fragment,
                operator.inputs[1].operator,
                runtime,
                cache,
                max_batches,
            )?;
            if *kind == JoinKind::Hash {
                let left_width = input_width(fragment, operator.inputs[0], &left);
                let right_width = input_width(fragment, operator.inputs[1], &right);
                builtin_join(operator, left, right, *join_type, left_width, right_width)?
            } else if *join_type == JoinType::Inner {
                runtime.join(operator, left, right)?
            } else {
                return Err(format!(
                    "vm: outer join with {kind:?} requires a host runtime that implements it"
                ));
            }
        }
        ExecOp::Aggregate { kind, mode } => {
            let input = single_input(plan, fragment, operator, runtime, cache, max_batches)?;
            match (kind, mode) {
                (AggregateKind::Hash, AggregateMode::Complete) => {
                    builtin_hash_aggregate(plan, operator, input)?
                }
                (AggregateKind::Hash, AggregateMode::Partial1) => {
                    partial_hash_aggregate(plan, operator, input)?
                }
                (AggregateKind::Hash, AggregateMode::Partial2) => {
                    merge_partial_aggregate(plan, operator, input)?
                }
                (AggregateKind::Hash, AggregateMode::Final) => {
                    final_hash_aggregate(plan, operator, input)?
                }
                (AggregateKind::Hash, AggregateMode::Dedup) => {
                    dedup_aggregate(plan, operator, input)?
                }
                (AggregateKind::Stream, AggregateMode::Complete) => {
                    stream_aggregate(plan, operator, input)?
                }
                _ => runtime.aggregate(operator, input)?,
            }
        }
        ExecOp::SemiJoin { .. } => {
            if operator.inputs.len() != 2 {
                return Err("vm: semi join requires two inputs".to_string());
            }
            let left =
                eval_operator(plan, fragment, operator.inputs[0].operator, runtime, cache, max_batches)?;
            let right =
                eval_operator(plan, fragment, operator.inputs[1].operator, runtime, cache, max_batches)?;
            builtin_semi_join(operator, left, right)?
        }
        ExecOp::SetOp { .. } => {
            if operator.inputs.len() != 2 {
                return Err("vm: set operation requires two inputs".to_string());
            }
            let left =
                eval_operator(plan, fragment, operator.inputs[0].operator, runtime, cache, max_batches)?;
            let right =
                eval_operator(plan, fragment, operator.inputs[1].operator, runtime, cache, max_batches)?;
            builtin_setop(operator, left, right)?
        }
        ExecOp::Distinct => {
            let input = single_input(plan, fragment, operator, runtime, cache, max_batches)?;
            builtin_distinct(input)?
        }
        ExecOp::DistinctOn { keys } => {
            let input = single_input(plan, fragment, operator, runtime, cache, max_batches)?;
            builtin_distinct_on(input, keys)?
        }
        ExecOp::RecursiveCte { max_iterations } => {
            if operator.inputs.len() != 2 {
                return Err("vm: recursive cte requires base and step inputs".to_string());
            }
            let base = eval_operator(
                plan,
                fragment,
                operator.inputs[0].operator,
                runtime,
                cache,
                max_batches,
            )?;
            let base_rows = collect_rows(&base)?;
            let step = operator.inputs[1].operator;
            let recursive_source = find_recursive_source(fragment, step)?;
            let reachable = reachable_operators(fragment, step);
            let width = base_rows
                .first()
                .map(Vec::len)
                .or_else(|| operator.output.as_ref().map(|output| output.columns.len()))
                .unwrap_or(0);

            let mut seen = std::collections::HashSet::new();
            let mut all_rows = Vec::new();
            for row in &base_rows {
                if seen.insert(row_fingerprint(row)) {
                    all_rows.push(row.clone());
                }
            }
            let mut working = base;
            for _ in 0..*max_iterations {
                for id in &reachable {
                    cache.remove(id);
                }
                cache.insert(recursive_source, working.clone());
                let step_chunks =
                    eval_operator(plan, fragment, step, runtime, cache, max_batches)?;
                let mut fresh = Vec::new();
                for row in collect_rows(&step_chunks)? {
                    if seen.insert(row_fingerprint(&row)) {
                        fresh.push(row);
                    }
                }
                if fresh.is_empty() {
                    return rows_to_chunks(&all_rows, width);
                }
                all_rows.extend(fresh.iter().cloned());
                working = rows_to_chunks(&fresh, width)?;
            }
            return Err(format!(
                "vm: recursive cte exceeded {max_iterations} iterations"
            ));
        }
        ExecOp::Sort => {
            let input = single_input(plan, fragment, operator, runtime, cache, max_batches)?;
            let keys = operator
                .properties
                .as_ref()
                .map(|properties| properties.ordering.clone())
                .unwrap_or_default();
            if keys.is_empty() {
                input
            } else {
                sort_chunks(input, &keys)?
            }
        }
        ExecOp::Window => {
            let input = single_input(plan, fragment, operator, runtime, cache, max_batches)?;
            builtin_window(operator, input)?
        }
        ExecOp::Exchange(_) => {
            let mut input = Vec::new();
            for port in &operator.inputs {
                input.extend(eval_operator(
                    plan,
                    fragment,
                    port.operator,
                    runtime,
                    cache,
                    max_batches,
                )?);
            }
            builtin_exchange(operator, input)?
        }
        ExecOp::Dml(_) => {
            let input = single_input(plan, fragment, operator, runtime, cache, max_batches)?;
            runtime.dml(operator, input)?
        }
        ExecOp::Io(_) => {
            let input = single_input(plan, fragment, operator, runtime, cache, max_batches)?;
            runtime.io(operator, input)?
        }
    };
    cache.insert(operator_id, chunks.clone());
    Ok(chunks)
}

fn single_input(
    plan: &ExecutionPlan,
    fragment: &Fragment,
    operator: &Operator,
    runtime: &mut dyn Runtime,
    cache: &mut BTreeMap<OperatorId, Vec<Chunk>>,
    max_batches: Option<usize>,
) -> Result<Vec<Chunk>, VmError> {
    if operator.inputs.len() != 1 {
        return Err(format!(
            "vm: operator {:?} requires exactly one input",
            operator.id
        ));
    }
    eval_operator(
        plan,
        fragment,
        operator.inputs[0].operator,
        runtime,
        cache,
        max_batches,
    )
}

fn builtin_distinct_on(input: Vec<Chunk>, keys: &[u32]) -> Result<Vec<Chunk>, VmError> {
    let rows = collect_rows(&input)?;
    let width = rows.first().map_or(0, Vec::len);
    let mut seen = std::collections::HashSet::new();
    let mut kept = Vec::new();
    for row in rows {
        let mut key = String::new();
        for index in keys {
            let value = row
                .get(*index as usize)
                .ok_or_else(|| format!("vm: distinct_on key {index} out of range"))?;
            key.push_str(&format!("{value:?}"));
            key.push('|');
        }
        if seen.insert(key) {
            kept.push(row);
        }
    }
    rows_to_chunks(&kept, width)
}

fn row_fingerprint(row: &[Value]) -> String {
    let mut key = String::new();
    for value in row {
        key.push_str(&format!("{value:?}"));
        key.push('|');
    }
    key
}

fn rows_to_chunks(rows: &[Vec<Value>], width: usize) -> Result<Vec<Chunk>, VmError> {
    let width = rows.first().map_or(width, Vec::len).max(width);
    let mut columns = vec![Vec::with_capacity(rows.len()); width];
    for row in rows {
        for (index, column) in columns.iter_mut().enumerate() {
            column.push(row.get(index).cloned().unwrap_or(Value::Null));
        }
    }
    Ok(vec![Chunk::new(columns)?])
}

fn reachable_operators(fragment: &Fragment, root: OperatorId) -> Vec<OperatorId> {
    let mut seen = std::collections::HashSet::new();
    let mut stack = vec![root];
    let mut out = Vec::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        out.push(id);
        for input in &fragment.operator(id).inputs {
            stack.push(input.operator);
        }
    }
    out
}

fn find_recursive_source(fragment: &Fragment, root: OperatorId) -> Result<OperatorId, VmError> {
    let mut found = None;
    for id in reachable_operators(fragment, root) {
        if matches!(
            fragment.operator(id).op,
            ExecOp::Source(SourceKind::RecursiveInput)
        ) {
            if found.is_some() {
                return Err("vm: recursive cte has multiple recursive inputs".to_string());
            }
            found = Some(id);
        }
    }
    found.ok_or_else(|| "vm: recursive cte step has no recursive input".to_string())
}

fn input_width(fragment: &Fragment, port: crate::exec_plan::PortRef, chunks: &[Chunk]) -> usize {
    chunks
        .first()
        .map_or_else(|| {
            fragment
                .operator(port.operator)
                .output
                .as_ref()
                .map_or(0, |output| output.columns.len())
        }, Chunk::column_count)
}

fn collect_rows(chunks: &[Chunk]) -> Result<Vec<Vec<Value>>, VmError> {
    let mut rows = Vec::new();
    for chunk in chunks {
        for index in 0..chunk.len() {
            rows.push(
                chunk
                    .row(index)
                    .ok_or_else(|| "vm: row out of range".to_string())?,
            );
        }
    }
    Ok(rows)
}

fn builtin_join(
    operator: &Operator,
    left: Vec<Chunk>,
    right: Vec<Chunk>,
    join_type: JoinType,
    left_width: usize,
    right_width: usize,
) -> Result<Vec<Chunk>, VmError> {
    let left_rows = collect_rows(&left)?;
    let right_rows = collect_rows(&right)?;
    let mut columns: Vec<Vec<Value>> = vec![Vec::new(); left_width + right_width];

    if matches!(join_type, JoinType::Cross | JoinType::Lateral) {
        for left_row in &left_rows {
            for right_row in &right_rows {
                push_joined(&mut columns, left_row, right_row, left_width, right_width);
            }
        }
        return Ok(vec![Chunk::new(columns)?]);
    }

    let pairs = join_pairs(operator)?;
    let mut table: HashMap<String, Vec<(usize, Vec<Value>)>> = HashMap::new();
    for (index, row) in right_rows.iter().enumerate() {
        if let Some(key) = row_key_checked(row, pairs.iter().map(|(_, right)| *right))? {
            table.entry(key).or_default().push((index, row.clone()));
        }
    }
    let mut matched_right = vec![false; right_rows.len()];

    for left_row in &left_rows {
        let key = row_key_checked(left_row, pairs.iter().map(|(left, _)| *left))?;
        let matches = key.as_ref().and_then(|key| table.get(key));
        match matches {
            Some(matches) => {
                for (index, right_row) in matches {
                    matched_right[*index] = true;
                    push_joined(&mut columns, left_row, right_row, left_width, right_width);
                }
            }
            None if matches!(join_type, JoinType::Left | JoinType::Full) => {
                let nulls = vec![Value::Null; right_width];
                push_joined(&mut columns, left_row, &nulls, left_width, right_width);
            }
            None => {}
        }
    }

    if matches!(join_type, JoinType::Right | JoinType::Full) {
        for (index, right_row) in right_rows.iter().enumerate() {
            if !matched_right[index] {
                let nulls = vec![Value::Null; left_width];
                push_joined(&mut columns, &nulls, right_row, left_width, right_width);
            }
        }
    }

    Ok(vec![Chunk::new(columns)?])
}

fn push_joined(
    columns: &mut [Vec<Value>],
    left_row: &[Value],
    right_row: &[Value],
    left_width: usize,
    right_width: usize,
) {
    for column in 0..left_width {
        columns[column].push(left_row.get(column).cloned().unwrap_or(Value::Null));
    }
    for column in 0..right_width {
        columns[left_width + column].push(right_row.get(column).cloned().unwrap_or(Value::Null));
    }
}

fn join_pairs(operator: &Operator) -> Result<Vec<(usize, usize)>, VmError> {
    if operator.payload.is_empty() {
        return Ok(vec![(0, 0)]);
    }
    if !operator.payload.len().is_multiple_of(2) {
        return Err("vm: join payload must be left/right column pairs".to_string());
    }
    Ok(operator
        .payload
        .chunks(2)
        .map(|pair| (pair[0] as usize, pair[1] as usize))
        .collect())
}

fn row_key_checked(
    row: &[Value],
    indices: impl Iterator<Item = usize>,
) -> Result<Option<String>, VmError> {
    let mut key = String::new();
    for index in indices {
        let value = row
            .get(index)
            .ok_or_else(|| format!("vm: join key column {index} out of range"))?;
        // SQL equality never matches NULL, so a NULL key row cannot join.
        if value.is_null() {
            return Ok(None);
        }
        key.push_str(&format!("{value:?}"));
        key.push('|');
    }
    Ok(Some(key))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AggFunc {
    Count,
    Sum,
    Min,
    Max,
    Avg,
}

impl AggFunc {
    fn from_u32(value: u32) -> Result<Self, VmError> {
        match value {
            0 => Ok(Self::Count),
            1 => Ok(Self::Sum),
            2 => Ok(Self::Min),
            3 => Ok(Self::Max),
            4 => Ok(Self::Avg),
            other => Err(format!("vm: unknown aggregate function {other}")),
        }
    }
}

enum AggState {
    Count(i64),
    Sum {
        int: i64,
        float: f64,
        is_float: bool,
        seen: bool,
    },
    Min(Option<Value>),
    Max(Option<Value>),
    Avg {
        sum: f64,
        count: i64,
    },
}

impl AggState {
    fn new(func: AggFunc) -> Self {
        match func {
            AggFunc::Count => Self::Count(0),
            AggFunc::Sum => Self::Sum {
                int: 0,
                float: 0.0,
                is_float: false,
                seen: false,
            },
            AggFunc::Min => Self::Min(None),
            AggFunc::Max => Self::Max(None),
            AggFunc::Avg => Self::Avg { sum: 0.0, count: 0 },
        }
    }

    fn to_state_values(&self) -> Vec<Value> {
        match self {
            Self::Count(count) => vec![Value::Int(*count)],
            Self::Sum {
                int,
                float,
                is_float,
                seen,
            } => vec![if !*seen {
                Value::Int(0)
            } else if *is_float {
                Value::Float(*float)
            } else {
                Value::Int(*int)
            }],
            Self::Min(value) | Self::Max(value) => vec![value.clone().unwrap_or(Value::Null)],
            Self::Avg { sum, count } => vec![Value::Float(*sum), Value::Int(*count)],
        }
    }

    fn from_state_values(func: AggFunc, values: &[Value]) -> Result<Self, VmError> {
        match func {
            AggFunc::Count => Ok(Self::Count(
                values.first().and_then(Value::as_i64).unwrap_or(0),
            )),
            AggFunc::Sum => {
                let value = values.first().cloned().unwrap_or(Value::Int(0));
                match value {
                    Value::Int(int) => Ok(Self::Sum {
                        int,
                        float: 0.0,
                        is_float: false,
                        seen: true,
                    }),
                    Value::Float(float) => Ok(Self::Sum {
                        int: 0,
                        float,
                        is_float: true,
                        seen: true,
                    }),
                    Value::Null => Ok(Self::Sum {
                        int: 0,
                        float: 0.0,
                        is_float: false,
                        seen: false,
                    }),
                    other => Err(format!("vm: invalid sum state {other:?}")),
                }
            }
            AggFunc::Min => Ok(Self::Min(values.first().cloned().filter(|v| !v.is_null()))),
            AggFunc::Max => Ok(Self::Max(values.first().cloned().filter(|v| !v.is_null()))),
            AggFunc::Avg => Ok(Self::Avg {
                sum: values
                    .first()
                    .and_then(|value| match value {
                        Value::Float(value) => Some(*value),
                        Value::Int(value) => Some(*value as f64),
                        _ => None,
                    })
                    .unwrap_or(0.0),
                count: values.get(1).and_then(Value::as_i64).unwrap_or(0),
            }),
        }
    }

    fn merge(&mut self, other: &Self) {
        let is_min = matches!(self, Self::Min(_));
        match (self, other) {
            (Self::Count(left), Self::Count(right)) => *left += right,
            (
                Self::Sum {
                    int,
                    float,
                    is_float,
                    seen,
                },
                Self::Sum {
                    int: other_int,
                    float: other_float,
                    is_float: other_is_float,
                    seen: other_seen,
                },
            ) => {
                if *other_is_float {
                    if !*is_float {
                        *float = *int as f64;
                        *is_float = true;
                    }
                    *float += *other_float;
                } else {
                    *int += *other_int;
                }
                *seen |= *other_seen;
            }
            (Self::Min(left), Self::Min(right)) | (Self::Max(left), Self::Max(right)) => {
                if let Some(right) = right {
                    match left {
                        Some(left_value) => {
                            let take = if is_min {
                                compare_values(right, left_value).is_lt()
                            } else {
                                compare_values(right, left_value).is_gt()
                            };
                            if take {
                                *left = Some(right.clone());
                            }
                        }
                        None => *left = Some(right.clone()),
                    }
                }
            }
            (
                Self::Avg { sum, count },
                Self::Avg {
                    sum: other_sum,
                    count: other_count,
                },
            ) => {
                *sum += *other_sum;
                *count += *other_count;
            }
            _ => {}
        }
    }

    fn update(&mut self, value: &Value) {
        match self {
            Self::Count(count) => {
                if !value.is_null() {
                    *count += 1;
                }
            }
            Self::Sum {
                int,
                float,
                is_float,
                seen,
            } => match value {
                Value::Null => {}
                Value::Int(value) => {
                    if *is_float {
                        *float += *value as f64;
                    } else {
                        *int += value;
                    }
                    *seen = true;
                }
                Value::Float(value) => {
                    if !*is_float {
                        *float = *int as f64;
                        *is_float = true;
                    }
                    *float += value;
                    *seen = true;
                }
                _ => {}
            },
            Self::Min(current) => {
                if !value.is_null()
                    && current
                        .as_ref()
                        .is_none_or(|existing| compare_values(value, existing).is_lt())
                {
                    *current = Some(value.clone());
                }
            }
            Self::Max(current) => {
                if !value.is_null()
                    && current
                        .as_ref()
                        .is_none_or(|existing| compare_values(value, existing).is_gt())
                {
                    *current = Some(value.clone());
                }
            }
            Self::Avg { sum, count } => match value {
                Value::Null => {}
                Value::Int(value) => {
                    *sum += *value as f64;
                    *count += 1;
                }
                Value::Float(value) => {
                    *sum += value;
                    *count += 1;
                }
                _ => {}
            },
        }
    }

    fn finish(&self) -> Value {
        match self {
            Self::Count(count) => Value::Int(*count),
            Self::Sum {
                int,
                float,
                is_float,
                seen,
            } => {
                if !seen {
                    Value::Null
                } else if *is_float {
                    Value::Float(*float)
                } else {
                    Value::Int(*int)
                }
            }
            Self::Min(value) | Self::Max(value) => value.clone().unwrap_or(Value::Null),
            Self::Avg { sum, count } => {
                if *count == 0 {
                    Value::Null
                } else {
                    Value::Float(*sum / *count as f64)
                }
            }
        }
    }
}

fn compare_values(left: &Value, right: &Value) -> std::cmp::Ordering {
    match (left, right) {
        (Value::Int(left), Value::Int(right)) => left.cmp(right),
        (Value::Float(left), Value::Float(right)) => left.total_cmp(right),
        (Value::Text(left), Value::Text(right)) => left.cmp(right),
        _ => std::cmp::Ordering::Equal,
    }
}

fn builtin_hash_aggregate(
    plan: &ExecutionPlan,
    operator: &Operator,
    input: Vec<Chunk>,
) -> Result<Vec<Chunk>, VmError> {
    let (group_keys, aggs) = aggregate_spec(operator)?;
    let mut groups: BTreeMap<String, (Vec<Value>, Vec<AggState>)> = BTreeMap::new();
    let mut saw_row = false;
    for chunk in &input {
        for index in 0..chunk.len() {
            saw_row = true;
            let row = chunk
                .row(index)
                .ok_or_else(|| "vm: row out of range".to_string())?;
            let key_values = eval_programs(&plan.scalar_programs, &group_keys, &row)?;
            let key = format!("{key_values:?}");
            let entry = groups.entry(key).or_insert_with(|| {
                (
                    key_values,
                    aggs.iter().map(|(func, _)| AggState::new(*func)).collect(),
                )
            });
            for (state, (_, arg)) in entry.1.iter_mut().zip(aggs.iter()) {
                let value = match arg {
                    Some(scalar) => eval_program(&plan.scalar_programs, *scalar, &row)?,
                    None => Value::Int(1),
                };
                state.update(&value);
            }
        }
    }
    if group_keys.is_empty() && !saw_row {
        groups.insert(
            String::new(),
            (
                Vec::new(),
                aggs.iter().map(|(func, _)| AggState::new(*func)).collect(),
            ),
        );
    }
    let mut columns: Vec<Vec<Value>> = vec![Vec::new(); group_keys.len() + aggs.len()];
    for (key_values, states) in groups.values() {
        for (index, value) in key_values.iter().enumerate() {
            columns[index].push(value.clone());
        }
        for (index, state) in states.iter().enumerate() {
            columns[group_keys.len() + index].push(state.finish());
        }
    }
    Ok(vec![Chunk::new(columns)?])
}

type AggSpecs = Vec<(AggFunc, Option<u32>)>;

fn aggregate_spec(operator: &Operator) -> Result<(Vec<u32>, AggSpecs), VmError> {
    let payload = &operator.payload;
    if payload.is_empty() {
        return Err("vm: aggregate payload is empty".to_string());
    }
    let group_count = payload[0] as usize;
    if payload.len() < 1 + group_count + 1 {
        return Err("vm: aggregate payload truncated".to_string());
    }
    let group_keys = payload[1..1 + group_count].to_vec();
    let mut index = 1 + group_count;
    let agg_count = payload[index] as usize;
    index += 1;
    let mut aggs = Vec::with_capacity(agg_count);
    for _ in 0..agg_count {
        if index + 1 >= payload.len() {
            return Err("vm: aggregate payload truncated".to_string());
        }
        let func = AggFunc::from_u32(payload[index])?;
        let arg = if payload[index + 1] == u32::MAX {
            None
        } else {
            Some(payload[index + 1])
        };
        aggs.push((func, arg));
        index += 2;
    }
    if index != payload.len() {
        return Err("vm: aggregate payload has trailing values".to_string());
    }
    Ok((group_keys, aggs))
}

fn eval_programs(
    programs: &[ScalarProgram],
    scalar_ids: &[u32],
    row: &[Value],
) -> Result<Vec<Value>, VmError> {
    let mut values = Vec::with_capacity(scalar_ids.len());
    for scalar in scalar_ids {
        values.push(eval_program(programs, *scalar, row)?);
    }
    Ok(values)
}

fn eval_program(programs: &[ScalarProgram], scalar: u32, row: &[Value]) -> Result<Value, VmError> {
    let program = programs
        .get(scalar as usize)
        .ok_or_else(|| format!("vm: missing scalar program {scalar}"))?;
    program.eval_row(row, &[])
}

fn state_width(func: AggFunc) -> usize {
    if func == AggFunc::Avg {
        2
    } else {
        1
    }
}

fn partial_hash_aggregate(
    plan: &ExecutionPlan,
    operator: &Operator,
    input: Vec<Chunk>,
) -> Result<Vec<Chunk>, VmError> {
    let (group_keys, aggs) = aggregate_spec(operator)?;
    let mut groups: BTreeMap<String, (Vec<Value>, Vec<AggState>)> = BTreeMap::new();
    let mut saw_row = false;
    for chunk in &input {
        for index in 0..chunk.len() {
            saw_row = true;
            let row = chunk
                .row(index)
                .ok_or_else(|| "vm: row out of range".to_string())?;
            let key_values = eval_programs(&plan.scalar_programs, &group_keys, &row)?;
            let key = format!("{key_values:?}");
            let entry = groups.entry(key).or_insert_with(|| {
                (
                    key_values,
                    aggs.iter().map(|(func, _)| AggState::new(*func)).collect(),
                )
            });
            for (state, (_, arg)) in entry.1.iter_mut().zip(aggs.iter()) {
                let value = match arg {
                    Some(scalar) => eval_program(&plan.scalar_programs, *scalar, &row)?,
                    None => Value::Int(1),
                };
                state.update(&value);
            }
        }
    }
    if group_keys.is_empty() && !saw_row {
        groups.insert(
            String::new(),
            (
                Vec::new(),
                aggs.iter().map(|(func, _)| AggState::new(*func)).collect(),
            ),
        );
    }
    let width: usize = aggs.iter().map(|(func, _)| state_width(*func)).sum();
    let mut columns: Vec<Vec<Value>> = vec![Vec::new(); group_keys.len() + width];
    for (key_values, states) in groups.values() {
        for (index, value) in key_values.iter().enumerate() {
            columns[index].push(value.clone());
        }
        let mut offset = group_keys.len();
        for state in states {
            for value in state.to_state_values() {
                columns[offset].push(value);
                offset += 1;
            }
        }
    }
    Ok(vec![Chunk::new(columns)?])
}

fn final_hash_aggregate(
    _plan: &ExecutionPlan,
    operator: &Operator,
    input: Vec<Chunk>,
) -> Result<Vec<Chunk>, VmError> {
    let (group_keys, aggs) = aggregate_spec(operator)?;
    let mut groups: BTreeMap<String, (Vec<Value>, Vec<AggState>)> = BTreeMap::new();
    let mut saw_row = false;
    for chunk in &input {
        for index in 0..chunk.len() {
            saw_row = true;
            let row = chunk
                .row(index)
                .ok_or_else(|| "vm: row out of range".to_string())?;
            let key_values = row[..group_keys.len()].to_vec();
            let key = format!("{key_values:?}");
            let entry = groups.entry(key).or_insert_with(|| {
                (
                    key_values,
                    aggs.iter().map(|(func, _)| AggState::new(*func)).collect(),
                )
            });
            let mut offset = group_keys.len();
            for (state, (func, _)) in entry.1.iter_mut().zip(aggs.iter()) {
                let width = state_width(*func);
                let other = AggState::from_state_values(*func, &row[offset..offset + width])?;
                state.merge(&other);
                offset += width;
            }
        }
    }
    if group_keys.is_empty() && !saw_row {
        groups.insert(
            String::new(),
            (
                Vec::new(),
                aggs.iter().map(|(func, _)| AggState::new(*func)).collect(),
            ),
        );
    }
    let mut columns: Vec<Vec<Value>> = vec![Vec::new(); group_keys.len() + aggs.len()];
    for (key_values, states) in groups.values() {
        for (index, value) in key_values.iter().enumerate() {
            columns[index].push(value.clone());
        }
        for (index, state) in states.iter().enumerate() {
            columns[group_keys.len() + index].push(state.finish());
        }
    }
    Ok(vec![Chunk::new(columns)?])
}

/// Window functions over partition/order keys.
///
/// Payload: `[partition_count, partition_columns.., order_count,
/// (column, ascending).., function]` with function 0 = row_number, 1 = rank,
/// 2 = dense_rank.  The result appends one integer column.
fn builtin_window(operator: &Operator, input: Vec<Chunk>) -> Result<Vec<Chunk>, VmError> {
    let spec = crate::window::WindowSpec::parse(&operator.payload)?;
    let mut width = 0usize;
    let mut rows: Vec<Vec<Value>> = Vec::new();
    for chunk in &input {
        width = width.max(chunk.column_count());
        for index in 0..chunk.len() {
            rows.push(
                chunk
                    .row(index)
                    .ok_or_else(|| "vm: row out of range".to_string())?,
            );
        }
    }
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    for row in &mut rows {
        row.resize(width, Value::Null);
    }
    let computed = crate::window::compute(rows, &spec)?;
    let mut columns: Vec<Vec<Value>> = vec![Vec::with_capacity(computed.len()); width + 1];
    for row in computed {
        for (index, column) in columns.iter_mut().enumerate() {
            column.push(row.get(index).cloned().unwrap_or(Value::Null));
        }
    }
    Ok(vec![Chunk::new(columns)?])
}

/// Semi/anti join.  Payload: `[kind_code, anti_flag, left_col, right_col, ...]`.
fn builtin_semi_join(
    operator: &Operator,
    left: Vec<Chunk>,
    right: Vec<Chunk>,
) -> Result<Vec<Chunk>, VmError> {
    if operator.payload.len() < 2 {
        return Err("vm: semi join payload is empty".to_string());
    }
    let anti = operator.payload[1] != 0;
    let pairs = parse_pairs(&operator.payload[2..])?;
    let width = left.first().map_or(0, Chunk::column_count);
    let mut keys: std::collections::HashSet<String> = std::collections::HashSet::new();
    for chunk in &right {
        for index in 0..chunk.len() {
            let row = chunk
                .row(index)
                .ok_or_else(|| "vm: row out of range".to_string())?;
            if let Some(key) = row_key_checked(&row, pairs.iter().map(|(_, right)| *right))? {
                keys.insert(key);
            }
        }
    }
    let mut columns: Vec<Vec<Value>> = vec![Vec::new(); width];
    for chunk in &left {
        for index in 0..chunk.len() {
            let row = chunk
                .row(index)
                .ok_or_else(|| "vm: row out of range".to_string())?;
            let key = row_key_checked(&row, pairs.iter().map(|(left, _)| *left))?;
            let matched = key.as_ref().is_some_and(|key| keys.contains(key));
            if matched != anti {
                for (column, value) in row.iter().enumerate() {
                    columns[column].push(value.clone());
                }
            }
        }
    }
    Ok(vec![Chunk::new(columns)?])
}

/// UNION / EXCEPT / INTERSECT, with or without duplicates.
fn builtin_setop(
    operator: &Operator,
    left: Vec<Chunk>,
    right: Vec<Chunk>,
) -> Result<Vec<Chunk>, VmError> {
    let (kind, all) = match &operator.op {
        ExecOp::SetOp { kind, all } => (*kind, *all),
        _ => return Err("vm: not a set operation".to_string()),
    };
    let width = left.first().map_or(0, Chunk::column_count);
    let mut left_rows: Vec<Vec<Value>> = Vec::new();
    for chunk in &left {
        for index in 0..chunk.len() {
            left_rows.push(
                chunk
                    .row(index)
                    .ok_or_else(|| "vm: row out of range".to_string())?,
            );
        }
    }
    let mut right_rows: Vec<Vec<Value>> = Vec::new();
    for chunk in &right {
        for index in 0..chunk.len() {
            right_rows.push(
                chunk
                    .row(index)
                    .ok_or_else(|| "vm: row out of range".to_string())?,
            );
        }
    }

    let mut out: Vec<Vec<Value>> = Vec::new();
    match kind {
        crate::exec_plan::SetOpKind::Union => {
            out.extend(left_rows.iter().cloned());
            out.extend(right_rows.iter().cloned());
            if !all {
                let mut seen = std::collections::HashSet::new();
                out.retain(|row| seen.insert(format!("{row:?}")));
            }
        }
        crate::exec_plan::SetOpKind::Except => {
            let mut remaining = std::collections::HashMap::new();
            for row in &right_rows {
                *remaining.entry(format!("{row:?}")).or_insert(0usize) += 1;
            }
            let mut seen = std::collections::HashSet::new();
            for row in &left_rows {
                let key = format!("{row:?}");
                if !all && !seen.insert(key.clone()) {
                    continue;
                }
                match remaining.get_mut(&key) {
                    Some(count) if *count > 0 => {
                        if all {
                            *count -= 1;
                        }
                    }
                    _ => out.push(row.clone()),
                }
            }
        }
        crate::exec_plan::SetOpKind::Intersect => {
            let mut remaining = std::collections::HashMap::new();
            for row in &right_rows {
                *remaining.entry(format!("{row:?}")).or_insert(0usize) += 1;
            }
            let mut seen = std::collections::HashSet::new();
            for row in &left_rows {
                let key = format!("{row:?}");
                if !all && !seen.insert(key.clone()) {
                    continue;
                }
                match remaining.get_mut(&key) {
                    Some(count) if *count > 0 => {
                        out.push(row.clone());
                        if all {
                            *count -= 1;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    let mut columns: Vec<Vec<Value>> = vec![Vec::new(); width];
    for row in out {
        for (index, column) in columns.iter_mut().enumerate() {
            column.push(row.get(index).cloned().unwrap_or(Value::Null));
        }
    }
    Ok(vec![Chunk::new(columns)?])
}

fn builtin_distinct(input: Vec<Chunk>) -> Result<Vec<Chunk>, VmError> {
    let width = input.first().map_or(0, Chunk::column_count);
    let mut seen = std::collections::HashSet::new();
    let mut columns: Vec<Vec<Value>> = vec![Vec::new(); width];
    for chunk in &input {
        for index in 0..chunk.len() {
            let row = chunk
                .row(index)
                .ok_or_else(|| "vm: row out of range".to_string())?;
            if !seen.insert(format!("{row:?}")) {
                continue;
            }
            for (column, value) in row.iter().enumerate() {
                columns[column].push(value.clone());
            }
        }
    }
    Ok(vec![Chunk::new(columns)?])
}

fn parse_pairs(payload: &[u32]) -> Result<Vec<(usize, usize)>, VmError> {
    if !payload.len().is_multiple_of(2) {
        return Err("vm: join payload must be left/right column pairs".to_string());
    }
    Ok(payload
        .chunks(2)
        .map(|pair| (pair[0] as usize, pair[1] as usize))
        .collect())
}

#[derive(Clone, Copy, Debug)]
struct ArrowLimitState {
    skip: usize,
    take: usize,
    active: bool,
}

impl ArrowLimitState {
    fn from_chain(fragment: &Fragment, chain: &[OperatorId]) -> Self {
        chain
            .iter()
            .map(|id| fragment.operator(*id))
            .find(|operator| matches!(operator.op, ExecOp::Limit))
            .map(|operator| {
                let state = LimitState::from_payload(&operator.payload);
                Self {
                    skip: state.skip,
                    take: state.take,
                    active: state.active,
                }
            })
            .unwrap_or(Self {
                skip: 0,
                take: usize::MAX,
                active: false,
            })
    }

    fn apply(&mut self, chunk: crate::arrow_chunk::ArrowChunk) -> Result<crate::arrow_chunk::ArrowChunk, VmError> {
        if !self.active || self.take == 0 {
            return chunk.slice(0, 0);
        }
        let len = chunk.len();
        let skip = self.skip.min(len);
        self.skip -= skip;
        let available = len - skip;
        let take = available.min(self.take);
        self.take -= take;
        chunk.slice(skip, take)
    }
}

/// Streaming LIMIT/OFFSET state: payload is `[limit, offset]` (offset optional).
#[derive(Clone, Copy, Debug)]
struct LimitState {
    skip: usize,
    take: usize,
    active: bool,
}

impl LimitState {
    fn from_payload(payload: &[u32]) -> Self {
        match payload {
            [limit, offset, ..] => Self {
                skip: *offset as usize,
                take: *limit as usize,
                active: true,
            },
            [limit] => Self {
                skip: 0,
                take: *limit as usize,
                active: true,
            },
            _ => Self {
                skip: 0,
                take: usize::MAX,
                active: false,
            },
        }
    }

    fn apply(&mut self, chunk: Chunk) -> Result<Chunk, VmError> {
        if !self.active || self.take == 0 {
            return Chunk::new(vec![Vec::new(); chunk.column_count()]);
        }
        let len = chunk.len();
        let skip = self.skip.min(len);
        self.skip -= skip;
        let available = len - skip;
        let take = available.min(self.take);
        self.take -= take;
        chunk.slice_rows(skip, take)
    }
}

fn apply_limit(input: Vec<Chunk>, payload: &[u32]) -> Result<Vec<Chunk>, VmError> {
    let mut state = LimitState::from_payload(payload);
    if !state.active {
        return Ok(input);
    }
    let mut out = Vec::new();
    for chunk in input {
        if state.take == 0 {
            break;
        }
        let chunk = state.apply(chunk)?;
        if !chunk.is_empty() {
            out.push(chunk);
        }
    }
    Ok(out)
}

/// Exchange semantics inside one process.
///
/// `Hash` partitions rows into buckets by the payload keys: payload is
/// `[bucket_count, key_columns...]`.  `Gather`/`Passthrough` concatenate;
/// `Broadcast` also concatenates here because duplication is the runner's job.
fn builtin_exchange(operator: &Operator, inputs: Vec<Chunk>) -> Result<Vec<Chunk>, VmError> {
    let kind = match operator.op {
        ExecOp::Exchange(kind) => kind,
        _ => return Err("vm: not an exchange".to_string()),
    };
    if kind != crate::exec_plan::ExchangeKind::Hash {
        return Ok(inputs);
    }
    let buckets = operator.payload.first().copied().unwrap_or(0) as usize;
    let keys: Vec<usize> = operator
        .payload
        .iter()
        .skip(1)
        .map(|key| *key as usize)
        .collect();
    if buckets == 0 || keys.is_empty() {
        return Ok(inputs);
    }

    let mut parts: Vec<Vec<Vec<Value>>> = vec![Vec::new(); buckets];
    let mut width = 0usize;
    for chunk in &inputs {
        width = width.max(chunk.column_count());
        for index in 0..chunk.len() {
            let row = chunk
                .row(index)
                .ok_or_else(|| "vm: row out of range".to_string())?;
            let mut seed = String::new();
            for key in &keys {
                seed.push_str(&format!("{:?}|", row.get(*key).unwrap_or(&Value::Null)));
            }
            let bucket = (crate::plan_key::fnv1a64(seed.as_bytes()) as usize) % buckets;
            parts[bucket].push(row);
        }
    }

    let mut out = Vec::new();
    for bucket in parts {
        if bucket.is_empty() {
            continue;
        }
        let mut columns: Vec<Vec<Value>> = vec![Vec::with_capacity(bucket.len()); width];
        for row in bucket {
            for (index, column) in columns.iter_mut().enumerate() {
                column.push(row.get(index).cloned().unwrap_or(Value::Null));
            }
        }
        out.push(Chunk::new(columns)?);
    }
    Ok(out)
}

/// Stable sort of every input row by the required ordering keys.
fn sort_chunks(input: Vec<Chunk>, keys: &[crate::memo::SortKey]) -> Result<Vec<Chunk>, VmError> {
    let mut rows: Vec<Vec<Value>> = Vec::new();
    let mut width = 0usize;
    for chunk in &input {
        width = width.max(chunk.column_count());
        for index in 0..chunk.len() {
            rows.push(
                chunk
                    .row(index)
                    .ok_or_else(|| "vm: row out of range".to_string())?,
            );
        }
    }
    rows.sort_by(|left, right| compare_rows(left, right, keys));
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut columns: Vec<Vec<Value>> = vec![Vec::with_capacity(rows.len()); width];
    for row in rows {
        for (index, column) in columns.iter_mut().enumerate() {
            column.push(row.get(index).cloned().unwrap_or(Value::Null));
        }
    }
    Ok(vec![Chunk::new(columns)?])
}

fn compare_rows(left: &[Value], right: &[Value], keys: &[crate::memo::SortKey]) -> std::cmp::Ordering {
    for key in keys {
        let left = left.get(key.column as usize).unwrap_or(&Value::Null);
        let right = right.get(key.column as usize).unwrap_or(&Value::Null);
        // NULLS FIRST/LAST is absolute: direction only reverses non-NULL values.
        let ordering = match (left.is_null(), right.is_null()) {
            (true, true) => std::cmp::Ordering::Equal,
            (true, false) => {
                if key.nulls_first {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                }
            }
            (false, true) => {
                if key.nulls_first {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Less
                }
            }
            (false, false) => {
                let ordering = compare_values(left, right);
                if key.descending {
                    ordering.reverse()
                } else {
                    ordering
                }
            }
        };
        if ordering != std::cmp::Ordering::Equal {
            return ordering;
        }
    }
    std::cmp::Ordering::Equal
}

/// Partial2: merge partial1 states by group key, keeping the state layout.
fn merge_partial_aggregate(
    _plan: &ExecutionPlan,
    operator: &Operator,
    input: Vec<Chunk>,
) -> Result<Vec<Chunk>, VmError> {
    let (group_keys, aggs) = aggregate_spec(operator)?;
    let mut groups: BTreeMap<String, (Vec<Value>, Vec<AggState>)> = BTreeMap::new();
    let mut saw_row = false;
    for chunk in &input {
        for index in 0..chunk.len() {
            saw_row = true;
            let row = chunk
                .row(index)
                .ok_or_else(|| "vm: row out of range".to_string())?;
            let key_values = row[..group_keys.len()].to_vec();
            let key = format!("{key_values:?}");
            let entry = groups.entry(key).or_insert_with(|| {
                (
                    key_values.clone(),
                    aggs.iter().map(|(func, _)| AggState::new(*func)).collect(),
                )
            });
            let mut offset = group_keys.len();
            for (state, (func, _)) in entry.1.iter_mut().zip(aggs.iter()) {
                let width = state_width(*func);
                let other = AggState::from_state_values(*func, &row[offset..offset + width])?;
                state.merge(&other);
                offset += width;
            }
        }
    }
    if group_keys.is_empty() && !saw_row {
        groups.insert(
            String::new(),
            (
                Vec::new(),
                aggs.iter().map(|(func, _)| AggState::new(*func)).collect(),
            ),
        );
    }
    let width: usize = aggs.iter().map(|(func, _)| state_width(*func)).sum();
    let mut columns: Vec<Vec<Value>> = vec![Vec::new(); group_keys.len() + width];
    for (key_values, states) in groups.values() {
        for (index, value) in key_values.iter().enumerate() {
            columns[index].push(value.clone());
        }
        let mut offset = group_keys.len();
        for state in states {
            for value in state.to_state_values() {
                columns[offset].push(value);
                offset += 1;
            }
        }
    }
    Ok(vec![Chunk::new(columns)?])
}

/// Dedup: one row per distinct group key.  Aggregates are not allowed.
fn dedup_aggregate(
    plan: &ExecutionPlan,
    operator: &Operator,
    input: Vec<Chunk>,
) -> Result<Vec<Chunk>, VmError> {
    let (group_keys, aggs) = aggregate_spec(operator)?;
    if !aggs.is_empty() {
        return Err("vm: dedup aggregate cannot carry aggregate functions".to_string());
    }
    let mut keys: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for chunk in &input {
        for index in 0..chunk.len() {
            let row = chunk
                .row(index)
                .ok_or_else(|| "vm: row out of range".to_string())?;
            let key_values = eval_programs(&plan.scalar_programs, &group_keys, &row)?;
            keys.entry(format!("{key_values:?}"))
                .or_insert(key_values);
        }
    }
    let mut columns: Vec<Vec<Value>> = vec![Vec::new(); group_keys.len()];
    for values in keys.values() {
        for (index, value) in values.iter().enumerate() {
            columns[index].push(value.clone());
        }
    }
    Ok(vec![Chunk::new(columns)?])
}

/// Stream aggregate: input must already be ordered by the group key.
fn stream_aggregate(
    plan: &ExecutionPlan,
    operator: &Operator,
    input: Vec<Chunk>,
) -> Result<Vec<Chunk>, VmError> {
    let (group_keys, aggs) = aggregate_spec(operator)?;
    let mut columns: Vec<Vec<Value>> = vec![Vec::new(); group_keys.len() + aggs.len()];
    let mut current: Option<(String, Vec<Value>, Vec<AggState>)> = None;
    let mut saw_row = false;

    fn flush(
        current: Option<(String, Vec<Value>, Vec<AggState>)>,
        group_keys: usize,
        columns: &mut [Vec<Value>],
    ) {
        if let Some((_, key_values, states)) = current {
            for (index, value) in key_values.iter().enumerate() {
                columns[index].push(value.clone());
            }
            for (index, state) in states.iter().enumerate() {
                columns[group_keys + index].push(state.finish());
            }
        }
    }

    for chunk in &input {
        for index in 0..chunk.len() {
            saw_row = true;
            let row = chunk
                .row(index)
                .ok_or_else(|| "vm: row out of range".to_string())?;
            let key_values = eval_programs(&plan.scalar_programs, &group_keys, &row)?;
            let key = format!("{key_values:?}");
            if let Some((_, previous_values, _)) = &current {
                if previous_values != &key_values {
                    let ordered = previous_values.iter().zip(key_values.iter()).all(|(left, right)| {
                        compare_values(left, right) != std::cmp::Ordering::Greater
                    });
                    if !ordered {
                        return Err(
                            "vm: stream aggregate requires input ordered by group key"
                                .to_string(),
                        );
                    }
                    flush(current.take(), group_keys.len(), &mut columns);
                }
            }
            let entry = current.get_or_insert_with(|| {
                (
                    key.clone(),
                    key_values.clone(),
                    aggs.iter().map(|(func, _)| AggState::new(*func)).collect(),
                )
            });
            for (state, (_, arg)) in entry.2.iter_mut().zip(aggs.iter()) {
                let value = match arg {
                    Some(scalar) => eval_program(&plan.scalar_programs, *scalar, &row)?,
                    None => Value::Int(1),
                };
                state.update(&value);
            }
        }
    }
    if group_keys.is_empty() && !saw_row {
        current = Some((
            String::new(),
            Vec::new(),
            aggs.iter().map(|(func, _)| AggState::new(*func)).collect(),
        ));
    }
    flush(current, group_keys.len(), &mut columns);
    Ok(vec![Chunk::new(columns)?])
}

impl Vm {
    pub fn execute_to_arrow(
        &self,
        plan: &ExecutionPlan,
        fragment_id: FragmentId,
        runtime: &mut dyn Runtime,
        sink: &mut dyn ArrowSink,
    ) -> Result<VmStats, VmError> {
        let mut adapter = ArrowSinkAdapter { sink };
        self.execute(plan, fragment_id, runtime, &mut adapter)
    }

    pub fn execute_dag_to_arrow(
        &self,
        plan: &ExecutionPlan,
        fragment_id: FragmentId,
        runtime: &mut dyn Runtime,
        sink: &mut dyn ArrowSink,
    ) -> Result<VmStats, VmError> {
        let mut adapter = ArrowSinkAdapter { sink };
        self.execute_dag(plan, fragment_id, runtime, &mut adapter)
    }
}

pub trait ArrowChunkSource {
    fn next(&mut self) -> Result<Option<crate::arrow_chunk::ArrowChunk>, VmError>;
}

pub trait ArrowRuntime {
    fn open_source(&mut self, operator: &Operator) -> Result<Box<dyn ArrowChunkSource>, VmError>;
    fn filter(
        &mut self,
        operator: &Operator,
        chunk: crate::arrow_chunk::ArrowChunk,
    ) -> Result<crate::arrow_chunk::ArrowChunk, VmError>;
    fn project(
        &mut self,
        operator: &Operator,
        chunk: crate::arrow_chunk::ArrowChunk,
    ) -> Result<crate::arrow_chunk::ArrowChunk, VmError>;

    fn join(
        &mut self,
        _operator: &Operator,
        _left: Vec<crate::arrow_chunk::ArrowChunk>,
        _right: Vec<crate::arrow_chunk::ArrowChunk>,
    ) -> Result<Vec<crate::arrow_chunk::ArrowChunk>, VmError> {
        Err("arrow vm: runtime does not implement join".to_string())
    }

    fn aggregate(
        &mut self,
        _operator: &Operator,
        _input: Vec<crate::arrow_chunk::ArrowChunk>,
    ) -> Result<Vec<crate::arrow_chunk::ArrowChunk>, VmError> {
        Err("arrow vm: runtime does not implement aggregate".to_string())
    }

    fn window(
        &mut self,
        _operator: &Operator,
        _input: Vec<crate::arrow_chunk::ArrowChunk>,
    ) -> Result<Vec<crate::arrow_chunk::ArrowChunk>, VmError> {
        Err("arrow vm: runtime does not implement window".to_string())
    }
}

#[derive(Default)]
pub struct ArrowVm {
    max_batches: Option<usize>,
}

impl ArrowVm {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_batches(mut self, max_batches: usize) -> Self {
        self.max_batches = Some(max_batches);
        self
    }

    pub fn execute(
        &self,
        plan: &ExecutionPlan,
        fragment_id: FragmentId,
        runtime: &mut dyn ArrowRuntime,
        sink: &mut dyn ArrowSink,
    ) -> Result<VmStats, VmError> {
        plan.validate()?;
        let fragment = plan.fragment(fragment_id);
        if fragment.sinks.len() != 1 {
            return Err("arrow vm: fragment must have one sink".to_string());
        }
        let mut chain = linear_chain(fragment, fragment.sinks[0])?;
        // A window is a pipeline breaker: it needs the whole input before it can
        // rank rows, so the linear path buffers instead of rejecting it.
        if chain
            .iter()
            .any(|id| matches!(fragment.operator(*id).op, ExecOp::Window))
        {
            return self.execute_buffered(plan, fragment, &chain, runtime, sink);
        }
        let _sink = chain
            .pop()
            .ok_or_else(|| "arrow vm: empty chain".to_string())?;
        let source = chain
            .first()
            .ok_or_else(|| "arrow vm: empty chain".to_string())?;
        let source_operator = fragment.operator(*source);
        if !matches!(source_operator.op, ExecOp::Source(_)) {
            return Err("arrow vm: chain does not start at Source".to_string());
        }
        let mut source = runtime.open_source(source_operator)?;
        let mut stats = VmStats::default();
        let mut arrow_limit = ArrowLimitState::from_chain(fragment, &chain);
        while let Some(chunk) = source.next()? {
            if let Some(max) = self.max_batches {
                if stats.batches >= max {
                    return Err(format!("arrow vm: exceeded {max} batches"));
                }
            }
            stats.batches += 1;
            stats.rows += chunk.len();
            let mut current = chunk;
            for operator_id in chain.iter().skip(1) {
                let operator = fragment.operator(*operator_id);
                match &operator.op {
                    ExecOp::Filter | ExecOp::PolicyFilter(_) => {
                        current = arrow_filter_chunk(plan, operator, current, runtime)?;
                    }
                    ExecOp::Project => {
                        current = runtime.project(operator, current)?;
                    }
                    ExecOp::Limit => {
                        current = arrow_limit.apply(current)?;
                    }
                    other => {
                        return Err(format!(
                            "arrow vm: operator {:?} is not supported in the linear Arrow VM",
                            other
                        ));
                    }
                }
            }
            if sink.push(current)? == FlowControl::Stop {
                break;
            }
        }
        Ok(stats)
    }
}

impl ArrowVm {
    /// Linear chain with a pipeline breaker (Window): buffer the input, run the
    /// blocking operator once, then stream the result through the rest of the
    /// chain.  Only filters/projects/limits are allowed around the window.
    fn execute_buffered(
        &self,
        plan: &ExecutionPlan,
        fragment: &Fragment,
        chain: &[OperatorId],
        runtime: &mut dyn ArrowRuntime,
        sink: &mut dyn ArrowSink,
    ) -> Result<VmStats, VmError> {
        let source = chain
            .first()
            .ok_or_else(|| "arrow vm: empty chain".to_string())?;
        let source_operator = fragment.operator(*source);
        if !matches!(source_operator.op, ExecOp::Source(_)) {
            return Err("arrow vm: chain does not start at Source".to_string());
        }
        let mut source = runtime.open_source(source_operator)?;
        let mut chunks = Vec::new();
        while let Some(chunk) = source.next()? {
            if let Some(max) = self.max_batches {
                if chunks.len() >= max {
                    return Err(format!("arrow vm: exceeded {max} batches"));
                }
            }
            chunks.push(chunk);
        }
        let mut limit = ArrowLimitState::from_chain(fragment, chain);
        for operator_id in chain.iter().skip(1) {
            let operator = fragment.operator(*operator_id);
            match &operator.op {
                ExecOp::Sink(_) => break,
                ExecOp::Filter | ExecOp::PolicyFilter(_) => {
                    let mut out = Vec::with_capacity(chunks.len());
                    for chunk in chunks {
                        out.push(arrow_filter_chunk(plan, operator, chunk, runtime)?);
                    }
                    chunks = out;
                }
                ExecOp::Project => {
                    let mut out = Vec::with_capacity(chunks.len());
                    for chunk in chunks {
                        out.push(runtime.project(operator, chunk)?);
                    }
                    chunks = out;
                }
                ExecOp::Limit => {
                    let mut out = Vec::with_capacity(chunks.len());
                    for chunk in chunks {
                        out.push(limit.apply(chunk)?);
                    }
                    chunks = out;
                }
                ExecOp::Window => {
                    if chunks.is_empty() || chunks.iter().all(crate::arrow_chunk::ArrowChunk::is_empty)
                    {
                        chunks = Vec::new();
                    } else {
                        let merged = crate::arrow_chunk::ArrowChunk::concat(&chunks)?;
                        chunks = match merged.window(operator) {
                            Some(Ok(chunk)) => vec![chunk],
                            _ => runtime.window(operator, chunks)?,
                        };
                    }
                }
                other => {
                    return Err(format!(
                        "arrow vm: operator {:?} is not supported in the linear Arrow VM",
                        other
                    ));
                }
            }
        }
        let mut stats = VmStats::default();
        for chunk in chunks {
            stats.batches += 1;
            stats.rows += chunk.len();
            if sink.push(chunk)? == FlowControl::Stop {
                break;
            }
        }
        Ok(stats)
    }

    pub fn execute_dag(
        &self,
        plan: &ExecutionPlan,
        fragment_id: FragmentId,
        runtime: &mut dyn ArrowRuntime,
        sink: &mut dyn ArrowSink,
    ) -> Result<VmStats, VmError> {
        plan.validate()?;
        let fragment = plan.fragment(fragment_id);
        if fragment.sinks.len() != 1 {
            return Err("arrow vm: fragment must have one sink".to_string());
        }
        let mut cache = BTreeMap::new();
        let chunks = eval_operator_arrow(
            plan,
            fragment,
            fragment.sinks[0],
            runtime,
            &mut cache,
            self.max_batches,
        )?;
        let mut stats = VmStats::default();
        for chunk in chunks {
            stats.batches += 1;
            stats.rows += chunk.len();
            if sink.push(chunk)? == FlowControl::Stop {
                break;
            }
        }
        Ok(stats)
    }
}

fn eval_operator_arrow(
    plan: &ExecutionPlan,
    fragment: &Fragment,
    operator_id: OperatorId,
    runtime: &mut dyn ArrowRuntime,
    cache: &mut BTreeMap<OperatorId, Vec<crate::arrow_chunk::ArrowChunk>>,
    max_batches: Option<usize>,
) -> Result<Vec<crate::arrow_chunk::ArrowChunk>, VmError> {
    if let Some(chunks) = cache.get(&operator_id) {
        return Ok(chunks.clone());
    }
    let operator = fragment.operator(operator_id);
    let chunks = match &operator.op {
        ExecOp::Source(SourceKind::RecursiveInput) => {
            return Err("vm: recursive input is only valid inside a recursive CTE".to_string());
        }
        ExecOp::Source(_) => {
            let mut source = runtime.open_source(operator)?;
            let mut chunks = Vec::new();
            while let Some(chunk) = source.next()? {
                if let Some(max) = max_batches {
                    if chunks.len() >= max {
                        return Err(format!("arrow vm: exceeded {max} batches"));
                    }
                }
                chunks.push(chunk);
            }
            chunks
        }
        ExecOp::Sink(_) => {
            if operator.inputs.len() != 1 {
                return Err("arrow vm: sink must have one input".to_string());
            }
            eval_operator_arrow(
                plan,
                fragment,
                operator.inputs[0].operator,
                runtime,
                cache,
                max_batches,
            )?
        }
        ExecOp::Filter | ExecOp::PolicyFilter(_) => {
            let input = single_input_arrow(plan, fragment, operator, runtime, cache, max_batches)?;
            let mut out = Vec::new();
            for chunk in input {
                // Columnar fast path: a simple comparison runs on the Arrow
                // array; anything else falls back to the runtime hook.
                let filtered = match operator.scalars.first() {
                    Some(scalar) => match plan.scalar_programs.get(*scalar as usize) {
                        Some(program) => match chunk.filter_program(program) {
                            Some(Ok(filtered)) => filtered,
                            _ => runtime.filter(operator, chunk)?,
                        },
                        None => runtime.filter(operator, chunk)?,
                    },
                    None => runtime.filter(operator, chunk)?,
                };
                out.push(filtered);
            }
            out
        }
        ExecOp::Project => {
            let input = single_input_arrow(plan, fragment, operator, runtime, cache, max_batches)?;
            let mut out = Vec::new();
            for chunk in input {
                out.push(runtime.project(operator, chunk)?);
            }
            out
        }
        ExecOp::Limit => {
            let input = single_input_arrow(plan, fragment, operator, runtime, cache, max_batches)?;
            let state = LimitState::from_payload(&operator.payload);
            if !state.active {
                input
            } else {
                let mut skip = state.skip;
                let mut take = state.take;
                let mut out = Vec::new();
                for chunk in input {
                    if take == 0 {
                        break;
                    }
                    let len = chunk.len();
                    let chunk_skip = skip.min(len);
                    skip -= chunk_skip;
                    let available = len - chunk_skip;
                    let chunk_take = available.min(take);
                    take -= chunk_take;
                    if chunk_take > 0 {
                        out.push(chunk.slice(chunk_skip, chunk_take)?);
                    }
                }
                out
            }
        }
        ExecOp::Join { join_type, .. } => {
            if *join_type != JoinType::Inner {
                return Err(
                    "arrow vm: outer/cross/lateral join requires host runtime support".to_string(),
                );
            }
            if operator.inputs.len() != 2 {
                return Err("arrow vm: join requires two inputs".to_string());
            }
            let left = eval_operator_arrow(
                plan,
                fragment,
                operator.inputs[0].operator,
                runtime,
                cache,
                max_batches,
            )?;
            let right = eval_operator_arrow(
                plan,
                fragment,
                operator.inputs[1].operator,
                runtime,
                cache,
                max_batches,
            )?;
            runtime.join(operator, left, right)?
        }
        ExecOp::Aggregate { .. } => {
            let input = single_input_arrow(plan, fragment, operator, runtime, cache, max_batches)?;
            runtime.aggregate(operator, input)?
        }
        ExecOp::RecursiveCte { .. } => {
            return Err("arrow vm: recursive cte is not implemented".to_string());
        }
        ExecOp::DistinctOn { .. } => {
            return Err("arrow vm: distinct on is not implemented".to_string());
        }
        ExecOp::Sort => {
            let input = single_input_arrow(plan, fragment, operator, runtime, cache, max_batches)?;
            let keys = operator
                .properties
                .as_ref()
                .map(|properties| properties.ordering.clone())
                .unwrap_or_default();
            if input.is_empty() {
                Vec::new()
            } else {
                vec![crate::arrow_chunk::ArrowChunk::sort_stream(&input, &keys)?]
            }
        }
        ExecOp::Window => {
            let input = single_input_arrow(plan, fragment, operator, runtime, cache, max_batches)?;
            if input.is_empty() || input.iter().all(crate::arrow_chunk::ArrowChunk::is_empty) {
                Vec::new()
            } else {
                // Ranking runs on typed Arrow arrays when the payload is a
                // window spec this path understands; otherwise the runtime hook
                // (or its failure) decides.
                match crate::arrow_chunk::ArrowChunk::concat(&input)?.window(operator)
                {
                    Some(Ok(chunk)) => vec![chunk],
                    _ => runtime.window(operator, input)?,
                }
            }
        }
        ExecOp::Exchange(crate::exec_plan::ExchangeKind::Hash) => {
            let mut inputs = Vec::new();
            for input in &operator.inputs {
                inputs.extend(eval_operator_arrow(
                    plan,
                    fragment,
                    input.operator,
                    runtime,
                    cache,
                    max_batches,
                )?);
            }
            arrow_hash_exchange(operator, &inputs)?
        }
        ExecOp::Exchange(_) => {
            let mut out = Vec::new();
            for input in &operator.inputs {
                let chunks = eval_operator_arrow(
                    plan,
                    fragment,
                    input.operator,
                    runtime,
                    cache,
                    max_batches,
                )?;
                out.extend(chunks);
            }
            out
        }
        other => {
            return Err(format!(
                "arrow vm: operator {:?} is not supported in the Arrow DAG VM",
                other
            ));
        }
    };
    cache.insert(operator_id, chunks.clone());
    Ok(chunks)
}

/// Columnar hash exchange: bucket each row by its key columns and emit one
/// chunk per non-empty bucket, using the `take` kernel to gather rows.
fn arrow_hash_exchange(
    operator: &Operator,
    inputs: &[crate::arrow_chunk::ArrowChunk],
) -> Result<Vec<crate::arrow_chunk::ArrowChunk>, VmError> {
    let buckets = operator.payload.first().copied().unwrap_or(0) as usize;
    let keys: Vec<usize> = operator
        .payload
        .iter()
        .skip(1)
        .map(|key| *key as usize)
        .collect();
    if buckets == 0 || keys.is_empty() {
        return Ok(inputs.to_vec());
    }
    let mut parts: Vec<Vec<crate::arrow_chunk::ArrowChunk>> = vec![Vec::new(); buckets];
    for chunk in inputs {
        let mut rows: Vec<Vec<u32>> = vec![Vec::new(); buckets];
        for row in 0..chunk.len() {
            let bucket = chunk.hash_keys(row, &keys)? as usize % buckets;
            rows[bucket].push(row as u32);
        }
        for (bucket, rows) in rows.into_iter().enumerate() {
            if !rows.is_empty() {
                parts[bucket].push(chunk.take_rows(&rows)?);
            }
        }
    }
    let mut out = Vec::new();
    for parts in parts {
        if parts.is_empty() {
            continue;
        }
        out.push(crate::arrow_chunk::ArrowChunk::concat(&parts)?);
    }
    Ok(out)
}

fn arrow_filter_chunk(
    plan: &ExecutionPlan,
    operator: &Operator,
    chunk: crate::arrow_chunk::ArrowChunk,
    runtime: &mut dyn ArrowRuntime,
) -> Result<crate::arrow_chunk::ArrowChunk, VmError> {
    match operator.scalars.first() {
        Some(scalar) => match plan.scalar_programs.get(*scalar as usize) {
            Some(program) => match chunk.filter_program(program) {
                Some(Ok(filtered)) => Ok(filtered),
                _ => runtime.filter(operator, chunk),
            },
            None => runtime.filter(operator, chunk),
        },
        None => runtime.filter(operator, chunk),
    }
}

fn single_input_arrow(
    plan: &ExecutionPlan,
    fragment: &Fragment,
    operator: &Operator,
    runtime: &mut dyn ArrowRuntime,
    cache: &mut BTreeMap<OperatorId, Vec<crate::arrow_chunk::ArrowChunk>>,
    max_batches: Option<usize>,
) -> Result<Vec<crate::arrow_chunk::ArrowChunk>, VmError> {
    if operator.inputs.len() != 1 {
        return Err(format!(
            "arrow vm: operator {:?} requires exactly one input",
            operator.id
        ));
    }
    eval_operator_arrow(
        plan,
        fragment,
        operator.inputs[0].operator,
        runtime,
        cache,
        max_batches,
    )
}

