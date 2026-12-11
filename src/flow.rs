//! Flow-level scheduling and execution.
//!
//! A fragment plan says which fragment produces data and which consumes it; a
//! flow says *how* it moves (router + stream) and, when a schedule is known,
//! which nodes are on each end.  `FlowRunner` then executes fragments in
//! dependency order and moves chunks along those flows.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::arrow_chunk::ArrowChunk;
use crate::exec_plan::{ExchangeKind, ExecutionPlan, FragmentId, OperatorId};
use crate::scalar::Value;
use crate::schedule::{NodeId, Schedule};
use crate::vm::Chunk;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlowRouter {
    /// Everything goes to one consumer.
    Single,
    /// Rows are partitioned by the given columns.
    Hash(Vec<u32>),
    /// Every consumer gets every row.
    Mirror,
    /// Rows keep whatever placement they already had.
    PassThrough,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowStream {
    /// Order between rows is preserved.
    Ordered,
    /// Rows may interleave across senders.
    Unordered,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowSpec {
    pub id: u32,
    pub exchange: ExchangeKind,
    pub source_fragment: FragmentId,
    pub source_operator: OperatorId,
    pub target_fragment: FragmentId,
    pub target_operator: OperatorId,
    pub router: FlowRouter,
    pub stream: FlowStream,
    /// Nodes on each end, when a schedule was supplied.
    pub source_node: Option<NodeId>,
    pub target_node: Option<NodeId>,
}

impl FlowSpec {
    pub fn is_remote(&self) -> bool {
        match (self.source_node, self.target_node) {
            (Some(source), Some(target)) => source != target,
            _ => self.source_fragment != self.target_fragment,
        }
    }
}

/// Turn every declared exchange into a flow, without node placement.
pub fn plan_flows(plan: &ExecutionPlan) -> Result<Vec<FlowSpec>, String> {
    plan_flows_with_schedule(plan, None)
}

/// Same, but resolve each end to a node when a schedule is available.
pub fn plan_flows_with_schedule(
    plan: &ExecutionPlan,
    schedule: Option<&Schedule>,
) -> Result<Vec<FlowSpec>, String> {
    plan.validate()?;
    let mut flows = Vec::new();
    for fragment in &plan.fragments {
        for exchange in &fragment.exchanges {
            let (router, stream) = match exchange.kind {
                ExchangeKind::Broadcast => (FlowRouter::Mirror, FlowStream::Unordered),
                ExchangeKind::Hash => (
                    FlowRouter::Hash(exchange.partition_keys.clone()),
                    FlowStream::Unordered,
                ),
                ExchangeKind::Gather => (FlowRouter::Single, FlowStream::Ordered),
                ExchangeKind::Passthrough => (FlowRouter::PassThrough, FlowStream::Ordered),
            };
            let source_node = schedule.and_then(|s| s.node(exchange.source_fragment));
            let target_node = schedule.and_then(|s| s.node(exchange.target_fragment));
            flows.push(FlowSpec {
                id: flows.len() as u32,
                exchange: exchange.kind,
                source_fragment: exchange.source_fragment,
                source_operator: exchange.source,
                target_fragment: exchange.target_fragment,
                target_operator: exchange.target,
                router,
                stream,
                source_node,
                target_node,
            });
        }
    }
    Ok(flows)
}

/// Identifies one in-flight flow payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FlowKey {
    pub source_fragment: FragmentId,
    pub source_operator: OperatorId,
    pub target_fragment: FragmentId,
    pub target_operator: OperatorId,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlowCheckpoint {
    /// Runs completed by this runner.
    pub epoch: u64,
    /// Chunks currently queued for downstream fragments.
    pub pending: usize,
    /// Fragments whose outputs were produced.
    pub completed: Vec<FragmentId>,
}

/// Executes fragments in dependency order and moves chunks along flows.
#[derive(Default)]
pub struct FlowRunner {
    queues: BTreeMap<FlowKey, VecDeque<Vec<ArrowChunk>>>,
    epoch: u64,
    completed: BTreeSet<FragmentId>,
    retry: Option<crate::fault::RetryPolicy>,
    quota: Option<crate::security::TenantAdmission>,
    memory_bytes: u64,
}

impl FlowRunner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Retry a failed fragment execution using the shared fault contract.
    pub fn with_retry(mut self, policy: crate::fault::RetryPolicy) -> Self {
        self.retry = Some(policy);
        self
    }

    /// Enforce a tenant quota for every run: one concurrency slot plus the
    /// given memory estimate, released when the run returns.
    pub fn with_quota(
        mut self,
        admission: crate::security::TenantAdmission,
        memory_bytes: u64,
    ) -> Self {
        self.quota = Some(admission);
        self.memory_bytes = memory_bytes;
        self
    }

    pub fn quota_usage(&self) -> Option<crate::security::QuotaUsage> {
        self.quota.as_ref().map(|admission| admission.usage())
    }

    fn admit(&self) -> Result<Option<crate::security::QuotaGuard>, String> {
        match &self.quota {
            Some(admission) => admission
                .admit(self.memory_bytes)
                .map(Some)
                .map_err(|error| format!("flow: tenant quota rejected the run: {error:?}")),
            None => Ok(None),
        }
    }

    fn attempts(&self) -> u32 {
        self.retry.map_or(1, |policy| policy.max_attempts)
    }

    /// Resume after an interruption: fragments already completed are skipped.
    pub fn resume(&mut self, checkpoint: &FlowCheckpoint) {
        self.epoch = checkpoint.epoch;
        self.completed = checkpoint.completed.iter().copied().collect();
    }

    /// Checkpoint of a finished (or interrupted) run: epoch, pending queues and
    /// the fragments that already produced output.
    pub fn checkpoint(&self) -> FlowCheckpoint {
        FlowCheckpoint {
            epoch: self.epoch,
            pending: self.pending(),
            completed: self.completed.iter().copied().collect(),
        }
    }

    pub fn pending(&self) -> usize {
        self.queues.values().map(VecDeque::len).sum()
    }

    /// Run every fragment once, in dependency order.
    ///
    /// `execute` receives the fragment id and the chunks routed to it, and
    /// returns that fragment output.  Outputs are then routed along the
    /// fragment exchange flows (Hash splits rows by key, Mirror copies).
    pub fn run<F>(
        &mut self,
        plan: &ExecutionPlan,
        schedule: Option<&Schedule>,
        mut execute: F,
    ) -> Result<BTreeMap<FragmentId, Vec<ArrowChunk>>, String>
    where
        F: FnMut(FragmentId, Vec<ArrowChunk>) -> Result<Vec<ArrowChunk>, String>,
    {
        let _admission = self.admit()?;
        let flows = plan_flows_with_schedule(plan, schedule)?;
        let order = fragment_order(plan, &flows)?;
        let mut outputs: BTreeMap<FragmentId, Vec<ArrowChunk>> = BTreeMap::new();

        for fragment in order {
            if self.completed.contains(&fragment) {
                continue;
            }
            let inputs = self.take_inputs(fragment);
            let mut output = Vec::new();
            let mut last_error = None;
            for _ in 0..self.attempts() {
                match execute(fragment, inputs.clone()) {
                    Ok(chunks) => {
                        output = chunks;
                        last_error = None;
                        break;
                    }
                    Err(error) => last_error = Some(error),
                }
            }
            if let Some(error) = last_error {
                return Err(error);
            }
            let outgoing: Vec<&FlowSpec> = flows
                .iter()
                .filter(|flow| flow.source_fragment == fragment)
                .collect();
            if !outgoing.is_empty() {
                self.route(&output, &outgoing)?;
            }
            outputs.insert(fragment, output);
            self.completed.insert(fragment);
            self.epoch += 1;
        }
        Ok(outputs)
    }

    /// Run every fragment in dependency order, executing each fragment's
    /// `degree` replicas (from the schedule) concurrently over row morsels.
    ///
    /// Morsels are contiguous row ranges, so concatenating replica outputs in
    /// morsel order is byte-for-byte identical to the sequential `run` result.
    /// The host provides the actual worker pool; this reference implementation
    /// uses scoped OS threads.
    pub fn run_parallel<F>(
        &mut self,
        plan: &ExecutionPlan,
        schedule: Option<&Schedule>,
        execute: F,
    ) -> Result<BTreeMap<FragmentId, Vec<ArrowChunk>>, String>
    where
        F: Fn(FragmentId, Vec<ArrowChunk>) -> Result<Vec<ArrowChunk>, String> + Sync,
    {
        let _admission = self.admit()?;
        let flows = plan_flows_with_schedule(plan, schedule)?;
        let order = fragment_order(plan, &flows)?;
        let mut outputs: BTreeMap<FragmentId, Vec<ArrowChunk>> = BTreeMap::new();

        for fragment in order {
            if self.completed.contains(&fragment) {
                continue;
            }
            let inputs = self.take_inputs(fragment);
            let degree = schedule
                .and_then(|schedule| schedule.degree(fragment))
                .unwrap_or(1) as usize;
            let morsels = split_morsels(&inputs, degree)?;
            let attempts = self.attempts();
            let results = std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(morsels.len());
                for morsel in &morsels {
                    let execute = &execute;
                    let morsel = morsel.clone();
                    handles.push(scope.spawn(move || {
                        let mut last = None;
                        for _ in 0..attempts {
                            match execute(fragment, morsel.clone()) {
                                Ok(chunks) => return Ok(chunks),
                                Err(error) => last = Some(error),
                            }
                        }
                        Err(last.unwrap_or_else(|| "flow: fragment failed".to_string()))
                    }));
                }
                let mut results = Vec::with_capacity(handles.len());
                for handle in handles {
                    results.push(
                        handle
                            .join()
                            .map_err(|_| "flow: fragment worker panicked".to_string())?,
                    );
                }
                Ok::<_, String>(results)
            })?;
            let mut output = Vec::new();
            for result in results {
                output.extend(result?);
            }
            let outgoing: Vec<&FlowSpec> = flows
                .iter()
                .filter(|flow| flow.source_fragment == fragment)
                .collect();
            if !outgoing.is_empty() {
                self.route(&output, &outgoing)?;
            }
            outputs.insert(fragment, output);
            self.completed.insert(fragment);
            self.epoch += 1;
        }
        Ok(outputs)
    }

    fn take_inputs(&mut self, fragment: FragmentId) -> Vec<ArrowChunk> {
        let keys: Vec<FlowKey> = self
            .queues
            .keys()
            .filter(|key| key.target_fragment == fragment)
            .copied()
            .collect();
        let mut inputs = Vec::new();
        for key in keys {
            if let Some(queue) = self.queues.get_mut(&key) {
                if let Some(chunks) = queue.pop_front() {
                    inputs.extend(chunks);
                }
            }
        }
        inputs
    }

    fn route(&mut self, chunks: &[ArrowChunk], outgoing: &[&FlowSpec]) -> Result<(), String> {
        let router = outgoing[0].router.clone();
        let buckets = match router {
            FlowRouter::Hash(keys) => split_by_hash(chunks, &keys, outgoing.len())?,
            FlowRouter::Mirror => vec![chunks.to_vec(); outgoing.len()],
            FlowRouter::Single | FlowRouter::PassThrough => {
                let mut buckets = vec![Vec::new(); outgoing.len()];
                buckets[0] = chunks.to_vec();
                buckets
            }
        };
        for (flow, bucket) in outgoing.iter().zip(buckets) {
            let key = FlowKey {
                source_fragment: flow.source_fragment,
                source_operator: flow.source_operator,
                target_fragment: flow.target_fragment,
                target_operator: flow.target_operator,
            };
            self.queues.entry(key).or_default().push_back(bucket);
        }
        Ok(())
    }
}

