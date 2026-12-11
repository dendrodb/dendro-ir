//! Bind-time row-level security injection.
//!
//! The catalog decides which policies apply to a table and command; the binder
//! turns the resolved set into a single PolicyFilter operator above the scan.
//! Permissive policies combine with OR, restrictive policies with AND, matching
//! PostgreSQL.  RLS that applies with no policy is default-deny, not exempt.

use crate::exec_plan::{ExecOp, ExecutionPlan, FragmentId, Operator, OperatorId, PortRef};
use crate::policy::{PolicyCatalog, PolicyCommand, PolicySession, PolicySpec};
use crate::scalar::ScalarProgram;

/// Result of a successful injection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RlsInjection {
    /// The filter operator that was inserted directly above the scan.
    pub operator: OperatorId,
    /// Index of the synthetic combined policy in the plan's policy table.
    pub policy: u32,
    /// Catalog policy ids folded into the filter.
    pub policy_ids: Vec<u32>,
    /// True when at least one folded policy must not be pushed below joins or
    /// exchanges.
    pub uses_barrier: bool,
    /// True when the filter is a constant FALSE (default deny).
    pub denied: bool,
}

/// Inject RLS for one scan.
///
/// Returns `Ok(None)` when row-level security is exempt for this session, so
/// the plan is left untouched.
pub fn inject(
    plan: &mut ExecutionPlan,
    fragment: FragmentId,
    scan: OperatorId,
    catalog: &PolicyCatalog,
    session: &PolicySession,
    table: &str,
    command: PolicyCommand,
) -> Result<Option<RlsInjection>, String> {
    let resolved = catalog.resolve_for(table, command, session)?;
    if resolved.is_empty() && catalog.decide(table, session) == crate::policy::RlsDecision::Exempt
    {
        return Ok(None);
    }

    let policy_ids = resolved.policy_ids();
    let uses_barrier = resolved
        .permissive
        .iter()
        .chain(resolved.restrictive.iter())
        .any(|policy| policy.uses_barrier);
    let catalog_version = resolved
        .permissive
        .iter()
        .chain(resolved.restrictive.iter())
        .map(|policy| policy.catalog_version.clone())
        .find(|version| !version.is_empty())
        .unwrap_or_default();

    let mut permissive = Vec::new();
    for policy in &resolved.permissive {
        let scalar = policy.predicate_scalar(command).ok_or_else(|| {
            format!(
                "rls: permissive policy {} on {table} has no compiled predicate",
                policy.policy_id
            )
        })?;
        permissive.push(scalar);
    }
    let mut restrictive = Vec::new();
    for policy in &resolved.restrictive {
        let scalar = policy.predicate_scalar(command).ok_or_else(|| {
            format!(
                "rls: restrictive policy {} on {table} has no compiled predicate",
                policy.policy_id
            )
        })?;
        restrictive.push(scalar);
    }

    let denied = permissive.is_empty();
    let predicate = combine(plan, &permissive, &restrictive)?;
    let scalar = plan.add_scalar_program(predicate);

    let combined = PolicySpec {
        permissive: false,
        uses_barrier,
        ..PolicySpec::new(0, table, command)
            .with_catalog_version(catalog_version)
            .with_using(scalar)
            .with_members(policy_ids.clone())
    };
    let policy = plan.add_policy(combined);

    let operator = insert_filter(plan, fragment, scan, scalar, policy, uses_barrier)?;
    Ok(Some(RlsInjection {
        operator,
        policy,
        policy_ids,
        uses_barrier,
        denied,
    }))
}

/// OR the permissive predicates, then AND the restrictive ones on top.
fn combine(
    plan: &ExecutionPlan,
    permissive: &[u32],
    restrictive: &[u32],
) -> Result<ScalarProgram, String> {
    let lookup = |index: u32| {
        plan.scalar_programs
            .get(index as usize)
            .ok_or_else(|| format!("rls: missing scalar program {index}"))
    };
    let mut permits: Vec<&ScalarProgram> = Vec::new();
    for index in permissive {
        permits.push(lookup(*index)?);
    }
    let permit = if permits.is_empty() {
        ScalarProgram::constant(false)
    } else {
        ScalarProgram::disjunction(&permits)
    };
    if restrictive.is_empty() {
        return Ok(permit);
    }
    let mut parts: Vec<&ScalarProgram> = vec![&permit];
    for index in restrictive {
        parts.push(lookup(*index)?);
    }
    Ok(ScalarProgram::conjunction(&parts))
}

