//! Scalar program: step list + row evaluator.
//!
//! This is the reference evaluator for the operator VM.  It is deliberately
//! small: column/const/param loads, comparison, arithmetic, boolean NOT,
//! conditional jump and return.  The bitcode encoding will reuse these steps.

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    /// Opaque JSON document text; `json_get` parses it lazily.
    Json(String),
    /// Dense array value; `array_index` extracts one element.
    Array(Vec<Value>),
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArithOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CastKind {
    IntToFloat,
    FloatToInt,
    IntToText,
    TextToInt,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ScalarStep {
    Column(u32),
    Const(Value),
    Param(u16),
    Compare(CompareOp),
    Arith(ArithOp),
    Not,
    /// SQL three-valued AND of the two top-of-stack booleans.
    And,
    /// SQL three-valued OR of the two top-of-stack booleans.
    Or,
    /// Narrow type conversion (see [`CastKind`]).
    Cast(CastKind),
    /// SQL LIKE with `%`/`_` and an optional escape character.
    Like { negated: bool, escape: Option<char> },
    /// Three-way select: `cond ? then : else` (NULL is false).
    Select,
    /// Builtin scalar function call (see [`apply_builtin`]).
    Call { name: String, argc: u16 },
    /// No-op; used when linking programs so jump offsets stay valid.
    Nop,
    JumpIfNotTrue(u32),
    Return,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScalarProgram {
    pub steps: Vec<ScalarStep>,
    pub param_slots: Vec<u16>,
    /// Type returned by the program when the producer knows it (lowering does;
    /// decoded legacy bitcode may not).
    pub result_type: Option<crate::model::Type>,
}

impl ScalarProgram {
    pub fn new(steps: Vec<ScalarStep>) -> Self {
        Self {
            steps,
            param_slots: Vec::new(),
            result_type: None,
        }
    }

    pub fn with_param_slots(mut self, slots: Vec<u16>) -> Self {
        self.param_slots = slots;
        self
    }

    pub fn with_result_type(mut self, ty: crate::model::Type) -> Self {
        self.result_type = Some(ty);
        self
    }

    /// Program that always yields one boolean constant.
    pub fn constant(value: bool) -> Self {
        Self::new(vec![ScalarStep::Const(Value::Bool(value)), ScalarStep::Return])
    }

    /// Fold several single-valued programs with AND (SQL three-valued).
    pub fn conjunction(parts: &[&ScalarProgram]) -> Self {
        Self::fold(parts, ScalarStep::And)
    }

    /// Fold several single-valued programs with OR (SQL three-valued).
    pub fn disjunction(parts: &[&ScalarProgram]) -> Self {
        Self::fold(parts, ScalarStep::Or)
    }

    /// Concatenate programs so each leaves one value on the stack, then fold
    /// with the given boolean step.  Returns become no-ops and jump targets are
    /// rebased, so inlining keeps the original control flow intact.
    fn fold(parts: &[&ScalarProgram], step: ScalarStep) -> Self {
        let mut steps = Vec::new();
        let mut param_slots: Vec<u16> = Vec::new();
        for (index, part) in parts.iter().enumerate() {
            let offset = steps.len() as u32;
            for instruction in &part.steps {
                steps.push(match instruction {
                    ScalarStep::Return => ScalarStep::Nop,
                    ScalarStep::JumpIfNotTrue(target) => {
                        ScalarStep::JumpIfNotTrue(*target + offset)
                    }
                    other => other.clone(),
                });
            }
            for slot in &part.param_slots {
                if !param_slots.contains(slot) {
                    param_slots.push(*slot);
                }
            }
            if index > 0 {
                steps.push(step.clone());
            }
        }
        steps.push(ScalarStep::Return);
        Self {
            steps,
            param_slots,
            result_type: None,
        }
    }

    /// Recognise the `Column(c) <op> Const(v) -> Return` shape used by most
    /// filters.  The VM evaluates it column-at-a-time instead of materialising
    /// one row buffer per record.
    pub fn as_column_compare(&self) -> Option<(u32, &Value, CompareOp)> {
        match self.steps.as_slice() {
            [ScalarStep::Column(column), ScalarStep::Const(value), ScalarStep::Compare(op), ScalarStep::Return] => {
                Some((*column, value, *op))
            }
            _ => None,
        }
    }

    /// Compile the simple comparison shape into a specialised predicate: the
    /// column index, operator and constant are resolved once instead of being
    /// re-dispatched per row.
    pub fn compile_filter(&self) -> Option<CompiledFilter> {
        let (column, constant, op) = self.as_column_compare()?;
        Some(CompiledFilter {
            column: column as usize,
            op,
            constant: constant.clone(),
        })
    }

    /// Vectorised predicate over one chunk column.  NULL comparisons are
    /// treated as false, matching SQL filter semantics.
    pub fn filter_column(&self, column: &[Value]) -> Option<Vec<bool>> {
        let (_, constant, op) = self.as_column_compare()?;
        Some(
            column
                .iter()
                .map(|value| matches!(compare(op, value, constant), Value::Bool(true)))
                .collect(),
        )
    }

    pub fn eval_row(&self, row: &[Value], params: &[Value]) -> Result<Value, String> {
        let mut stack: Vec<Value> = Vec::new();
        let mut pc = 0usize;
        while pc < self.steps.len() {
            match &self.steps[pc] {
                ScalarStep::Column(index) => {
                    let value = row
                        .get(*index as usize)
                        .ok_or_else(|| format!("scalar: column {index} out of range"))?;
                    stack.push(value.clone());
                    pc += 1;
                }
                ScalarStep::Const(value) => {
                    stack.push(value.clone());
                    pc += 1;
                }
                ScalarStep::Param(slot) => {
                    let value = params
                        .get(*slot as usize)
                        .ok_or_else(|| format!("scalar: param {slot} out of range"))?;
                    stack.push(value.clone());
                    pc += 1;
                }
                ScalarStep::Compare(op) => {
                    let rhs = pop(&mut stack)?;
                    let lhs = pop(&mut stack)?;
                    stack.push(compare(*op, &lhs, &rhs));
                    pc += 1;
                }
                ScalarStep::Arith(op) => {
                    let rhs = pop(&mut stack)?;
                    let lhs = pop(&mut stack)?;
                    stack.push(arith(*op, &lhs, &rhs)?);
                    pc += 1;
                }
                ScalarStep::Cast(kind) => {
                    let value = pop(&mut stack)?;
                    stack.push(cast(*kind, value)?);
                    pc += 1;
                }
                ScalarStep::Not => {
                    let value = pop(&mut stack)?;
                    let result = match value {
                        Value::Null => Value::Null,
                        Value::Bool(value) => Value::Bool(!value),
                        other => return Err(format!("scalar: NOT on {other:?}")),
                    };
                    stack.push(result);
                    pc += 1;
                }
                ScalarStep::Like { negated, escape } => {
                    let pattern = pop(&mut stack)?;
                    let input = pop(&mut stack)?;
                    let result = match (input, pattern) {
                        (Value::Null, _) | (_, Value::Null) => Value::Null,
                        (Value::Text(text), Value::Text(pattern)) => {
                            let matched = like_match(&text, &pattern, *escape);
                            Value::Bool(matched != *negated)
                        }
                        (input, pattern) => {
                            return Err(format!(
                                "scalar: LIKE on {input:?} and {pattern:?}"
                            ));
                        }
                    };
                    stack.push(result);
                    pc += 1;
                }
                ScalarStep::Call { name, argc } => {
                    let count = *argc as usize;
                    if stack.len() < count {
                        return Err(format!("scalar: {name} needs {count} arguments"));
                    }
                    let args: Vec<Value> = stack.split_off(stack.len() - count);
                    stack.push(apply_builtin(name, &args)?);
                    pc += 1;
                }
                ScalarStep::Select => {
                    let otherwise = pop(&mut stack)?;
                    let then = pop(&mut stack)?;
                    let condition = pop(&mut stack)?;
                    stack.push(match condition {
                        Value::Bool(true) => then,
                        _ => otherwise,
                    });
                    pc += 1;
                }
                ScalarStep::And => {
                    let rhs = pop(&mut stack)?;
                    let lhs = pop(&mut stack)?;
                    stack.push(bool_and(&lhs, &rhs)?);
                    pc += 1;
                }
                ScalarStep::Or => {
                    let rhs = pop(&mut stack)?;
                    let lhs = pop(&mut stack)?;
                    stack.push(bool_or(&lhs, &rhs)?);
                    pc += 1;
                }
                ScalarStep::Nop => {
                    pc += 1;
                }
                ScalarStep::JumpIfNotTrue(target) => {
                    let value = pop(&mut stack)?;
                    let truth = value.as_bool().unwrap_or(false);
                    if !truth {
                        pc = *target as usize;
                    } else {
                        pc += 1;
                    }
                }
                ScalarStep::Return => {
                    return Ok(stack.pop().unwrap_or(Value::Null));
                }
            }
        }
        Ok(stack.pop().unwrap_or(Value::Null))
    }
}

/// SQL three-valued AND: FALSE dominates, otherwise NULL if either side is NULL.
fn bool_and(lhs: &Value, rhs: &Value) -> Result<Value, String> {
    match (lhs, rhs) {
        (Value::Bool(false), _) | (_, Value::Bool(false)) => Ok(Value::Bool(false)),
        (Value::Bool(true), Value::Bool(true)) => Ok(Value::Bool(true)),
        (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
        (left, right) => Err(format!("scalar: AND on {left:?} and {right:?}")),
    }
}

/// SQL three-valued OR: TRUE dominates, otherwise NULL if either side is NULL.
fn bool_or(lhs: &Value, rhs: &Value) -> Result<Value, String> {
    match (lhs, rhs) {
        (Value::Bool(true), _) | (_, Value::Bool(true)) => Ok(Value::Bool(true)),
        (Value::Bool(false), Value::Bool(false)) => Ok(Value::Bool(false)),
        (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
        (left, right) => Err(format!("scalar: OR on {left:?} and {right:?}")),
    }
}

fn cast(kind: CastKind, value: Value) -> Result<Value, String> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    match (kind, value) {
        (CastKind::IntToFloat, Value::Int(value)) => Ok(Value::Float(value as f64)),
        (CastKind::FloatToInt, Value::Float(value)) => Ok(Value::Int(value as i64)),
        (CastKind::FloatToInt, value @ Value::Int(_)) => Ok(value),
        (CastKind::IntToText, Value::Int(value)) => Ok(Value::Text(value.to_string())),
        (CastKind::TextToInt, Value::Text(value)) => value
            .trim()
            .parse::<i64>()
            .map(Value::Int)
            .map_err(|_| format!("scalar: cannot cast `{value}` to integer")),
        (kind, value) => Err(format!("scalar: cannot apply {kind:?} to {value:?}")),
    }
}

fn pop(stack: &mut Vec<Value>) -> Result<Value, String> {
    stack
        .pop()
        .ok_or_else(|| "scalar: stack underflow".to_string())
}

fn compare(op: CompareOp, lhs: &Value, rhs: &Value) -> Value {
    if lhs.is_null() || rhs.is_null() {
        return Value::Null;
    }
    let result = match (lhs, rhs) {
        (Value::Bool(left), Value::Bool(right)) => match op {
            CompareOp::Eq => left == right,
            CompareOp::Ne => left != right,
            CompareOp::Lt => left < right,
            CompareOp::Le => left <= right,
            CompareOp::Gt => left > right,
            CompareOp::Ge => left >= right,
        },
        (Value::Int(left), Value::Int(right)) => match op {
            CompareOp::Eq => left == right,
            CompareOp::Ne => left != right,
            CompareOp::Lt => left < right,
            CompareOp::Le => left <= right,
            CompareOp::Gt => left > right,
            CompareOp::Ge => left >= right,
        },
        (Value::Float(left), Value::Float(right)) => match op {
            CompareOp::Eq => left == right,
            CompareOp::Ne => left != right,
            CompareOp::Lt => left < right,
            CompareOp::Le => left <= right,
            CompareOp::Gt => left > right,
            CompareOp::Ge => left >= right,
        },
        (Value::Text(left), Value::Text(right)) => match op {
            CompareOp::Eq => left == right,
            CompareOp::Ne => left != right,
            CompareOp::Lt => left < right,
            CompareOp::Le => left <= right,
            CompareOp::Gt => left > right,
            CompareOp::Ge => left >= right,
        },
        (Value::Json(left), Value::Json(right)) => match op {
            CompareOp::Eq => left == right,
            CompareOp::Ne => left != right,
            CompareOp::Lt => left < right,
            CompareOp::Le => left <= right,
            CompareOp::Gt => left > right,
            CompareOp::Ge => left >= right,
        },
        (Value::Array(left), Value::Array(right)) => match op {
            CompareOp::Eq => left == right,
            CompareOp::Ne => left != right,
            _ => return Value::Null,
        },
        _ => return Value::Null,
    };
    Value::Bool(result)
}

fn arith(op: ArithOp, lhs: &Value, rhs: &Value) -> Result<Value, String> {
    if lhs.is_null() || rhs.is_null() {
        return Ok(Value::Null);
    }
    match (lhs, rhs) {
        (Value::Int(left), Value::Int(right)) => {
            let value = match op {
                ArithOp::Add => left + right,
                ArithOp::Sub => left - right,
                ArithOp::Mul => left * right,
                ArithOp::Div => {
                    if *right == 0 {
                        return Err("scalar: division by zero".to_string());
                    }
                    left / right
                }
                ArithOp::Mod => {
                    if *right == 0 {
                        return Err("scalar: modulo by zero".to_string());
                    }
                    left % right
                }
            };
            Ok(Value::Int(value))
        }
        (Value::Float(left), Value::Float(right)) => {
            let value = match op {
                ArithOp::Add => left + right,
                ArithOp::Sub => left - right,
                ArithOp::Mul => left * right,
                ArithOp::Div => left / right,
                ArithOp::Mod => left % right,
            };
            Ok(Value::Float(value))
        }
        _ => Err(format!("scalar: arithmetic on {lhs:?} and {rhs:?}")),
    }
}

/// A predicate compiled for one specific column/operator/constant triple.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledFilter {
    pub column: usize,
    pub op: CompareOp,
    pub constant: Value,
}

impl CompiledFilter {
    pub fn matches(&self, row: &[Value]) -> bool {
        let Some(value) = row.get(self.column) else {
            return false;
        };
        matches!(compare(self.op, value, &self.constant), Value::Bool(true))
    }
}

/// Builtin scalar functions the reference VM understands.
pub fn apply_builtin(name: &str, args: &[Value]) -> Result<Value, String> {
    match name {
        "lower" | "upper" => match args {
            [Value::Null] => Ok(Value::Null),
            [Value::Text(text)] => Ok(Value::Text(if name == "lower" {
                text.to_lowercase()
            } else {
                text.to_uppercase()
            })),
            _ => Err(format!("scalar: {name} expects text")),
        },
        "length" => match args {
            [Value::Null] => Ok(Value::Null),
            [Value::Text(text)] => Ok(Value::Int(text.chars().count() as i64)),
            _ => Err("scalar: length expects text".to_string()),
        },
        "abs" => match args {
            [Value::Null] => Ok(Value::Null),
            [Value::Int(value)] => Ok(Value::Int(value.abs())),
            [Value::Float(value)] => Ok(Value::Float(value.abs())),
            _ => Err("scalar: abs expects a number".to_string()),
        },
        "coalesce" => args
            .iter()
            .find(|value| !value.is_null())
            .cloned()
            .ok_or_else(|| "scalar: coalesce needs a non-null argument".to_string()),
        "array" => Ok(Value::Array(args.to_vec())),
        "array_index" => match args {
            [Value::Null, _] | [_, Value::Null] => Ok(Value::Null),
            [Value::Array(items), Value::Int(index)] => {
                let index = if *index < 0 {
                    items.len() as i64 + *index
                } else {
                    *index
                };
                if index < 0 {
                    return Ok(Value::Null);
                }
                Ok(items.get(index as usize).cloned().unwrap_or(Value::Null))
            }
            _ => Err("scalar: array_index expects (array, int)".to_string()),
        },
        "json_get" => match args {
            [Value::Null, _] | [_, Value::Null] => Ok(Value::Null),
            [Value::Json(document), Value::Text(path)] => json_get(document, path),
            [Value::Text(document), Value::Text(path)] => json_get(document, path),
            _ => Err("scalar: json_get expects (json, text)".to_string()),
        },
        other => Err(format!("scalar: unsupported function \"{other}\"")),
    }
}

fn json_get(document: &str, path: &str) -> Result<Value, String> {
    let mut current: serde_json::Value =
        serde_json::from_str(document).map_err(|error| format!("json_get: {error}"))?;
    if !path.is_empty() {
        for segment in path.split('.') {
            current = match &current {
                serde_json::Value::Array(items) => segment
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| items.get(index).cloned()),
                _ => current.get(segment).cloned(),
            }
            .ok_or_else(|| format!("json_get: path `{path}` not found"))?;
        }
    }
    Ok(match current {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(value) => Value::Bool(value),
        serde_json::Value::Number(number) => match number.as_i64() {
            Some(value) => Value::Int(value),
            None => Value::Float(number.as_f64().unwrap_or(f64::NAN)),
        },
        serde_json::Value::String(value) => Value::Text(value),
        other => Value::Json(other.to_string()),
    })
}

/// SQL LIKE matcher with '%' (any run), '_' (one character) and an optional
/// escape character.
pub fn like_match(text: &str, pattern: &str, escape: Option<char>) -> bool {
    let text: Vec<char> = text.chars().collect();
    let pattern: Vec<char> = pattern.chars().collect();
    let (mut ti, mut pi) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while ti < text.len() {
        if pi < pattern.len() {
            let mut literal = pattern[pi];
            let mut advanced = pi + 1;
            if Some(literal) == escape {
                if advanced >= pattern.len() {
                    return false;
                }
                literal = pattern[advanced];
                advanced += 1;
            }
            if literal == '%' {
                star = Some((pi, ti));
                pi += 1;
                continue;
            }
            if literal == '_' || literal == text[ti] {
                pi = advanced;
                ti += 1;
                continue;
            }
        }
        match star {
            Some((star_pi, star_ti)) => {
                pi = star_pi + 1;
                ti = star_ti + 1;
                star = Some((star_pi, star_ti + 1));
            }
            None => return false,
        }
    }
    while pi < pattern.len() {
        if pattern[pi] == '%' {
            pi += 1;
        } else {
            return false;
        }
    }
    true
}