fn value_hash(value: &Value) -> u64 {
    match value {
        Value::Null => 0,
        Value::Bool(value) => u64::from(*value),
        Value::Int(value) => *value as u64,
        Value::Float(value) => value.to_bits(),
        Value::Text(value) | Value::Json(value) => {
            let mut hash = 0u64;
            for byte in value.bytes() {
                hash = hash.wrapping_mul(31).wrapping_add(u64::from(byte));
            }
            hash
        }
        Value::Array(values) => {
            let mut hash = 0u64;
            for value in values {
                hash = hash.wrapping_mul(31).wrapping_add(value_hash(value));
            }
            hash
        }
    }
}

/// Split rows across `buckets` by hashing the key columns.
fn split_by_hash(
    chunks: &[ArrowChunk],
    keys: &[u32],
    buckets: usize,
) -> Result<Vec<Vec<ArrowChunk>>, String> {
    if buckets == 0 {
        return Ok(Vec::new());
    }
    let mut rows: Vec<Vec<Vec<Value>>> = vec![Vec::new(); buckets];
    let mut width = 0usize;
    for chunk in chunks {
        let values = chunk.to_value_chunk()?;
        width = width.max(values.column_count());
        for index in 0..values.len() {
            let row = values
                .row(index)
                .ok_or_else(|| "flow: row out of range".to_string())?;
            let mut hash = 0u64;
            for key in keys {
                hash = hash
                    .wrapping_mul(31)
                    .wrapping_add(value_hash(row.get(*key as usize).unwrap_or(&Value::Null)));
            }
            rows[(hash as usize) % buckets].push(row);
        }
    }

    let mut out = Vec::with_capacity(buckets);
    for bucket in rows {
        if bucket.is_empty() {
            out.push(Vec::new());
            continue;
        }
        let mut columns: Vec<Vec<Value>> = vec![Vec::with_capacity(bucket.len()); width];
        for row in bucket {
            for (index, column) in columns.iter_mut().enumerate() {
                column.push(row.get(index).cloned().unwrap_or(Value::Null));
            }
        }
        out.push(vec![ArrowChunk::from_value_chunk(&Chunk::new(columns)?)?]);
    }
    Ok(out)
}

