//! Lowering: `std` logical IR (SSA module) to an `ExecutionPlan`.
//!
//! This is the bridge between the dialect layer (`src/model.rs` +
//! `tools/tblgen/std.td`) and the physical layer (`src/exec_plan.rs`).  It is
//! strict on purpose: anything it does not understand returns `Unsupported`
//! with a hint, never silently dropped.

use std::collections::BTreeMap;

use crate::exec_plan::{
    SetOpKind,
    AggregateKind, AggregateMode, DmlKind, ExecOp, ExecutionPlan, Fragment, FragmentId,
    JoinKind, JoinType, Operator, OperatorId, PortRef, SinkKind, SourceKind,
};
use crate::memo::{PhysicalProperties, SortKey};
use crate::model::{
    Attr, ColId, ColumnType, Module, Operation, RelType, Type, ValueDef, ValueId,
};
use crate::exec_plan::DmlSpec;
use crate::payload::ScanSpec;
use crate::scalar::{ArithOp, CompareOp, ScalarProgram, ScalarStep, Value};

#[derive(Clone, Debug, Default)]
pub struct LowerOptions {
    /// Catalog ids for table names referenced by scans.
    pub table_ids: BTreeMap<String, u32>,
    /// ColId -> ordinal, supplied by the binder.
    pub columns: BTreeMap<u32, u32>,
    /// ColId -> scalar type, used to build output schemas.
    pub column_types: BTreeMap<u32, Type>,
    /// Table id -> ordered ColIds, used to build scan schemas.
    pub table_columns: BTreeMap<u32, Vec<u32>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LowerError {
    NoFunction,
    MultiBlock { blocks: usize },
    MissingOperand { op: String, index: usize },
    UnknownValue(ValueId),
    BadAttr { op: String, attr: String },
    UnknownTable { op: String, table: String },
    UnknownColumn { op: String, column: u32 },
    Unsupported { op: String, hint: String },
    Invalid(String),
}

impl std::fmt::Display for LowerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LowerError::NoFunction => write!(f, "lower: module has no function"),
            LowerError::MultiBlock { blocks } => {
                write!(f, "lower: function body has {blocks} blocks; only one is supported")
            }
            LowerError::MissingOperand { op, index } => {
                write!(f, "lower: `{op}` is missing operand {index}")
            }
            LowerError::UnknownValue(id) => write!(f, "lower: value {id:?} has no producer"),
            LowerError::BadAttr { op, attr } => write!(f, "lower: `{op}` has an invalid `{attr}`"),
            LowerError::UnknownTable { op, table } => {
                write!(f, "lower: `{op}` references unknown table `{table}`")
            }
            LowerError::UnknownColumn { op, column } => {
                write!(f, "lower: `{op}` references unmapped column {column}")
            }
            LowerError::Unsupported { op, hint } => {
                write!(f, "lower: `{op}` is not supported yet ({hint})")
            }
            LowerError::Invalid(message) => write!(f, "lower: {message}"),
        }
    }
}

impl std::error::Error for LowerError {}

/// Lower the module's first function into a single-fragment plan.
pub fn lower(module: &Module, options: &LowerOptions) -> Result<ExecutionPlan, LowerError> {
    let mut lowerer = Lowerer {
        module,
        options,
        fragment: Fragment::new(FragmentId(0)),
        programs: Vec::new(),
        ports: BTreeMap::new(),
        root: None,
    };
    lowerer.run()?;

    let root = lowerer
        .root
        .ok_or_else(|| LowerError::Invalid("function has no std.return/std.yield".to_string()))?;
    lowerer.fragment.sinks.push(root);

    let mut plan = ExecutionPlan::new(FragmentId(0));
    plan.scalar_programs = lowerer.programs;
    plan.add_fragment(lowerer.fragment);
    plan.validate().map_err(LowerError::Invalid)?;
    Ok(plan)
}

struct Lowerer<'a> {
    module: &'a Module,
    options: &'a LowerOptions,
    fragment: Fragment,
    programs: Vec<ScalarProgram>,
    ports: BTreeMap<ValueId, PortRef>,
    root: Option<OperatorId>,
}

