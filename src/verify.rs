//! Structural verifier for the P1 IR.
//!
//! P1 deliberately implements a conservative subset of MLIR's verifier:
//! - all arena ids are in range and definitions point back correctly;
//! - uses are dominated (single-block SSA; cross-block values must be block
//!   arguments of the use block, so recursive CTE/control-flow can be added
//!   without relaxing the rule silently);
//! - every op is registered in `ops/*.td` (via the generated table);
//! - operand/result arity and declared port constraints match the registry;
//! - function bodies terminate with a registered terminator;
//! - the `std.return` operand type matches the function result.
//!
//! Verification is intentionally strict: passes must not grow the accepted
//! set unnoticed.  Regions/effects/schemas are not checked yet (P1c+).

use std::collections::BTreeMap;

use crate::model::{
    is_terminator_name, Attr, BlockId, FuncId, Module, OpId, Operation, RegionId, RelType, Type,
    ValueDef, ValueId,
};
use crate::meta::{FunctionRegistry, SqlType};
use crate::ops::{lookup_op, OpInfo, Port};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyError {
    pub message: String,
}

impl VerifyError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

pub fn verify(module: &Module) -> Result<(), Vec<VerifyError>> {
    verify_inner(module, None)
}

/// Verification with a function registry: `std.function` names/arities/types
/// must match the registered signature.
pub fn verify_with_functions(
    module: &Module,
    functions: &FunctionRegistry,
) -> Result<(), Vec<VerifyError>> {
    verify_inner(module, Some(functions))
}