fn fragment_order(plan: &ExecutionPlan, flows: &[FlowSpec]) -> Result<Vec<FragmentId>, String> {
    let mut dependencies: BTreeMap<FragmentId, Vec<FragmentId>> = BTreeMap::new();
    let mut total = 0usize;
    for fragment in &plan.fragments {
        dependencies.entry(fragment.id).or_default();
        total += 1;
    }
    for flow in flows {
        dependencies
            .entry(flow.target_fragment)
            .or_default()
            .push(flow.source_fragment);
    }
    let mut order = Vec::with_capacity(total);
    let mut ready: Vec<FragmentId> = dependencies
        .iter()
        .filter(|(_, deps)| deps.is_empty())
        .map(|(id, _)| *id)
        .collect();
    while let Some(fragment) = ready.pop() {
        order.push(fragment);
        let mut newly_ready = Vec::new();
        for (id, deps) in dependencies.iter_mut() {
            if deps.contains(&fragment) {
                deps.retain(|dep| *dep != fragment);
                if deps.is_empty() && !order.contains(id) {
                    newly_ready.push(*id);
                }
            }
        }
        ready.extend(newly_ready);
    }
    if order.len() != total {
        return Err("flow: exchange graph has a cycle".to_string());
    }
    Ok(order)
}

/// Split chunks into contiguous row morsels for one fragment's replicas.
/// Empty input still yields one empty morsel so a source runs exactly once.
fn split_morsels(chunks: &[ArrowChunk], degree: usize) -> Result<Vec<Vec<ArrowChunk>>, String> {
    if chunks.is_empty() {
        return Ok(vec![Vec::new()]);
    }
    let total: usize = chunks.iter().map(ArrowChunk::len).sum();
    let degree = degree.max(1);
    if degree == 1 || total == 0 {
        return Ok(vec![chunks.to_vec()]);
    }
    let per = total.div_ceil(degree);
    let mut morsels = Vec::with_capacity(degree);
    let mut current = Vec::new();
    let mut current_rows = 0usize;
    for chunk in chunks {
        let mut offset = 0usize;
        while offset < chunk.len() {
            let take = (per - current_rows).min(chunk.len() - offset);
            current.push(chunk.slice(offset, take)?);
            offset += take;
            current_rows += take;
            if current_rows == per {
                morsels.push(std::mem::take(&mut current));
                current_rows = 0;
            }
        }
    }
    if !current.is_empty() {
        morsels.push(current);
    }
    if morsels.is_empty() {
        morsels.push(Vec::new());
    }
    Ok(morsels)
}