impl Lowerer<'_> {
    fn run(&mut self) -> Result<(), LowerError> {
        let function = self.module.functions.first().ok_or(LowerError::NoFunction)?;
        let region = self
            .module
            .regions
            .get(function.body.0 as usize)
            .ok_or_else(|| LowerError::Invalid("function body region is missing".to_string()))?;

        let mut order = Vec::new();
        for block_id in &region.blocks {
            let block = self
                .module
                .blocks
                .get(block_id.0 as usize)
                .ok_or_else(|| LowerError::Invalid("block is missing".to_string()))?;
            order.extend(block.ops.iter().copied());
            if let Some(terminator) = block.terminator {
                if !order.contains(&terminator) {
                    order.push(terminator);
                }
            }
        }
        self.lower_ops(&order, true)?;
        Ok(())
    }

    /// Lower a list of ops in order.  When `allow_root` is false the trailing
    /// `std.return` yields its operand instead of creating a sink (used when
    /// inlining a CTE body).
    fn lower_ops(&mut self, ops: &[crate::model::OpId], allow_root: bool) -> Result<Option<ValueId>, LowerError> {
        let mut yielded = None;
        for op_id in ops {
            let op = self
                .module
                .ops
                .get(op_id.0 as usize)
                .ok_or_else(|| LowerError::Invalid(format!("op {op_id:?} is missing")))?;
            if matches!(op.name.as_str(), "std.return" | "std.yield") {
                let value = self.operand_value(op, 0)?;
                yielded = Some(value);
                if allow_root {
                    let input = self
                        .ports
                        .get(&value)
                        .copied()
                        .ok_or(LowerError::UnknownValue(value))?;
                    if matches!(self.fragment.operator(input.operator).op, ExecOp::Dml(_)) {
                        self.root = Some(input.operator);
                    } else {
                        let id =
                            self.add(ExecOp::Sink(SinkKind::Result), vec![input], Vec::new());
                        self.root = Some(id);
                    }
                }
                continue;
            }
            self.lower_op(op)?;
        }
        Ok(yielded)
    }


    fn lower_op(&mut self, op: &Operation) -> Result<(), LowerError> {
        match op.name.as_str() {
            "std.values" => {
                let id = self.add(ExecOp::Source(SourceKind::Values), Vec::new(), Vec::new());
                // The frontend supplies `types` (comma separated); the IR never
                // guesses a type from a literal row.
                if let Some(Attr::Str(spec)) = op.attrs.get("types") {
                    let columns = spec
                        .split(',')
                        .filter(|part| !part.trim().is_empty())
                        .enumerate()
                        .map(|(index, token)| ColumnType {
                            id: None,
                            name: format!("c{index}"),
                            ty: type_from_token(token.trim()),
                            nullable: true,
                        })
                        .collect::<Vec<_>>();
                    self.fragment.operator_mut(id).output = Some(RelType::new(columns));
                }
                self.bind(op, id);
            }
            "std.scan" => {
                let spec = self.scan_spec(op)?;
                // A snapshot read must use the history path: the plan never
                // silently falls back to "current" (spec: AsOfOnlyHistory).
                let source = if spec.as_of.is_some() {
                    SourceKind::HistoryScan
                } else {
                    SourceKind::CurrentPoint
                };
                let id = OperatorId(self.fragment.operators.len() as u32);
                let mut operator = Operator::new(id, ExecOp::Source(source))
                    .with_payload(spec.encode());
                if let Some(columns) = self.options.table_columns.get(&spec.table) {
                    let schema = columns
                        .iter()
                        .map(|column| ColumnType {
                            id: Some(ColId(*column)),
                            name: String::new(),
                            ty: self
                                .options
                                .column_types
                                .get(column)
                                .cloned()
                                .unwrap_or(Type::Other("unknown".to_string())),
                            nullable: true,
                        })
                        .collect::<Vec<_>>();
                    operator = operator.with_output(RelType::new(schema));
                }
                operator.outputs = vec![PortRef::new(id, 0)];
                self.fragment.operators.push(operator);
                self.bind(op, id);
            }
            "std.filter" => {
                let input = self.operand(op, 0)?;
                let predicate = self.operand_value(op, 1)?;
                let program = self.program_id(self.compile(predicate)?);
                let id = self.add(ExecOp::Filter, vec![input], vec![program]);
                self.inherit_output(id, input);
                self.bind(op, id);
            }
            "std.project" => {
                let input = self.operand(op, 0)?;
                let mut scalars = Vec::new();
                for index in 1..op.operands.len() {
                    let program = self.compile(op.operands[index])?;
                    scalars.push(self.program_id(program));
                }
                let id = self.add(ExecOp::Project, vec![input], scalars);
                self.project_output(id, op)?;
                self.bind(op, id);
            }
            "std.join" => {
                let left = self.operand(op, 0)?;
                let right = self.operand(op, 1)?;
                let join_type = self.join_type(op)?;
                let mut payload = Vec::new();
                if join_type != JoinType::Cross {
                    let on = self.operand_value(op, 2)?;
                    for (left_column, right_column) in self.join_pairs_multi(on)? {
                        payload.push(left_column);
                        payload.push(right_column);
                    }
                }
                let id = self.add(
                    ExecOp::Join {
                        kind: self.join_algorithm(op)?,
                        join_type,
                    },
                    vec![left, right],
                    Vec::new(),
                );
                self.fragment.operator_mut(id).payload = payload;
                self.combine_outputs(id, left, right);
                self.bind(op, id);
            }
            "std.sort" => {
                let input = self.operand(op, 0)?;
                let ascending = self.attr_bool_list(op, "asc");
                let nulls_first = self.attr_bool_list(op, "nulls_first");
                let mut ordering = Vec::new();
                for (index, key) in op.operands.iter().skip(1).enumerate() {
                    let column = self.field_ordinal(*key, &op.name)?;
                    let descending = !ascending.get(index).copied().unwrap_or(true);
                    ordering.push(SortKey {
                        column,
                        descending,
                        nulls_first: nulls_first.get(index).copied().unwrap_or(descending),
                    });
                }
                let id = self.add(ExecOp::Sort, vec![input], Vec::new());
                self.inherit_output(id, input);
                self.fragment.operator_mut(id).properties =
                    Some(PhysicalProperties::ordered(ordering));
                self.bind(op, id);
            }
            "std.limit" => {
                let input = self.operand(op, 0)?;
                let limit = match op.attrs.get("limit") {
                    Some(Attr::Int(value)) if *value >= 0 => *value as u32,
                    _ => {
                        return Err(LowerError::BadAttr {
                            op: op.name.clone(),
                            attr: "limit".to_string(),
                        });
                    }
                };
                let offset = match op.attrs.get("offset") {
                    Some(Attr::Int(value)) if *value >= 0 => *value as u32,
                    _ => 0,
                };
                let id = self.add(ExecOp::Limit, vec![input], Vec::new());
                self.fragment.operator_mut(id).payload = vec![limit, offset];
                self.inherit_output(id, input);
                self.bind(op, id);
            }
            "std.window" => self.lower_window(op)?,
            "std.subquery_scan" => {
                // A subquery scan only renames/aliases its input; inline it.
                let input = self.operand(op, 0)?;
                for (index, value) in op.results.iter().enumerate() {
                    self.ports.insert(
                        *value,
                        PortRef::new(input.operator, input.port + index as u16),
                    );
                }
            }
            "std.cte" => {
                let region_id = *op.regions.first().ok_or_else(|| LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "regions".to_string(),
                })?;
                let region = self
                    .module
                    .regions
                    .get(region_id.0 as usize)
                    .ok_or_else(|| LowerError::Invalid("cte body region is missing".to_string()))?;
                let mut ops = Vec::new();
                for block_id in &region.blocks {
                    let block = self
                        .module
                        .blocks
                        .get(block_id.0 as usize)
                        .ok_or_else(|| LowerError::Invalid("cte block is missing".to_string()))?;
                    ops.extend(block.ops.iter().copied());
                    if let Some(terminator) = block.terminator {
                        if !ops.contains(&terminator) {
                            ops.push(terminator);
                        }
                    }
                }
                let value = self.lower_ops(&ops, false)?.ok_or_else(|| {
                    LowerError::Invalid("cte body does not yield a value".to_string())
                })?;
                let port = self
                    .ports
                    .get(&value)
                    .copied()
                    .ok_or(LowerError::UnknownValue(value))?;
                for (index, result) in op.results.iter().enumerate() {
                    self.ports.insert(
                        *result,
                        PortRef::new(port.operator, port.port + index as u16),
                    );
                }
            }
            "std.recursive_cte" => {
                let base = self.operand(op, 0)?;
                let region_id = *op.regions.first().ok_or_else(|| LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "regions".to_string(),
                })?;
                let region = self
                    .module
                    .regions
                    .get(region_id.0 as usize)
                    .ok_or_else(|| {
                        LowerError::Invalid("recursive cte step region is missing".to_string())
                    })?;
                if region.blocks.len() != 1 {
                    return Err(LowerError::Invalid(
                        "recursive cte step must have exactly one block".to_string(),
                    ));
                }
                let block = self
                    .module
                    .blocks
                    .get(region.blocks[0].0 as usize)
                    .ok_or_else(|| {
                        LowerError::Invalid("recursive cte step block is missing".to_string())
                    })?;
                if block.args.len() != 1 {
                    return Err(LowerError::Invalid(
                        "recursive cte step must take one working-table argument".to_string(),
                    ));
                }

                let arg = block.args[0];
                let input = self.add(ExecOp::Source(SourceKind::RecursiveInput), Vec::new(), Vec::new());
                if let Some(value) = self.module.values.get(arg.0 as usize) {
                    if let Type::Rel(rel) = &value.ty {
                        self.fragment.operator_mut(input).output = Some(rel.clone());
                    }
                }
                self.ports.insert(arg, PortRef::new(input, 0));

                let mut ops = block.ops.clone();
                if let Some(terminator) = block.terminator {
                    if !ops.contains(&terminator) {
                        ops.push(terminator);
                    }
                }
                let yielded = self.lower_ops(&ops, false)?.ok_or_else(|| {
                    LowerError::Invalid("recursive cte step does not yield a value".to_string())
                })?;
                let step = self
                    .ports
                    .get(&yielded)
                    .copied()
                    .ok_or(LowerError::UnknownValue(yielded))?;

                let max_iterations = match op.attrs.get("max_iterations") {
                    None => 1000u32,
                    Some(Attr::Int(value)) if *value > 0 => *value as u32,
                    Some(_) => {
                        return Err(LowerError::BadAttr {
                            op: op.name.clone(),
                            attr: "max_iterations".to_string(),
                        })
                    }
                };
                let id = self.add(
                    ExecOp::RecursiveCte { max_iterations },
                    vec![base, step],
                    Vec::new(),
                );
                if let Some(output) = self.fragment.operator(base.operator).output.clone() {
                    self.fragment.operator_mut(id).output = Some(output);
                }
                self.bind(op, id);
            }
            "std.aggregate" => self.lower_aggregate(op)?,
            "std.grouping_sets" => self.lower_grouping_sets(op)?,
            "std.semi_join" => {
                let input = self.operand(op, 0)?;
                let sub = self.operand(op, 1)?;
                let key = self.operand_value(op, 2)?;
                let pairs = self.join_pairs_multi(key)?;
                let anti = matches!(op.attrs.get("anti"), Some(Attr::Bool(true)));
                let mut payload = vec![0, u32::from(anti)];
                for (left, right) in pairs {
                    payload.push(left);
                    payload.push(right);
                }
                let id = self.add(
                    ExecOp::SemiJoin {
                        kind: self.join_algorithm(op)?,
                        anti,
                    },
                    vec![input, sub],
                    Vec::new(),
                );
                self.fragment.operator_mut(id).payload = payload;
                self.inherit_output(id, input);
                self.bind(op, id);
            }
            "std.setop" => {
                let left = self.operand(op, 0)?;
                let right = self.operand(op, 1)?;
                let kind = match op.attrs.get("kind") {
                    Some(Attr::Str(value)) => match value.to_ascii_lowercase().as_str() {
                        "union" => SetOpKind::Union,
                        "except" => SetOpKind::Except,
                        "intersect" => SetOpKind::Intersect,
                        _ => {
                            return Err(LowerError::BadAttr {
                                op: op.name.clone(),
                                attr: "kind".to_string(),
                            });
                        }
                    },
                    _ => {
                        return Err(LowerError::BadAttr {
                            op: op.name.clone(),
                            attr: "kind".to_string(),
                        });
                    }
                };
                let all = matches!(op.attrs.get("all"), Some(Attr::Bool(true)));
                let id = self.add(ExecOp::SetOp { kind, all }, vec![left, right], Vec::new());
                self.inherit_output(id, left);
                self.bind(op, id);
            }
            "std.distinct" => {
                let input = self.operand(op, 0)?;
                let id = self.add(ExecOp::Distinct, vec![input], Vec::new());
                self.inherit_output(id, input);
                self.bind(op, id);
            }
            "std.distinct_on" => {
                let input = self.operand(op, 0)?;
                let mut keys = Vec::new();
                for key in op.operands.iter().skip(1) {
                    keys.push(self.field_ordinal(*key, &op.name)?);
                }
                let id = self.add(ExecOp::DistinctOn { keys }, vec![input], Vec::new());
                self.inherit_output(id, input);
                self.bind(op, id);
            }
            "std.returning" => {
                let input = self.operand(op, 0)?;
                if op.operands.len() == 1 {
                    for (index, value) in op.results.iter().enumerate() {
                        self.ports.insert(
                            *value,
                            PortRef::new(input.operator, input.port + index as u16),
                        );
                    }
                } else {
                    let mut scalars = Vec::new();
                    for value in op.operands.iter().skip(1) {
                        let program = self.compile(*value)?;
                        scalars.push(self.program_id(program));
                    }
                    let id = self.add(ExecOp::Project, vec![input], scalars);
                    self.project_output(id, op)?;
                    self.bind(op, id);
                }
            }
            "std.lateral_join" => {
                let left = self.operand(op, 0)?;
                let right = self.operand(op, 1)?;
                let id = self.add(
                    ExecOp::Join {
                        kind: JoinKind::Hash,
                        join_type: JoinType::Lateral,
                    },
                    vec![left, right],
                    Vec::new(),
                );
                self.combine_outputs(id, left, right);
                self.bind(op, id);
            }
            "std.scalar_subquery" => {
                if !op.operands.is_empty() {
                    return Err(LowerError::Unsupported {
                        op: op.name.clone(),
                        hint: "correlated scalar subqueries are not modeled".to_string(),
                    });
                }
                let region_id = *op.regions.first().ok_or_else(|| LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "regions".to_string(),
                })?;
                let region = self
                    .module
                    .regions
                    .get(region_id.0 as usize)
                    .ok_or_else(|| {
                        LowerError::Invalid("scalar subquery region is missing".to_string())
                    })?;
                let mut ops = Vec::new();
                for block_id in &region.blocks {
                    let block = self
                        .module
                        .blocks
                        .get(block_id.0 as usize)
                        .ok_or_else(|| {
                            LowerError::Invalid("scalar subquery block is missing".to_string())
                        })?;
                    ops.extend(block.ops.iter().copied());
                    if let Some(terminator) = block.terminator {
                        if !ops.contains(&terminator) {
                            ops.push(terminator);
                        }
                    }
                }
                let value = self.lower_ops(&ops, false)?.ok_or_else(|| {
                    LowerError::Invalid("scalar subquery does not yield a value".to_string())
                })?;
                let port = self
                    .ports
                    .get(&value)
                    .copied()
                    .ok_or(LowerError::UnknownValue(value))?;
                let id = self.add(ExecOp::Limit, vec![port], Vec::new());
                self.fragment.operator_mut(id).payload = vec![1, 0];
                self.inherit_output(id, port);
                self.bind(op, id);
            }
            "std.insert" | "std.update" | "std.delete" | "std.upsert" => {
                self.lower_dml(op)?;
            }
            // Expression ops produce no operator; they are compiled when a
            // relational operator references them.
            "std.table" | "std.field" | "std.literal" | "std.bool_literal" | "std.compare" | "std.logic"
            | "std.arith" | "std.not" | "std.between" | "std.in_list" | "std.like"
            | "std.case" | "std.function" | "std.json_get" | "std.array_index"
            | "std.array_literal" => {}
            "std.return" | "std.yield" => {
                let input = self.operand(op, 0)?;
                // A DML token is already the plan's sink: do not wrap it in a
                // second Result sink.
                if matches!(self.fragment.operator(input.operator).op, ExecOp::Dml(_)) {
                    self.root = Some(input.operator);
                } else {
                    let id = self.add(ExecOp::Sink(SinkKind::Result), vec![input], Vec::new());
                    self.root = Some(id);
                }
            }
            other => {
                return Err(LowerError::Unsupported {
                    op: other.to_string(),
                    hint: "covered: scan/values/filter/project/join/semi_join/setop/distinct/\
                           distinct_on/aggregate/grouping_sets/sort/window/limit/cte/\
                           recursive_cte/returning/dml/scalar_subquery/lateral_join"
                        .to_string(),
                });
            }
        }
        Ok(())
    }

    /// Lower INSERT/UPDATE/DELETE/MERGE/UPSERT to `ExecOp::Dml`.
    ///
    /// Insert/Update/Delete take the table as operand 0; Merge/Upsert use a
    /// `table` attribute because their first operand is the input relation.
    fn lower_dml(&mut self, op: &Operation) -> Result<(), LowerError> {
        let kind = match op.name.as_str() {
            "std.insert" => DmlKind::Insert,
            "std.update" => DmlKind::Update,
            "std.delete" => DmlKind::Delete,
            _ => DmlKind::Upsert,
        };
        let (table_value, input_index, predicate_index) = match kind {
            DmlKind::Insert => (op.operands.first().copied(), Some(1), None),
            DmlKind::Update => (op.operands.first().copied(), Some(1), Some(2)),
            DmlKind::Delete => (op.operands.first().copied(), None, Some(1)),
            DmlKind::Merge | DmlKind::Upsert => (
                op.operands.first().copied(),
                Some(0),
                None,
            ),
            DmlKind::Returning => (None, None, None),
        };
        let table = match op.attrs.get("table") {
            Some(Attr::Str(name)) => name.clone(),
            _ => {
                let value = table_value.ok_or_else(|| LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "table".to_string(),
                })?;
                let defining = self.defining_op(value)?;
                self.string_attr(defining, "name")?.to_string()
            }
        };
        let table_id = self
            .options
            .table_ids
            .get(&table)
            .copied()
            .ok_or(LowerError::UnknownTable {
                op: op.name.clone(),
                table: table.clone(),
            })?;
        let mut inputs = Vec::new();
        if let Some(index) = input_index {
            if let Ok(port) = self.operand(op, index) {
                inputs.push(port);
            }
        }
        let mut scalars = Vec::new();
        if let Some(index) = predicate_index {
            let predicate = self.operand_value(op, index)?;
            scalars.push(self.program_id(self.compile(predicate)?));
        }
        let id = self.add(ExecOp::Dml(kind), inputs, scalars);
        self.fragment.operator_mut(id).payload = DmlSpec::new(table_id).encode();
        self.bind(op, id);
        Ok(())
    }

    fn lower_aggregate(&mut self, op: &Operation) -> Result<(), LowerError> {
        let input = self.operand(op, 0)?;
        let keys_len = match op.attrs.get("keys_len") {
            Some(Attr::Int(value)) if *value >= 0 => *value as usize,
            None => 0,
            Some(_) => {
                return Err(LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "keys_len".to_string(),
                });
            }
        };
        let expr_count = op.operands.len().saturating_sub(1);
        if keys_len > expr_count {
            return Err(LowerError::BadAttr {
                op: op.name.clone(),
                attr: "keys_len".to_string(),
            });
        }
        let mut scalars = Vec::new();
        for index in 0..expr_count {
            let program = self.compile(op.operands[index + 1])?;
            scalars.push(self.program_id(program));
        }
        let aggregates = parse_aggregates(op)?;
        let mut payload = vec![keys_len as u32];
        payload.extend(scalars.iter().take(keys_len).copied());
        payload.push(aggregates.len() as u32);
        for (function, argument) in &aggregates {
            let argument = match argument {
                Some(index) if *index < scalars.len() => scalars[*index],
                Some(index) => {
                    return Err(LowerError::BadAttr {
                        op: op.name.clone(),
                        attr: format!("aggs argument {index} out of range"),
                    });
                }
                None => u32::MAX,
            };
            payload.push(*function);
            payload.push(argument);
        }
        let id = self.add(
            ExecOp::Aggregate {
                kind: AggregateKind::Hash,
                mode: AggregateMode::Complete,
            },
            vec![input],
            scalars,
        );
        self.fragment.operator_mut(id).payload = payload;
        let mut columns = Vec::new();
        for index in 0..keys_len {
            columns.push(self.column_for(op.operands[index + 1]));
        }
        for (position, (function, argument)) in aggregates.iter().enumerate() {
            let ty = match *function {
                0 => Type::I64,
                4 => Type::Other("float".to_string()),
                _ => argument
                    .and_then(|index| op.operands.get(index + 1).copied())
                    .and_then(|value| self.value_type(value).cloned())
                    .unwrap_or(Type::Other("unknown".to_string())),
            };
            columns.push(ColumnType {
                id: None,
                name: format!("agg{position}"),
                ty,
                nullable: true,
            });
        }
        self.fragment.operator_mut(id).output = Some(RelType::new(columns));
        self.bind(op, id);
        Ok(())
    }

    fn lower_grouping_sets(&mut self, op: &Operation) -> Result<(), LowerError> {
        let input = self.operand(op, 0)?;
        let keys_len = match op.attrs.get("keys_len") {
            Some(Attr::Int(value)) if *value >= 0 => *value as usize,
            None => 0,
            Some(_) => {
                return Err(LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "keys_len".to_string(),
                })
            }
        };
        let expr_count = op.operands.len().saturating_sub(1);
        if keys_len > expr_count {
            return Err(LowerError::BadAttr {
                op: op.name.clone(),
                attr: "keys_len".to_string(),
            });
        }
        let mut scalars = Vec::new();
        for index in 0..expr_count {
            let program = self.compile(op.operands[index + 1])?;
            scalars.push(self.program_id(program));
        }
        let aggregates = parse_aggregates(op)?;
        let sets = grouping_sets(op, keys_len)?;

        let mut columns = Vec::new();
        for index in 0..keys_len {
            columns.push(self.column_for(op.operands[index + 1]));
        }
        for (position, (function, argument)) in aggregates.iter().enumerate() {
            let ty = match *function {
                0 => Type::I64,
                4 => Type::Other("float".to_string()),
                _ => argument
                    .and_then(|index| op.operands.get(index + 1).copied())
                    .and_then(|value| self.value_type(value).cloned())
                    .unwrap_or(Type::Other("unknown".to_string())),
            };
            columns.push(ColumnType {
                id: None,
                name: format!("agg{position}"),
                ty,
                nullable: true,
            });
        }

        let mut current: Option<OperatorId> = None;
        for set in sets {
            let mut payload = vec![set.len() as u32];
            for index in &set {
                payload.push(scalars[*index]);
            }
            payload.push(aggregates.len() as u32);
            for (function, argument) in &aggregates {
                let argument = match argument {
                    Some(index) if *index < scalars.len() => scalars[*index],
                    Some(_) => {
                        return Err(LowerError::BadAttr {
                            op: op.name.clone(),
                            attr: "aggs argument out of range".to_string(),
                        })
                    }
                    None => u32::MAX,
                };
                payload.push(*function);
                payload.push(argument);
            }
            let aggregate = self.add(
                ExecOp::Aggregate {
                    kind: AggregateKind::Hash,
                    mode: AggregateMode::Complete,
                },
                vec![input],
                scalars.clone(),
            );
            self.fragment.operator_mut(aggregate).payload = payload;

            let mut programs = Vec::new();
            for index in 0..keys_len {
                let ty = columns[index].ty.clone();
                let program = match set.iter().position(|key| *key == index) {
                    Some(position) => ScalarProgram::new(vec![
                        ScalarStep::Column(position as u32),
                        ScalarStep::Return,
                    ]),
                    None => ScalarProgram::new(vec![
                        ScalarStep::Const(Value::Null),
                        ScalarStep::Return,
                    ]),
                }
                .with_result_type(ty);
                programs.push(self.program_id(program));
            }
            for index in 0..aggregates.len() {
                let ty = columns[keys_len + index].ty.clone();
                let program = ScalarProgram::new(vec![
                    ScalarStep::Column((set.len() + index) as u32),
                    ScalarStep::Return,
                ])
                .with_result_type(ty);
                programs.push(self.program_id(program));
            }
            let projected = self.add(ExecOp::Project, vec![PortRef::new(aggregate, 0)], programs);
            self.fragment.operator_mut(projected).output = Some(RelType::new(columns.clone()));

            current = Some(match current {
                None => projected,
                Some(left) => {
                    let union = self.add(ExecOp::SetOp {
                        kind: SetOpKind::Union,
                        all: true,
                    }, vec![PortRef::new(left, 0), PortRef::new(projected, 0)], Vec::new());
                    self.fragment.operator_mut(union).output = Some(RelType::new(columns.clone()));
                    union
                }
            });
        }

        let output = current.ok_or_else(|| LowerError::BadAttr {
            op: op.name.clone(),
            attr: "sets".to_string(),
        })?;
        self.bind(op, output);
        Ok(())
    }

    fn column_for(&self, value: ValueId) -> ColumnType {
        let defining = self.defining_op(value).ok();
        let column = defining.and_then(Operation::column_id);
        let name = defining
            .and_then(|operation| match operation.attrs.get("name") {
                Some(Attr::Str(name)) => Some(name.clone()),
                _ => None,
            })
            .unwrap_or_default();
        ColumnType {
            id: column,
            name,
            ty: self
                .value_type(value)
                .cloned()
                .unwrap_or(Type::Other("unknown".to_string())),
            nullable: true,
        }
    }

    fn add(&mut self, op: ExecOp, inputs: Vec<PortRef>, scalars: Vec<u32>) -> OperatorId {
        let id = OperatorId(self.fragment.operators.len() as u32);
        let mut operator = Operator::new(id, op)
            .with_inputs(inputs)
            .with_scalars(scalars);
        operator.outputs = vec![PortRef::new(id, 0)];
        self.fragment.operators.push(operator);
        id
    }

    fn inherit_output(&mut self, id: OperatorId, input: PortRef) {
        if let Some(output) = self.fragment.operator(input.operator).output.clone() {
            self.fragment.operator_mut(id).output = Some(output);
        }
    }

    fn combine_outputs(&mut self, id: OperatorId, left: PortRef, right: PortRef) {
        let left_output = self.fragment.operator(left.operator).output.clone();
        let right_output = self.fragment.operator(right.operator).output.clone();
        if let (Some(mut left), Some(right)) = (left_output, right_output) {
            left.columns.extend(right.columns);
            self.fragment.operator_mut(id).output = Some(left);
        }
    }

    fn project_output(&mut self, id: OperatorId, op: &Operation) -> Result<(), LowerError> {
        let mut columns = Vec::new();
        for value in op.operands.iter().skip(1) {
            let ty = self
                .value_type(*value)
                .cloned()
                .unwrap_or(Type::Other("unknown".to_string()));
            let defining = self.defining_op(*value).ok();
            let column = defining.and_then(Operation::column_id);
            let name = defining
                .and_then(|operation| match operation.attrs.get("name") {
                    Some(Attr::Str(name)) => Some(name.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            columns.push(ColumnType {
                id: column,
                name,
                ty,
                nullable: true,
            });
        }
        self.fragment.operator_mut(id).output = Some(RelType::new(columns));
        Ok(())
    }

    fn bind(&mut self, op: &Operation, operator: OperatorId) {
        for (index, value) in op.results.iter().enumerate() {
            self.ports
                .insert(*value, PortRef::new(operator, index as u16));
        }
    }

    fn operand(&self, op: &Operation, index: usize) -> Result<PortRef, LowerError> {
        let value = self.operand_value(op, index)?;
        self.ports
            .get(&value)
            .copied()
            .ok_or(LowerError::UnknownValue(value))
    }

    fn operand_value(&self, op: &Operation, index: usize) -> Result<ValueId, LowerError> {
        op.operands.get(index).copied().ok_or_else(|| {
            LowerError::MissingOperand {
                op: op.name.clone(),
                index,
            }
        })
    }

    fn program_id(&mut self, program: ScalarProgram) -> u32 {
        let id = self.programs.len() as u32;
        self.programs.push(program);
        id
    }

    fn defining_op(&self, value: ValueId) -> Result<&Operation, LowerError> {
        let value = self
            .module
            .values
            .get(value.0 as usize)
            .ok_or(LowerError::UnknownValue(value))?;
        match value.def {
            ValueDef::Op { op, .. } => self
                .module
                .ops
                .get(op.0 as usize)
                .ok_or_else(|| LowerError::Invalid(format!("op {op:?} is missing"))),
            ValueDef::BlockArg { .. } => Err(LowerError::Unsupported {
                op: "function argument".to_string(),
                hint: "block-argument expressions are not lowered".to_string(),
            }),
        }
    }

    fn compile(&self, value: ValueId) -> Result<ScalarProgram, LowerError> {
        let mut steps = self.expr_steps(value)?;
        steps.push(ScalarStep::Return);
        let ty = self
            .value_type(value)
            .cloned()
            .unwrap_or(crate::model::Type::Other("unknown".to_string()));
        Ok(ScalarProgram::new(steps).with_result_type(ty))
    }

    fn expr_steps(&self, value: ValueId) -> Result<Vec<ScalarStep>, LowerError> {
        let op = self.defining_op(value)?;
        match op.name.as_str() {
            "std.field" => {
                let column = self.field_ordinal(value, &op.name)?;
                Ok(vec![ScalarStep::Column(column)])
            }
            "std.literal" => Ok(vec![ScalarStep::Const(self.literal(op)?)]),
            "std.bool_literal" => match op.attrs.get("value") {
                Some(Attr::Bool(value)) => Ok(vec![ScalarStep::Const(Value::Bool(*value))]),
                _ => Err(LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "value".to_string(),
                }),
            },
            "std.compare" => {
                let mut steps = self.expr_steps(self.operand_value(op, 0)?)?;
                steps.extend(self.expr_steps(self.operand_value(op, 1)?)?);
                steps.push(ScalarStep::Compare(self.compare(op)?));
                Ok(steps)
            }
            "std.logic" => {
                let mut steps = self.expr_steps(self.operand_value(op, 0)?)?;
                steps.extend(self.expr_steps(self.operand_value(op, 1)?)?);
                let keyword = self.string_attr(op, "op")?.to_ascii_uppercase();
                steps.push(match keyword.as_str() {
                    "AND" => ScalarStep::And,
                    "OR" => ScalarStep::Or,
                    other => {
                        return Err(LowerError::BadAttr {
                            op: op.name.clone(),
                            attr: format!("op={other}"),
                        });
                    }
                });
                Ok(steps)
            }
            "std.arith" => {
                let mut steps = self.expr_steps(self.operand_value(op, 0)?)?;
                steps.extend(self.expr_steps(self.operand_value(op, 1)?)?);
                steps.push(ScalarStep::Arith(self.arith(op)?));
                Ok(steps)
            }
            "std.function" => {
                let name = self.string_attr(op, "name")?.to_string();
                let mut steps = Vec::new();
                for operand in &op.operands {
                    steps.extend(self.expr_steps(*operand)?);
                }
                steps.push(ScalarStep::Call {
                    name,
                    argc: op.operands.len() as u16,
                });
                Ok(steps)
            }
            "std.json_get" | "std.array_index" => {
                let mut steps = Vec::new();
                for operand in &op.operands {
                    steps.extend(self.expr_steps(*operand)?);
                }
                steps.push(ScalarStep::Call {
                    name: if op.name == "std.json_get" {
                        "json_get".to_string()
                    } else {
                        "array_index".to_string()
                    },
                    argc: 2,
                });
                Ok(steps)
            }
            "std.array_literal" => {
                let mut steps = Vec::new();
                for operand in &op.operands {
                    steps.extend(self.expr_steps(*operand)?);
                }
                steps.push(ScalarStep::Call {
                    name: "array".to_string(),
                    argc: op.operands.len() as u16,
                });
                Ok(steps)
            }
            "std.between" => {
                let input = self.operand_value(op, 0)?;
                let low = self.operand_value(op, 1)?;
                let high = self.operand_value(op, 2)?;
                let negated = matches!(op.attrs.get("negated"), Some(Attr::Bool(true)));
                let mut steps = self.expr_steps(input)?;
                steps.extend(self.expr_steps(low)?);
                steps.push(ScalarStep::Compare(CompareOp::Ge));
                steps.extend(self.expr_steps(input)?);
                steps.extend(self.expr_steps(high)?);
                steps.push(ScalarStep::Compare(CompareOp::Le));
                steps.push(ScalarStep::And);
                if negated {
                    steps.push(ScalarStep::Not);
                }
                Ok(steps)
            }
            "std.in_list" => {
                let input = self.operand_value(op, 0)?;
                let negated = matches!(op.attrs.get("negated"), Some(Attr::Bool(true)));
                if op.operands.len() < 2 {
                    return Err(LowerError::BadAttr {
                        op: op.name.clone(),
                        attr: "list".to_string(),
                    });
                }
                let mut steps = Vec::new();
                for (index, item) in op.operands.iter().skip(1).enumerate() {
                    steps.extend(self.expr_steps(input)?);
                    steps.extend(self.expr_steps(*item)?);
                    steps.push(ScalarStep::Compare(CompareOp::Eq));
                    if index > 0 {
                        steps.push(ScalarStep::Or);
                    }
                }
                if negated {
                    steps.push(ScalarStep::Not);
                }
                Ok(steps)
            }
            "std.like" => {
                let input = self.operand_value(op, 0)?;
                let pattern = self.operand_value(op, 1)?;
                let negated = matches!(op.attrs.get("negated"), Some(Attr::Bool(true)));
                let escape = match op.attrs.get("escape") {
                    Some(Attr::Str(text)) => text.trim_matches('\'').chars().next(),
                    _ => None,
                };
                let mut steps = self.expr_steps(input)?;
                steps.extend(self.expr_steps(pattern)?);
                steps.push(ScalarStep::Like { negated, escape });
                Ok(steps)
            }
            "std.case" => {
                let has_else = matches!(op.attrs.get("has_else"), Some(Attr::Bool(true)));
                let exprs: Vec<ValueId> = op.operands.clone();
                if exprs.is_empty() {
                    return Err(LowerError::BadAttr {
                        op: op.name.clone(),
                        attr: "operands".to_string(),
                    });
                }
                let pairs = if has_else {
                    (exprs.len() - 1) / 2
                } else {
                    exprs.len() / 2
                };
                if exprs.len() != pairs * 2 + usize::from(has_else) {
                    return Err(LowerError::BadAttr {
                        op: op.name.clone(),
                        attr: "operands".to_string(),
                    });
                }
                let mut steps = if has_else {
                    self.expr_steps(*exprs.last().expect("else exists"))?
                } else {
                    vec![ScalarStep::Const(Value::Null)]
                };
                for index in (0..pairs).rev() {
                    let condition = exprs[index * 2];
                    let value = exprs[index * 2 + 1];
                    let mut next = self.expr_steps(condition)?;
                    next.extend(self.expr_steps(value)?);
                    next.extend(steps);
                    next.push(ScalarStep::Select);
                    steps = next;
                }
                Ok(steps)
            }
            "std.not" => {
                let mut steps = self.expr_steps(self.operand_value(op, 0)?)?;
                steps.push(ScalarStep::Not);
                Ok(steps)
            }
            "std.cast" => {
                let input = self.operand_value(op, 0)?;
                let mut steps = self.expr_steps(input)?;
                let source = self.value_type(input);
                let target = match op.attrs.get("data_type") {
                    Some(Attr::Str(value)) => value.to_ascii_lowercase(),
                    _ => {
                        return Err(LowerError::BadAttr {
                            op: op.name.clone(),
                            attr: "data_type".to_string(),
                        });
                    }
                };
                let kind = match (source, target.as_str()) {
                    (Some(crate::model::Type::I64), "double" | "float" | "real") => {
                        crate::scalar::CastKind::IntToFloat
                    }
                    (Some(crate::model::Type::Other(name)), "bigint" | "int" | "integer")
                        if name.eq_ignore_ascii_case("float") =>
                    {
                        crate::scalar::CastKind::FloatToInt
                    }
                    (Some(crate::model::Type::I64), "varchar" | "text" | "string") => {
                        crate::scalar::CastKind::IntToText
                    }
                    (Some(crate::model::Type::Text), "bigint" | "int" | "integer") => {
                        crate::scalar::CastKind::TextToInt
                    }
                    _ => {
                        return Err(LowerError::Unsupported {
                            op: op.name.clone(),
                            hint: "cast supports int<->float, int->text, text->int".to_string(),
                        });
                    }
                };
                steps.push(ScalarStep::Cast(kind));
                Ok(steps)
            }
            other => Err(LowerError::Unsupported {
                op: other.to_string(),
                hint: "expression lowering covers field/literal/compare/logic/arith/not"
                    .to_string(),
            }),
        }
    }

    fn value_type(&self, value: ValueId) -> Option<&crate::model::Type> {
        self.module
            .values
            .get(value.0 as usize)
            .map(|value| &value.ty)
    }


    fn join_pairs_multi(&self, value: ValueId) -> Result<Vec<(u32, u32)>, LowerError> {
        let op = self.defining_op(value)?;
        if op.name == "std.logic" {
            let keyword = self.string_attr(op, "op")?.to_ascii_uppercase();
            if keyword != "AND" {
                return Err(LowerError::Unsupported {
                    op: op.name.clone(),
                    hint: "join conditions must be equality joined with AND".to_string(),
                });
            }
            let mut pairs = self.join_pairs_multi(self.operand_value(op, 0)?)?;
            pairs.extend(self.join_pairs_multi(self.operand_value(op, 1)?)?);
            return Ok(pairs);
        }
        self.join_pairs(value)
    }

    fn lower_window(&mut self, op: &Operation) -> Result<(), LowerError> {
        let input = self.operand(op, 0)?;
        let exprs: Vec<ValueId> = op.operands.iter().skip(1).copied().collect();
        let partition = parse_indices(op, "partition")?;
        let order = parse_order(op)?;
        let function = match op.attrs.get("func") {
            Some(Attr::Str(value)) => match value.to_ascii_lowercase().as_str() {
                "row_number" => crate::window::FN_ROW_NUMBER,
                "rank" => crate::window::FN_RANK,
                "dense_rank" => crate::window::FN_DENSE_RANK,
                "ntile" => crate::window::FN_NTILE,
                "lag" => crate::window::FN_LAG,
                "lead" => crate::window::FN_LEAD,
                "count" => crate::window::FN_COUNT,
                "sum" => crate::window::FN_SUM,
                "avg" => crate::window::FN_AVG,
                "min" => crate::window::FN_MIN,
                "max" => crate::window::FN_MAX,
                _ => {
                    return Err(LowerError::BadAttr {
                        op: op.name.clone(),
                        attr: "func".to_string(),
                    });
                }
            },
            _ => {
                return Err(LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "func".to_string(),
                });
            }
        };
        let mut payload = vec![partition.len() as u32];
        for index in partition {
            let value = *exprs.get(index).ok_or_else(|| LowerError::BadAttr {
                op: op.name.clone(),
                attr: format!("partition index {index} out of range"),
            })?;
            payload.push(self.field_ordinal(value, &op.name)?);
        }
        let ordered = !order.is_empty();
        let order_len = order.len();
        payload.push(order.len() as u32);
        for (index, ascending) in order {
            let value = *exprs.get(index).ok_or_else(|| LowerError::BadAttr {
                op: op.name.clone(),
                attr: format!("order index {index} out of range"),
            })?;
            payload.push(self.field_ordinal(value, &op.name)?);
            payload.push(u32::from(ascending));
        }
        payload.push(function);
        // Frame tail: mode, start bound, end bound, argument column, offset.
        let mode = match op.attrs.get("frame") {
            Some(Attr::Str(value)) => match value.to_ascii_lowercase().as_str() {
                "rows" => 1,
                "range" => 2,
                "groups" => 3,
                _ => {
                    return Err(LowerError::BadAttr {
                        op: op.name.clone(),
                        attr: "frame".to_string(),
                    });
                }
            },
            None => 2,
            _ => {
                return Err(LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "frame".to_string(),
                });
            }
        };
        let default_end = if ordered {
            (4, 0.0)
        } else {
            (2, 0.0)
        };
        let (start_kind, start_n) = parse_bound(op, "frame_start", (0, 0.0))?;
        let (end_kind, end_n) = parse_bound(op, "frame_end", default_end)?;
        if start_kind == 4 || end_kind == 0 || (start_kind > 4) || (end_kind > 4) {
            return Err(LowerError::BadAttr {
                op: op.name.clone(),
                attr: "frame".to_string(),
            });
        }
        // PostgreSQL: RANGE offsets need exactly one ORDER BY column to add the
        // offset to.
        let numeric_range =
            mode == 2 && (matches!(start_kind, 1 | 3) || matches!(end_kind, 1 | 3));
        if numeric_range && order_len != 1 {
            return Err(LowerError::Unsupported {
                op: op.name.clone(),
                hint: "RANGE with offset PRECEDING/FOLLOWING requires exactly one ORDER BY column"
                    .to_string(),
            });
        }
        crate::window::validate_bounds(start_kind, start_n, end_kind, end_n).map_err(|_| {
            LowerError::BadAttr {
                op: op.name.clone(),
                attr: "frame".to_string(),
            }
        })?;
        let arg = match op.attrs.get("arg") {
            Some(Attr::Int(index)) => {
                let index = *index;
                if index < 0 || index as usize >= exprs.len() {
                    return Err(LowerError::BadAttr {
                        op: op.name.clone(),
                        attr: "arg".to_string(),
                    });
                }
                Some(index as u32)
            }
            None => None,
            _ => {
                return Err(LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "arg".to_string(),
                });
            }
        };
        let requires_arg = matches!(
            function,
            crate::window::FN_LAG
                | crate::window::FN_LEAD
                | crate::window::FN_SUM
                | crate::window::FN_AVG
                | crate::window::FN_MIN
                | crate::window::FN_MAX
        );
        if requires_arg && arg.is_none() {
            return Err(LowerError::BadAttr {
                op: op.name.clone(),
                attr: "arg".to_string(),
            });
        }
        let offset = match op.attrs.get("offset") {
            Some(Attr::Int(value)) if *value >= 0 => *value as u32,
            Some(Attr::Int(_)) | Some(_) => {
                return Err(LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "offset".to_string(),
                });
            }
            None => 1,
        };
        if function == crate::window::FN_NTILE && offset == 0 {
            return Err(LowerError::BadAttr {
                op: op.name.clone(),
                attr: "offset".to_string(),
            });
        }
        let exclude = match op.attrs.get("exclude") {
            None => 0,
            Some(Attr::Str(value)) => match value.trim().to_ascii_lowercase().replace(' ', "_").as_str() {
                "no_others" | "" => 0,
                "current_row" => 1,
                "group" => 2,
                "ties" => 3,
                _ => {
                    return Err(LowerError::BadAttr {
                        op: op.name.clone(),
                        attr: "exclude".to_string(),
                    });
                }
            },
            Some(_) => {
                return Err(LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "exclude".to_string(),
                });
            }
        };
        // ROWS/GROUPS carry an integral count in the bound word; RANGE carries
        // the value in the two f64 words appended after the exclusion.
        let amount_word = |amount: f64| -> Result<u32, LowerError> {
            if numeric_range {
                return Ok(0);
            }
            if amount < 0.0 || amount.fract() != 0.0 || amount > f64::from(u32::MAX) {
                return Err(LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "frame".to_string(),
                });
            }
            Ok(amount as u32)
        };
        let start_word = amount_word(start_n)?;
        let end_word = amount_word(end_n)?;
        payload.extend([mode, start_kind, start_word, end_kind, end_word]);
        payload.push(arg.unwrap_or(crate::window::NO_ARG));
        payload.push(offset);
        payload.push(exclude);
        if numeric_range {
            let start_bits = if matches!(start_kind, 1 | 3) {
                crate::window::encode_range_amount(start_n)
            } else {
                [0, 0]
            };
            let end_bits = if matches!(end_kind, 1 | 3) {
                crate::window::encode_range_amount(end_n)
            } else {
                [0, 0]
            };
            payload.extend(start_bits);
            payload.extend(end_bits);
        }
        let id = self.add(ExecOp::Window, vec![input], Vec::new());
        self.fragment.operator_mut(id).payload = payload;
        if let Some(mut output) = self.fragment.operator(input.operator).output.clone() {
            output.columns.push(ColumnType {
                id: None,
                name: "window".to_string(),
                ty: Type::I64,
                nullable: false,
            });
            self.fragment.operator_mut(id).output = Some(output);
        }
        self.bind(op, id);
        Ok(())
    }

    fn field_ordinal(&self, value: ValueId, op: &str) -> Result<u32, LowerError> {
        let field = self.defining_op(value)?;
        let column = field.column_id().ok_or_else(|| LowerError::BadAttr {
            op: op.to_string(),
            attr: "col_id".to_string(),
        })?;
        self.options
            .columns
            .get(&column.0)
            .copied()
            .ok_or(LowerError::UnknownColumn {
                op: op.to_string(),
                column: column.0,
            })
    }

    fn literal(&self, op: &Operation) -> Result<Value, LowerError> {
        let kind = self.string_attr(op, "kind")?.to_ascii_lowercase();
        let raw = self.string_attr(op, "value")?;
        match kind.as_str() {
            "int" | "integer" => raw
                .parse::<i64>()
                .map(Value::Int)
                .map_err(|_| LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "value".to_string(),
                }),
            "float" => raw
                .parse::<f64>()
                .map(Value::Float)
                .map_err(|_| LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "value".to_string(),
                }),
            "json" => Ok(Value::Json(raw.to_string())),
            "bool" | "boolean" => match raw.to_ascii_lowercase().as_str() {
                "true" => Ok(Value::Bool(true)),
                "false" => Ok(Value::Bool(false)),
                _ => Err(LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "value".to_string(),
                }),
            },
            "null" => Ok(Value::Null),
            _ => Ok(Value::Text(raw.to_string())),
        }
    }

    fn compare(&self, op: &Operation) -> Result<CompareOp, LowerError> {
        let keyword = self.string_attr(op, "op")?.to_ascii_uppercase();
        match keyword.as_str() {
            "=" | "EQ" => Ok(CompareOp::Eq),
            "<>" | "!=" | "NE" => Ok(CompareOp::Ne),
            "<" | "LT" => Ok(CompareOp::Lt),
            "<=" | "LE" => Ok(CompareOp::Le),
            ">" | "GT" => Ok(CompareOp::Gt),
            ">=" | "GE" => Ok(CompareOp::Ge),
            _ => Err(LowerError::BadAttr {
                op: op.name.clone(),
                attr: format!("op={keyword}"),
            }),
        }
    }

    fn arith(&self, op: &Operation) -> Result<ArithOp, LowerError> {
        let keyword = self.string_attr(op, "op")?.to_ascii_uppercase();
        match keyword.as_str() {
            "+" | "ADD" => Ok(ArithOp::Add),
            "-" | "SUB" => Ok(ArithOp::Sub),
            "*" | "MUL" => Ok(ArithOp::Mul),
            "/" | "DIV" => Ok(ArithOp::Div),
            "%" | "MOD" => Ok(ArithOp::Mod),
            _ => Err(LowerError::BadAttr {
                op: op.name.clone(),
                attr: format!("op={keyword}"),
            }),
        }
    }

    fn join_pairs(&self, value: ValueId) -> Result<Vec<(u32, u32)>, LowerError> {
        let op = self.defining_op(value)?;
        if op.name != "std.compare" || self.compare(op)? != CompareOp::Eq {
            return Err(LowerError::Unsupported {
                op: op.name.clone(),
                hint: "join conditions must be equality between two fields".to_string(),
            });
        }
        let left_value = self.operand_value(op, 0)?;
        let right_value = self.operand_value(op, 1)?;
        if let (Some(left), Some(right)) = (
            self.value_type(left_value).and_then(crate::typesys::from_model),
            self.value_type(right_value).and_then(crate::typesys::from_model),
        ) {
            if !crate::typesys::comparable(&left, &right) {
                return Err(LowerError::Invalid(format!(
                    "join keys are not comparable: {left:?} vs {right:?}"
                )));
            }
        }
        let left = self.field_ordinal(left_value, &op.name)?;
        let right = self.field_ordinal(right_value, &op.name)?;
        Ok(vec![(left, right)])
    }

    fn scan_spec(&self, op: &Operation) -> Result<ScanSpec, LowerError> {
        let table = match op.attrs.get("table") {
            Some(Attr::Str(name)) => name.clone(),
            _ => match op.operands.first() {
                Some(value) => {
                    let table_op = self.defining_op(*value)?;
                    self.string_attr(table_op, "name")?.to_string()
                }
                None => {
                    return Err(LowerError::BadAttr {
                        op: op.name.clone(),
                        attr: "table".to_string(),
                    });
                }
            },
        };
        let table_id = self
            .options
            .table_ids
            .get(&table)
            .copied()
            .ok_or_else(|| LowerError::UnknownTable {
                op: op.name.clone(),
                table: table.clone(),
            })?;
        let mut spec = ScanSpec::new(table_id);
        if let Some(Attr::Str(value)) = op.attrs.get("as_of") {
            if let Ok(snapshot) = value.parse::<i64>() {
                spec = spec.with_snapshot(snapshot);
            }
        }
        Ok(spec)
    }

    fn string_attr<'a>(&self, op: &'a Operation, name: &str) -> Result<&'a str, LowerError> {
        match op.attrs.get(name) {
            Some(Attr::Str(value)) => Ok(value.as_str()),
            _ => Err(LowerError::BadAttr {
                op: op.name.clone(),
                attr: name.to_string(),
            }),
        }
    }

    fn join_algorithm(&self, op: &Operation) -> Result<JoinKind, LowerError> {
        match op.attrs.get("algorithm") {
            None => Ok(JoinKind::Hash),
            Some(Attr::Str(algorithm)) => match algorithm.to_ascii_lowercase().as_str() {
                "hash" => Ok(JoinKind::Hash),
                "merge" => Ok(JoinKind::Merge),
                "nested_loop" | "nested-loop" | "nestedloop" => Ok(JoinKind::NestedLoop),
                _ => Err(LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "algorithm".to_string(),
                }),
            },
            Some(_) => Err(LowerError::BadAttr {
                op: op.name.clone(),
                attr: "algorithm".to_string(),
            }),
        }
    }

    fn join_type(&self, op: &Operation) -> Result<JoinType, LowerError> {
        match op.attrs.get("kind") {
            None => Ok(JoinType::Inner),
            Some(Attr::Str(kind)) => match kind.to_ascii_lowercase().as_str() {
                "inner" | "inner_join" => Ok(JoinType::Inner),
                "left" | "left_outer" | "left_join" => Ok(JoinType::Left),
                "right" | "right_outer" | "right_join" => Ok(JoinType::Right),
                "full" | "full_outer" | "full_join" => Ok(JoinType::Full),
                "cross" | "cross_join" => Ok(JoinType::Cross),
                _ => Err(LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "kind".to_string(),
                }),
            },
            Some(_) => Err(LowerError::BadAttr {
                op: op.name.clone(),
                attr: "kind".to_string(),
            }),
        }
    }

    fn attr_bool_list(&self, op: &Operation, name: &str) -> Vec<bool> {
        match op.attrs.get(name) {
            Some(Attr::Str(value)) => value
                .split(',')
                .filter(|part| !part.trim().is_empty())
                .map(|part| part.trim() != "0" && !part.trim().eq_ignore_ascii_case("false"))
                .collect(),
            _ => Vec::new(),
        }
    }
}