fn verify_inner(
    module: &Module,
    functions: Option<&FunctionRegistry>,
) -> Result<(), Vec<VerifyError>> {
    let mut errors = Vec::new();

    check_functions(module, &mut errors);
    check_values(module, &mut errors);
    check_blocks(module, &mut errors);
    check_ops(module, functions, &mut errors);
    check_dominance(module, &mut errors);
    check_function_terminators(module, &mut errors);

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn check_functions(module: &Module, errors: &mut Vec<VerifyError>) {
    for (i, func) in module.functions.iter().enumerate() {
        if (func.body.0 as usize) >= module.regions.len() {
            errors.push(VerifyError::new(format!(
                "func @{}: body region {} out of range",
                func.name, func.body.0
            )));
            continue;
        }
        let region = &module.regions[func.body.0 as usize];
        let Some(&entry) = region.blocks.first() else {
            errors.push(VerifyError::new(format!(
                "func @{}: body region {} has no entry block",
                func.name, func.body.0
            )));
            continue;
        };
        let block = &module.blocks[entry.0 as usize];
        if block.args.len() != func.args.len() {
            errors.push(VerifyError::new(format!(
                "func @{}: {} function args but entry block has {} args",
                func.name,
                func.args.len(),
                block.args.len()
            )));
        }
        for (arg_index, (&arg, &block_arg)) in func.args.iter().zip(block.args.iter()).enumerate() {
            if arg != block_arg {
                errors.push(VerifyError::new(format!(
                    "func @{}: arg {arg_index} is {:?}, entry block arg is {:?}",
                    func.name, arg, block_arg
                )));
            }
            if arg.0 as usize >= module.values.len() {
                errors.push(VerifyError::new(format!(
                    "func @{}: arg {arg_index} value {:?} out of range",
                    func.name, arg
                )));
            } else if let ValueDef::BlockArg { block: b, index } = module.values[arg.0 as usize].def
            {
                if b != entry || index as usize != arg_index {
                    errors.push(VerifyError::new(format!(
                        "func @{}: arg {arg_index} def is not entry block arg {arg_index}",
                        func.name
                    )));
                }
            } else {
                errors.push(VerifyError::new(format!(
                    "func @{}: arg {arg_index} is not a block argument",
                    func.name
                )));
            }
        }
        if (entry.0 as usize) >= module.blocks.len() {
            errors.push(VerifyError::new(format!(
                "func @{}: entry block {} out of range",
                func.name, entry.0
            )));
        }
        // Fn index should match its position, so diagnostics can use FuncId.
        if func.body.0 as usize >= module.regions.len() {
            continue;
        }
        if (i as u32) >= module.functions.len() as u32 {
            errors.push(VerifyError::new("function index invariant violated"));
        }
    }
}

fn check_values(module: &Module, errors: &mut Vec<VerifyError>) {
    for (i, value) in module.values.iter().enumerate() {
        if (value.func.0 as usize) >= module.functions.len() {
            errors.push(VerifyError::new(format!(
                "value %{i}: function {} out of range",
                value.func.0
            )));
        }
        match value.def {
            ValueDef::Op { op, index } => {
                if (op.0 as usize) >= module.ops.len() {
                    errors.push(VerifyError::new(format!(
                        "value %{i}: defining op {} out of range",
                        op.0
                    )));
                } else {
                    let op_ref = &module.ops[op.0 as usize];
                    match op_ref.results.get(index as usize) {
                        Some(&actual) if actual.0 as usize == i => {}
                        Some(actual) => errors.push(VerifyError::new(format!(
                            "value %{i}: op {} result {index} is %{}",
                            op.0, actual.0
                        ))),
                        None => errors.push(VerifyError::new(format!(
                            "value %{i}: op {} has no result {index}",
                            op.0
                        ))),
                    }
                }
            }
            ValueDef::BlockArg { block, index } => {
                if (block.0 as usize) >= module.blocks.len() {
                    errors.push(VerifyError::new(format!(
                        "value %{i}: defining block {} out of range",
                        block.0
                    )));
                } else {
                    let block_ref = &module.blocks[block.0 as usize];
                    match block_ref.args.get(index as usize) {
                        Some(&actual) if actual.0 as usize == i => {}
                        Some(actual) => errors.push(VerifyError::new(format!(
                            "value %{i}: block {} arg {index} is %{}",
                            block.0, actual.0
                        ))),
                        None => errors.push(VerifyError::new(format!(
                            "value %{i}: block {} has no arg {index}",
                            block.0
                        ))),
                    }
                }
            }
        }
    }
}

fn check_blocks(module: &Module, errors: &mut Vec<VerifyError>) {
    for (i, block) in module.blocks.iter().enumerate() {
        if (block.func.0 as usize) >= module.functions.len() {
            errors.push(VerifyError::new(format!(
                "block {i}: function {} out of range",
                block.func.0
            )));
        }
        for &arg in &block.args {
            if (arg.0 as usize) >= module.values.len() {
                errors.push(VerifyError::new(format!(
                    "block {i}: arg value {:?} out of range",
                    arg
                )));
            }
        }
        for &op in &block.ops {
            if (op.0 as usize) >= module.ops.len() {
                errors.push(VerifyError::new(format!(
                    "block {i}: op {} out of range",
                    op.0
                )));
            }
        }
        if let Some(term) = block.terminator {
            if block.ops.last() != Some(&term) {
                errors.push(VerifyError::new(format!(
                    "block {i}: terminator {:?} is not the last op",
                    term
                )));
            }
            if (term.0 as usize) >= module.ops.len() {
                errors.push(VerifyError::new(format!(
                    "block {i}: terminator {:?} out of range",
                    term
                )));
            }
        }
    }
}

fn check_ops(
    module: &Module,
    functions: Option<&FunctionRegistry>,
    errors: &mut Vec<VerifyError>,
) {
    for (i, op) in module.ops.iter().enumerate() {
        for (operand_index, &operand) in op.operands.iter().enumerate() {
            if (operand.0 as usize) >= module.values.len() {
                errors.push(VerifyError::new(format!(
                    "op {i} ({}): operand {operand_index} {:?} out of range",
                    op.name, operand
                )));
            }
        }
        for (result_index, &result) in op.results.iter().enumerate() {
            if (result.0 as usize) >= module.values.len() {
                errors.push(VerifyError::new(format!(
                    "op {i} ({}): result {result_index} {:?} out of range",
                    op.name, result
                )));
            }
        }
        for &region in &op.regions {
            if (region.0 as usize) >= module.regions.len() {
                errors.push(VerifyError::new(format!(
                    "op {i} ({}): region {} out of range",
                    op.name, region.0
                )));
            }
        }
        if op.attrs.keys().any(|key| key == "raw_sql" || key.starts_with("raw_sql.")) {
            errors.push(VerifyError::new(format!(
                "op {i} ({}): raw_sql replay attributes are forbidden; encode text details structurally",
                op.name
            )));
        }
        let Some(info) = lookup_op(&op.name) else {
            errors.push(VerifyError::new(format!(
                "op {i} ({}): not registered; std ops live in tools/tblgen/std.td \
                 (regenerate with dendro-tblgen), dialects in ops/*.td (regen-ops)",
                op.name
            )));
            continue;
        };
        check_ports(
            module,
            i,
            op,
            info.operands,
            &op.operands,
            "operand",
            errors,
        );
        check_ports(module, i, op, info.results, &op.results, "result", errors);
        if let Err(message) = check_schema(module, i, op) {
            errors.push(VerifyError::new(message));
        }
        if let Err(message) = check_typing(module, i, op) {
            errors.push(VerifyError::new(message));
        }
        if let Some(functions) = functions {
            if let Err(message) = check_function(module, i, op, functions) {
                errors.push(VerifyError::new(message));
            }
        }
    }
}

fn check_function(
    module: &Module,
    index: usize,
    op: &Operation,
    functions: &FunctionRegistry,
) -> Result<(), String> {
    if op.name != "std.function" {
        return Ok(());
    }
    let fail = |message: String| Err(format!("op {index} ({}): {message}", op.name));
    let Some(Attr::Str(name)) = op.attrs.get("name") else {
        return fail("std.function needs a name".to_string());
    };
    let Some(signature) = functions.lookup(name) else {
        return fail(format!("unknown function \"{name}\""));
    };
    if op.operands.len() != signature.args.len() {
        return fail(format!(
            "function \"{name}\" takes {} arguments, got {}",
            signature.args.len(),
            op.operands.len()
        ));
    }
    for (position, (operand, expected)) in op.operands.iter().zip(&signature.args).enumerate() {
        let actual = module.value_type(*operand);
        if !matches!(actual, Type::Other(_)) && !sql_type_matches(actual, expected) {
            return fail(format!(
                "function \"{name}\" argument {position} expects {expected:?}, got {actual:?}"
            ));
        }
    }
    if let Some(result) = op.results.first() {
        let actual = module.value_type(*result);
        if !matches!(actual, Type::Other(_)) && !sql_type_matches(actual, &signature.result) {
            return fail(format!(
                "function \"{name}\" returns {actual:?}, signature says {:?}",
                signature.result
            ));
        }
    }
    Ok(())
}

fn sql_type_matches(ir: &Type, sql: &SqlType) -> bool {
    let Some(actual) = crate::typesys::from_model(ir) else {
        return false;
    };
    matches!(
        crate::typesys::cast(&actual, sql),
        crate::typesys::CastKind::Exact | crate::typesys::CastKind::Implicit
    )
}

/// Column/argument type rules for aggregate and window calls (H1).
fn check_typing(module: &Module, index: usize, op: &Operation) -> Result<(), String> {
    let fail = |message: String| Err(format!("op {index} ({}): {message}", op.name));
    let expressions: Vec<&Type> = op
        .operands
        .iter()
        .skip(1)
        .map(|value| module.value_type(*value))
        .collect();

    match op.name.as_str() {
        "std.aggregate" => {
            let keys_len = match op.attrs.get("keys_len") {
                Some(Attr::Int(value)) if *value >= 0 => *value as usize,
                None => 0,
                Some(_) => return fail("keys_len must be a non-negative integer".to_string()),
            };
            if keys_len > expressions.len() {
                return fail(format!(
                    "keys_len {keys_len} exceeds {} expressions",
                    expressions.len()
                ));
            }
            let Some(Attr::Str(spec)) = op.attrs.get("aggs") else {
                return Ok(());
            };
            for part in spec.split(',').filter(|part| !part.trim().is_empty()) {
                let Some((name, argument)) = part.split_once(':') else {
                    return fail(format!("aggregate spec \"{part}\" needs function:arg"));
                };
                let name = name.trim().to_ascii_lowercase();
                let ty = match argument.trim() {
                    "*" => None,
                    text => {
                        let index = text.parse::<usize>().map_err(|_| {
                            format!("aggregate argument \"{text}\" is not an index")
                        })?;
                        Some(*expressions.get(index).ok_or_else(|| {
                            format!("aggregate argument {index} out of range")
                        })?)
                    }
                };
                match name.as_str() {
                    "sum" | "avg" => {
                        // SQLite accepts `sum(*)` in the grammar; only typed
                        // arguments are checked here.
                        if let Some(ty) = ty {
                            if !is_numeric(ty) {
                                return fail(format!("{name} argument must be numeric, got {ty:?}"));
                            }
                        }
                    }
                    "min" | "max" => {
                        if let Some(ty) = ty {
                            if !is_comparable(ty) {
                                return fail(format!("{name} argument must be comparable, got {ty:?}"));
                            }
                        }
                    }
                    "count" => {}
                    other => return fail(format!("unknown aggregate function \"{other}\"")),
                }
            }
            Ok(())
        }
        "std.window" => {
            if op.attrs.contains_key("calls_len") {
                let calls_len = match op.attrs.get("calls_len") {
                    Some(Attr::Int(value)) if *value >= 0 => *value as usize,
                    _ => return fail("calls_len must be a non-negative integer".to_string()),
                };
                for index in 0..calls_len {
                    let prefix = format!("calls.{index}");
                    if !matches!(op.attrs.get(&format!("{prefix}.func")), Some(Attr::Str(_))) {
                        return fail(format!("window call {index} is missing func"));
                    }
                    if !matches!(op.attrs.get(&format!("{prefix}.display")), Some(Attr::Str(_))) {
                        return fail(format!("window call {index} is missing display"));
                    }
                }
                return Ok(());
            }
            let indices = |name: &str| -> Result<Vec<usize>, String> {
                let Some(Attr::Str(spec)) = op.attrs.get(name) else {
                    return Ok(Vec::new());
                };
                spec.split(',')
                    .filter(|part| !part.trim().is_empty())
                    .map(|part| {
                        let index = part.split(':').next().unwrap_or(part).trim();
                        index
                            .parse::<usize>()
                            .map_err(|_| format!("window {name} index \"{index}\" is invalid"))
                    })
                    .collect()
            };
            for index in indices("partition")? {
                if index >= expressions.len() {
                    return fail(format!("window partition index {index} out of range"));
                }
            }
            for index in indices("order")? {
                let ty = expressions
                    .get(index)
                    .ok_or_else(|| format!("window order index {index} out of range"))?;
                if !is_comparable(ty) {
                    return fail(format!("window order key must be comparable, got {ty:?}"));
                }
            }
            let function = match op.attrs.get("func") {
                Some(Attr::Str(value)) => value.to_ascii_lowercase(),
                _ => return fail("window func is missing".to_string()),
            };
            if function == "ntile"
                && !matches!(op.attrs.get("offset"), Some(Attr::Int(value)) if *value > 0)
            {
                return fail("ntile requires a positive offset".to_string());
            }
            if matches!(function.as_str(), "lag" | "lead" | "sum" | "avg" | "min" | "max") {
                let arg = match op.attrs.get("arg") {
                    Some(Attr::Int(value)) if *value >= 0 => *value as usize,
                    _ => return fail(format!("{function} requires an arg index")),
                };
                let ty = expressions
                    .get(arg)
                    .ok_or_else(|| format!("window arg index {arg} out of range"))?;
                if matches!(function.as_str(), "sum" | "avg") && !is_numeric(ty) {
                    return fail(format!("{function} argument must be numeric, got {ty:?}"));
                }
                if matches!(function.as_str(), "min" | "max" | "lag" | "lead")
                    && !is_comparable(ty)
                {
                    return fail(format!("{function} argument must be comparable, got {ty:?}"));
                }
            }
            Ok(())
        }
        "std.encoding_style" => {
            let input = op.operands.first().map(|value| module.value_type(*value));
            let output = op.results.first().map(|value| module.value_type(*value));
            if let (Some(input), Some(output)) = (input, output) {
                if input != output {
                    return fail(format!(
                        "std.encoding_style must preserve its input type, got {input:?} -> {output:?}"
                    ));
                }
            }
            for key in ["dialect", "profile", "strategy"] {
                if !matches!(op.attrs.get(key), Some(Attr::Str(text)) if !text.is_empty()) {
                    return fail(format!("std.encoding_style needs non-empty `{key}` attribute"));
                }
            }
            if !matches!(op.attrs.get("strategy"), Some(Attr::Str(strategy)) if matches!(strategy.as_str(), "byte2byte" | "structural" | "result")) {
                return fail("std.encoding_style strategy must be byte2byte|structural|result".to_string());
            }
            let chunks = match op.attrs.get("chunk_count") {
                Some(Attr::Int(value)) if *value >= 1 => *value as usize,
                Some(Attr::Int(_)) => return fail("std.encoding_style chunk_count must be >= 1".to_string()),
                _ => return fail("std.encoding_style needs an integer chunk_count".to_string()),
            };
            for index in 0..chunks {
                let kind = match op.attrs.get(&format!("chunk.{index}.kind")) {
                    Some(Attr::Str(kind)) => kind.as_str(),
                    _ => return fail(format!("std.encoding_style missing chunk.{index}.kind")),
                };
                if !matches!(
                    kind,
                    "space" | "line_comment" | "block_comment" | "hint_comment" | "word"
                        | "number" | "string" | "quoted" | "operator" | "punct" | "other"
                ) {
                    return fail(format!("std.encoding_style invalid chunk.{index}.kind `{kind}`"));
                }
                if !matches!(op.attrs.get(&format!("chunk.{index}.text")), Some(Attr::Str(_))) {
                    return fail(format!("std.encoding_style missing chunk.{index}.text"));
                }
            }
            Ok(())
        }
        "std.syntax_node" => {
            if !matches!(op.attrs.get("kind"), Some(Attr::Str(kind)) if !kind.is_empty()) {
                return fail("std.syntax_node needs a non-empty `kind` attribute".to_string());
            }
            Ok(())
        }
        "std.syntax_token" => {
            if !matches!(
                op.attrs.get("kind"),
                Some(Attr::Str(kind))
                    if matches!(kind.as_str(), "word" | "number" | "string" | "quoted" | "operator" | "punct" | "comment" | "other")
            ) {
                return fail("std.syntax_token needs kind=word|number|string|quoted|operator|punct|other".to_string());
            }
            if !matches!(op.attrs.get("text"), Some(Attr::Str(text)) if !text.is_empty()) {
                return fail("std.syntax_token needs a non-empty `text` attribute".to_string());
            }
            Ok(())
        }
        "std.comment" => {
            let input = op.operands.first().map(|value| module.value_type(*value));
            let output = op.results.first().map(|value| module.value_type(*value));
            if let (Some(input), Some(output)) = (input, output) {
                if input != output {
                    return fail(format!(
                        "std.comment must preserve its input type, got {input:?} -> {output:?}"
                    ));
                }
            }
            if !matches!(op.attrs.get("kind"), Some(Attr::Str(kind)) if matches!(kind.as_str(), "line_dash" | "line_hash" | "block" | "hint_block")) {
                return fail("std.comment needs kind=line_dash|line_hash|block".to_string());
            }
            if !matches!(op.attrs.get("text"), Some(Attr::Str(_))) {
                return fail("std.comment needs a text attribute".to_string());
            }
            if !matches!(op.attrs.get("placement"), Some(Attr::Str(placement)) if matches!(placement.as_str(), "before" | "after")) {
                return fail("std.comment needs placement=before|after".to_string());
            }
            Ok(())
        }
        "std.project" => {
            let Some(Type::Rel(rel)) = op.results.first().map(|value| module.value_type(*value)) else {
                return Ok(());
            };
            if rel.columns.len() != expressions.len() {
                return fail(format!(
                    "project declares {} columns but has {} expressions",
                    rel.columns.len(),
                    expressions.len()
                ));
            }
            for (position, (column, ty)) in rel.columns.iter().zip(&expressions).enumerate() {
                if is_scalar(ty) && is_scalar(&column.ty) && &column.ty != *ty {
                    return fail(format!(
                        "project column {position} is declared {:?} but the expression is {ty:?}",
                        column.ty
                    ));
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn is_scalar(ty: &Type) -> bool {
    !matches!(ty, Type::Rel(_) | Type::Col(_) | Type::Table(_) | Type::Token)
}

fn is_numeric(ty: &Type) -> bool {
    matches!(
        ty,
        Type::I64 | Type::I32 | Type::Decimal { .. } | Type::Other(_)
    )
}

fn is_comparable(ty: &Type) -> bool {
    is_scalar(ty) && !matches!(ty, Type::Other(text) if text == "plan")
}

/// Check one operand/result list against its declared ports: arity first, then
/// each value's type against the port constraint.  Ports whose values are out
/// of range are skipped (the range check above already reported them).
/// Operator-local schema rules.  Only applies when the values carry `!rel`
/// types; the transitional `!plan` (Type::Other) path is skipped so existing
/// modules keep verifying.
fn check_schema(module: &Module, index: usize, op: &Operation) -> Result<(), String> {
    let input = |position: usize| -> Option<usize> {
        op.operands
            .get(position)
            .and_then(|value| rel_type(module, *value))
            .map(|rel| rel.columns.len())
    };
    let output = || -> Option<usize> {
        rel_type(module, *op.results.first()?).map(|rel| rel.columns.len())
    };
    let fail = |message: String| Err(format!("op {index} ({}): {message}", op.name));

    match op.name.as_str() {
        "std.filter" | "std.distinct" => {
            let (Some(input), Some(output)) = (input(0), output()) else {
                return Ok(());
            };
            if input != output {
                return fail(format!(
                    "output schema has {output} columns, input has {input}"
                ));
            }
        }
        "std.semi_join" => {
            let (Some(input), Some(output)) = (input(0), output()) else {
                return Ok(());
            };
            if input != output {
                return fail(format!(
                    "semi join output has {output} columns, input has {input}"
                ));
            }
        }
        "std.project" => {
            let Some(output) = output() else {
                return Ok(());
            };
            let expressions = op.operands.len().saturating_sub(1);
            if output != expressions {
                return fail(format!(
                    "project output has {output} columns, but {expressions} expressions"
                ));
            }
        }
        "std.join" => {
            let (Some(left), Some(right), Some(output)) = (input(0), input(1), output()) else {
                return Ok(());
            };
            if output != left + right {
                return fail(format!(
                    "join output has {output} columns, left+right is {}",
                    left + right
                ));
            }
        }
        "std.setop" => {
            let (Some(left), Some(right), Some(output)) = (input(0), input(1), output()) else {
                return Ok(());
            };
            if left != right {
                return fail(format!(
                    "set operation inputs have {left} and {right} columns"
                ));
            }
            if output != left {
                return fail(format!(
                    "set operation output has {output} columns, inputs have {left}"
                ));
            }
        }
        "std.window" => {
            let (Some(input), Some(output)) = (input(0), output()) else {
                return Ok(());
            };
            if output != input + 1 {
                return fail(format!(
                    "window output has {output} columns, input has {input} (expected +1 for the rank column)"
                ));
            }
        }
        "std.aggregate" => {
            let Some(output) = output() else {
                return Ok(());
            };
            let keys = match op.attrs.get("keys_len") {
                Some(crate::model::Attr::Int(value)) if *value >= 0 => *value as usize,
                _ => 0,
            };
            if output < keys {
                return fail(format!(
                    "aggregate output has {output} columns, fewer than the {keys} group keys"
                ));
            }
        }
        "duckdb.option" => {
            if let (Some(input), Some(output)) = (op.operands.first(), op.results.first()) {
                let input_ty = module.value_type(*input);
                let output_ty = module.value_type(*output);
                if input_ty != output_ty {
                    return fail(format!(
                        "duckdb.option must preserve its input type, got {input_ty:?} -> {output_ty:?}"
                    ));
                }
            }
            if !matches!(op.attrs.get("kind"), Some(crate::model::Attr::Str(kind)) if !kind.is_empty()) {
                return fail("duckdb.option needs a non-empty `kind` attribute".to_string());
            }
            if !matches!(op.attrs.get("value"), Some(crate::model::Attr::Str(_))) {
                return fail("duckdb.option needs a `value` attribute".to_string());
            }
        }
        "duckdb.rule" => {
            if !matches!(op.attrs.get("rule"), Some(crate::model::Attr::Str(rule)) if !rule.is_empty()) {
                return fail("duckdb.rule needs a non-empty `rule` attribute".to_string());
            }
        }
        "duckdb.token" => {
            let known = matches!(
                op.attrs.get("kind"),
                Some(crate::model::Attr::Str(kind))
                    if matches!(kind.as_str(), "keyword" | "identifier" | "number" | "string" | "operator" | "literal")
            );
            if !known {
                return fail("duckdb.token needs kind=keyword|identifier|number|string|operator|literal".to_string());
            }
            if !matches!(op.attrs.get("text"), Some(crate::model::Attr::Str(text)) if !text.is_empty()) {
                return fail("duckdb.token needs a non-empty `text` attribute".to_string());
            }
        }
        "duckdb.trivia" => {
            let known = matches!(
                op.attrs.get("kind"),
                Some(crate::model::Attr::Str(kind))
                    if matches!(kind.as_str(), "line_dash" | "line_hash" | "block" | "hint_block")
            );
            if !known {
                return fail("duckdb.trivia needs kind=line_dash|line_hash|block|hint_block".to_string());
            }
            if !matches!(op.attrs.get("text"), Some(crate::model::Attr::Str(text)) if !text.is_empty()) {
                return fail("duckdb.trivia needs a non-empty `text` attribute".to_string());
            }
            if !matches!(op.attrs.get("before_token"), Some(crate::model::Attr::Int(value)) if *value >= 0) {
                return fail("duckdb.trivia needs a non-negative `before_token` attribute".to_string());
            }
        }
        _ => {}
    }
    Ok(())
}

fn rel_type(module: &Module, value: ValueId) -> Option<&RelType> {
    match &module.values.get(value.0 as usize)?.ty {
        Type::Rel(rel) => Some(rel),
        _ => None,
    }
}

fn check_ports(
    module: &Module,
    op_index: usize,
    op: &Operation,
    ports: &[Port],
    values: &[ValueId],
    kind: &str,
    errors: &mut Vec<VerifyError>,
) {
    let (min, max) = OpInfo::arity(ports);
    if values.len() < min || values.len() > max {
        errors.push(VerifyError::new(format!(
            "op {op_index} ({}): {kind}s declared as {}, got {}",
            op.name,
            describe_arity(min, max),
            values.len()
        )));
        return;
    }
    let Some(slots) = assign_slots(ports, values.len()) else {
        errors.push(VerifyError::new(format!(
            "op {op_index} ({}): cannot match {} {kind}s to the declared ports",
            op.name,
            values.len()
        )));
        return;
    };
    for (port, slot) in ports.iter().zip(slots) {
        for index in slot {
            let value = values[index];
            if (value.0 as usize) >= module.values.len() {
                continue;
            }
            let ty = &module.values[value.0 as usize].ty;
            if !port.constraint.accepts(ty) {
                errors.push(VerifyError::new(format!(
                    "op {op_index} ({}): {kind} {index} (`{}`) must be {}, got {:?}",
                    op.name,
                    port.name,
                    port.constraint.describe(),
                    ty
                )));
            }
        }
    }
}

fn describe_arity(min: usize, max: usize) -> String {
    if max == usize::MAX {
        format!("at least {min}")
    } else if min == max {
        format!("{min}")
    } else {
        format!("{min}..={max}")
    }
}

/// Assign each actual operand/result index to one declared port.  Fixed ports
/// consume one value, `Optional` consumes one only if the remaining values are
/// enough for the following fixed ports, `Variadic` takes the remainder.
/// Returns `None` if the count cannot be distributed (arity was checked before).
fn assign_slots(ports: &[Port], count: usize) -> Option<Vec<Vec<usize>>> {
    let mut suffix_min = vec![0usize; ports.len() + 1];
    for index in (0..ports.len()).rev() {
        let required = usize::from(!ports[index].variadic && !ports[index].optional);
        suffix_min[index] = suffix_min[index + 1] + required;
    }
    let mut slots: Vec<Vec<usize>> = vec![Vec::new(); ports.len()];
    let mut used = 0usize;
    for (index, port) in ports.iter().enumerate() {
        let remaining = count.checked_sub(used)?;
        let rest_min = suffix_min[index + 1];
        if port.variadic {
            let take = remaining.checked_sub(rest_min)?;
            slots[index] = (0..take).map(|offset| used + offset).collect();
            used += take;
        } else if port.optional {
            if remaining > rest_min {
                slots[index].push(used);
                used += 1;
            }
        } else {
            if remaining <= rest_min {
                return None;
            }
            slots[index].push(used);
            used += 1;
        }
    }
    if used == count {
        Some(slots)
    } else {
        None
    }
}

/// P1 dominance: intra-block SSA only.  Cross-block uses are rejected unless
/// the value is a block argument of the *using* block.  This keeps the rule
/// safe while recursive-CTE regions are not yet lowered.
fn check_dominance(module: &Module, errors: &mut Vec<VerifyError>) {
    for (block_index, block) in module.blocks.iter().enumerate() {
        let mut op_pos: BTreeMap<OpId, usize> = BTreeMap::new();
        for (pos, &op) in block.ops.iter().enumerate() {
            op_pos.insert(op, pos);
        }
        for (pos, &op_id) in block.ops.iter().enumerate() {
            let op = &module.ops[op_id.0 as usize];
            for (operand_index, &operand) in op.operands.iter().enumerate() {
                let value = &module.values[operand.0 as usize];
                match value.def {
                    ValueDef::BlockArg {
                        block: def_block, ..
                    } => {
                        if def_block != BlockId(block_index as u32) {
                            errors.push(VerifyError::new(format!(
                                "op {op_id:?} ({}): operand {operand_index} {:?} uses block arg from another block ({:?})",
                                op.name, operand, def_block
                            )));
                        }
                    }
                    ValueDef::Op { op: def_op, .. } => {
                        let Some(def_pos) = op_pos.get(&def_op) else {
                            errors.push(VerifyError::new(format!(
                                "op {op_id:?} ({}): operand {operand_index} {:?} defined by non-dominating op {def_op:?}",
                                op.name, operand
                            )));
                            continue;
                        };
                        if *def_pos >= pos {
                            errors.push(VerifyError::new(format!(
                                "op {op_id:?} ({}): operand {operand_index} {:?} defined at position {def_pos}, use at {pos}",
                                op.name, operand
                            )));
                        }
                    }
                }
            }
        }
    }
}

fn check_function_terminators(module: &Module, errors: &mut Vec<VerifyError>) {
    for (i, func) in module.functions.iter().enumerate() {
        let region = &module.regions[func.body.0 as usize];
        for &block_id in &region.blocks {
            let block = &module.blocks[block_id.0 as usize];
            let Some(last) = block.ops.last() else {
                errors.push(VerifyError::new(format!(
                    "func @{}: block {:?} is empty",
                    func.name, block_id
                )));
                continue;
            };
            if !is_terminator_name(&module.ops[last.0 as usize].name) {
                errors.push(VerifyError::new(format!(
                    "func @{}: block {:?} does not end with a terminator",
                    func.name, block_id
                )));
            }
        }
        let Some(return_op) = region
            .blocks
            .iter()
            .flat_map(|b| module.blocks[b.0 as usize].ops.to_vec())
            .find(|op| module.ops[op.0 as usize].name == "std.return")
        else {
            errors.push(VerifyError::new(format!(
                "func @{}: no std.return in body",
                func.name
            )));
            continue;
        };
        let op = &module.ops[return_op.0 as usize];
        if op.operands.len() == 1 {
            let actual = &module.values[op.operands[0].0 as usize].ty;
            if actual != &func.result {
                errors.push(VerifyError::new(format!(
                    "func @{}: std.return type {actual:?} != function result {:?}",
                    func.name, func.result
                )));
            }
        }
        let _ = i;
    }
}

/// Convenience for tests/dialect builders: construct an attribute map.
pub fn attrs(items: impl IntoIterator<Item = (&'static str, Attr)>) -> BTreeMap<String, Attr> {
    items.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

pub fn ids(values: &[ValueId]) -> Vec<u32> {
    values.iter().map(|v| v.0).collect()
}

pub fn region_of(module: &Module, func: FuncId) -> Option<&RegionId> {
    module.functions.get(func.0 as usize).map(|f| &f.body)
}