/// Insert the filter directly above `scan` and rewire every consumer.
fn insert_filter(
    plan: &mut ExecutionPlan,
    fragment: FragmentId,
    scan: OperatorId,
    scalar: u32,
    policy: u32,
    uses_barrier: bool,
) -> Result<OperatorId, String> {
    let anchor = scan.0 as usize;
    let fragment_index = fragment.0 as usize;
    let target = plan
        .fragments
        .get(fragment_index)
        .ok_or_else(|| format!("rls: missing fragment {fragment:?}"))?;
    let source = target
        .operators
        .get(anchor)
        .ok_or_else(|| format!("rls: missing operator {scan:?} in {fragment:?}"))?;
    if !matches!(source.op, ExecOp::Source(_)) {
        return Err(format!("rls: operator {scan:?} is not a scan"));
    }
    let properties = source.properties.clone();

    let filter_id = OperatorId(scan.0 + 1);
    let shifted = |id: OperatorId| {
        if id.0 > scan.0 {
            OperatorId(id.0 + 1)
        } else {
            id
        }
    };
    let mut operators: Vec<Operator> = Vec::with_capacity(target.operators.len() + 1);
    for operator in &target.operators {
        let mut next = operator.clone();
        next.id = shifted(next.id);
        next.inputs = next
            .inputs
            .iter()
            .map(|port| PortRef::new(shifted(port.operator), port.port))
            .collect();
        next.outputs = next
            .outputs
            .iter()
            .map(|port| PortRef::new(shifted(port.operator), port.port))
            .collect();
        operators.push(next);
    }
    for operator in &mut operators {
        for port in &mut operator.inputs {
            if port.operator == scan {
                port.operator = filter_id;
            }
        }
    }

    let mut filter = Operator::new(filter_id, ExecOp::PolicyFilter(policy))
        .with_inputs(vec![PortRef::new(scan, 0)])
        .with_outputs(vec![PortRef::new(filter_id, 0)])
        .with_scalars(vec![scalar])
        .with_payload(vec![policy, u32::from(uses_barrier)]);
    if let Some(properties) = properties {
        filter = filter.with_properties(properties);
    }
    operators.insert(anchor + 1, filter);

    for (index, operator) in operators.iter_mut().enumerate() {
        operator.id = OperatorId(index as u32);
    }
    let fragment_mut = plan.fragment_mut(fragment);
    fragment_mut.operators = operators;
    let sinks: Vec<OperatorId> = fragment_mut.sinks.iter().map(|id| shifted(*id)).collect();
    fragment_mut.sinks = sinks;
    for exchange in &mut fragment_mut.exchanges {
        exchange.source = if exchange.source == scan {
            filter_id
        } else {
            shifted(exchange.source)
        };
        exchange.target = shifted(exchange.target);
    }
    plan.validate()?;
    Ok(filter_id)
}

/// Leakproof barrier enforcement.
///
/// A policy marked `uses_barrier` must stay directly above its scan: moving it
/// below a join or an exchange would let a leakproof function observe rows the
/// policy already excluded.  This rejects plans where that happened.
pub fn check_barriers(plan: &ExecutionPlan) -> Result<(), String> {
    for fragment in &plan.fragments {
        for operator in &fragment.operators {
            if !matches!(operator.op, ExecOp::PolicyFilter(_)) {
                continue;
            }
            let barrier = operator.payload.get(1).copied().unwrap_or(0) == 1;
            if !barrier {
                continue;
            }
            for input in &operator.inputs {
                let source = fragment.operator(input.operator);
                if matches!(source.op, ExecOp::Join { .. } | ExecOp::Exchange(_)) {
                    return Err(format!(
                        "rls: barrier filter {:?} sits above {:?}; it must stay above the scan",
                        operator.id, source.op
                    ));
                }
            }
        }
    }
    Ok(())
}