fn type_from_token(token: &str) -> Type {
    match token.to_ascii_lowercase().as_str() {
        "i64" | "int" | "bigint" => Type::I64,
        "i32" | "integer" => Type::I32,
        "bool" | "boolean" => Type::Bool,
        "text" | "string" | "varchar" => Type::Text,
        "json" | "jsonb" => Type::Json,
        "float" | "f64" | "double" => Type::Other("float".to_string()),
        "decimal" | "numeric" => Type::Decimal {
            precision: None,
            scale: None,
        },
        other => Type::Other(other.to_string()),
    }
}

fn parse_indices(op: &Operation, name: &str) -> Result<Vec<usize>, LowerError> {
    let Some(Attr::Str(spec)) = op.attrs.get(name) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        out.push(part.parse::<usize>().map_err(|_| LowerError::BadAttr {
            op: op.name.clone(),
            attr: name.to_string(),
        })?);
    }
    Ok(out)
}

/// Frame bound attribute: `unbounded_preceding`, `preceding:N`,
/// `current_row`, `following:N`, `unbounded_following` (spaces and colons are
/// interchangeable, case-insensitive).  Returns `(kind, amount)`.
fn parse_bound(
    op: &Operation,
    name: &str,
    default: (u32, f64),
) -> Result<(u32, f64), LowerError> {
    let Some(attr) = op.attrs.get(name) else {
        return Ok(default);
    };
    let Attr::Str(spec) = attr else {
        return Err(LowerError::BadAttr {
            op: op.name.clone(),
            attr: name.to_string(),
        });
    };
    let text = spec.trim().to_ascii_lowercase().replace([' ', ':'], "_");
    let amount = |raw: &str| -> Option<f64> {
        raw.parse::<f64>()
            .ok()
            .filter(|value| value.is_finite() && *value >= 0.0)
    };
    let parsed = match text.as_str() {
        "unbounded_preceding" => Some((0, 0.0)),
        "current_row" => Some((2, 0.0)),
        "unbounded_following" => Some((4, 0.0)),
        "preceding" => Some((1, 1.0)),
        "following" => Some((3, 1.0)),
        _ => {
            if let Some(rest) = text.strip_prefix("preceding_") {
                amount(rest).map(|value| (1, value))
            } else if let Some(rest) = text.strip_prefix("following_") {
                amount(rest).map(|value| (3, value))
            } else if let Some(head) = text.strip_suffix("_preceding") {
                amount(head).map(|value| (1, value))
            } else if let Some(head) = text.strip_suffix("_following") {
                amount(head).map(|value| (3, value))
            } else {
                None
            }
        }
    };
    parsed.ok_or_else(|| LowerError::BadAttr {
        op: op.name.clone(),
        attr: name.to_string(),
    })
}

fn parse_order(op: &Operation) -> Result<Vec<(usize, bool)>, LowerError> {
    let Some(Attr::Str(spec)) = op.attrs.get("order") else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (index, direction) = match part.split_once(':') {
            Some((index, direction)) => (index.trim(), direction.trim()),
            None => (part, "asc"),
        };
        let index = index.parse::<usize>().map_err(|_| LowerError::BadAttr {
            op: op.name.clone(),
            attr: "order".to_string(),
        })?;
        let ascending = !direction.eq_ignore_ascii_case("desc");
        out.push((index, ascending));
    }
    Ok(out)
}

fn parse_aggregates(op: &Operation) -> Result<Vec<(u32, Option<usize>)>, LowerError> {
    let Some(Attr::Str(spec)) = op.attrs.get("aggs") else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (name, argument) = part.split_once(':').ok_or_else(|| LowerError::BadAttr {
            op: op.name.clone(),
            attr: "aggs".to_string(),
        })?;
        let function = match name.trim().to_ascii_lowercase().as_str() {
            "count" => 0,
            "sum" => 1,
            "min" => 2,
            "max" => 3,
            "avg" => 4,
            _ => {
                return Err(LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: format!("aggs function {name}"),
                });
            }
        };
        let argument = argument.trim();
        let argument = if argument == "*" || argument.is_empty() {
            None
        } else {
            Some(argument.parse::<usize>().map_err(|_| LowerError::BadAttr {
                op: op.name.clone(),
                attr: "aggs".to_string(),
            })?)
        };
        out.push((function, argument));
    }
    Ok(out)
}

fn grouping_sets(op: &Operation, keys_len: usize) -> Result<Vec<Vec<usize>>, LowerError> {
    let spec = match op.attrs.get("sets") {
        Some(Attr::Str(spec)) => spec.trim().to_ascii_lowercase(),
        None => {
            return Err(LowerError::BadAttr {
                op: op.name.clone(),
                attr: "sets".to_string(),
            })
        }
        Some(_) => {
            return Err(LowerError::BadAttr {
                op: op.name.clone(),
                attr: "sets".to_string(),
            })
        }
    };
    match spec.as_str() {
        "rollup" => Ok((0..=keys_len).rev().map(|n| (0..n).collect()).collect()),
        "cube" => {
            if keys_len > 16 {
                return Err(LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "cube key count exceeds 16".to_string(),
                });
            }
            Ok((0..(1usize << keys_len))
                .rev()
                .map(|mask| (0..keys_len).filter(|index| mask & (1 << index) != 0).collect())
                .collect())
        }
        explicit => {
            let mut sets = Vec::new();
            for part in explicit.split(';') {
                let mut set = Vec::new();
                for key in part.split(',') {
                    let key = key.trim();
                    if key.is_empty() {
                        continue;
                    }
                    let index = key.parse::<usize>().map_err(|_| LowerError::BadAttr {
                        op: op.name.clone(),
                        attr: "sets".to_string(),
                    })?;
                    if index >= keys_len {
                        return Err(LowerError::BadAttr {
                            op: op.name.clone(),
                            attr: format!("sets key {index} out of range"),
                        });
                    }
                    if !set.contains(&index) {
                        set.push(index);
                    }
                }
                sets.push(set);
            }
            if sets.is_empty() {
                return Err(LowerError::BadAttr {
                    op: op.name.clone(),
                    attr: "sets".to_string(),
                });
            }
            Ok(sets)
        }
    }
}

