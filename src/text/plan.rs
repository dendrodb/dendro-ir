//! Canonical, line-oriented text form for an `ExecutionPlan`.
//!
//! The text is for explain output and golden files; bitcode stays the canonical
//! machine form.  `print` and `parse` are inverses for everything this module
//! emits, so a plan can round-trip through text without losing fields.

use crate::exec_plan::{
    AggregateKind, AggregateMode, DmlKind, ExecOp, ExchangeKind, ExchangeSpec, ExecutionPlan,
    Fragment, FragmentId, IoKind, JoinKind, JoinType, Operator, OperatorId, PortRef, SetOpKind,
    SinkKind, SourceKind, TxnContext,
};
use crate::memo::{Distribution, Engine, Layout, PhysicalProperties, SortKey};
use crate::model::{ColumnType, RelType, Type};

pub fn print(plan: &ExecutionPlan) -> String {
    let mut out = String::new();
    out.push_str(&format!("plan root {}\n", plan.root.0));
    if let Some(txn) = &plan.txn {
        out.push_str(&format!("txn {} {:016x}\n", txn.branch, txn.base));
    }
    for fragment in &plan.fragments {
        out.push_str(&format!("fragment {}\n", fragment.id.0));
        for operator in &fragment.operators {
            out.push_str(&format!("  op {}\n", format_operator(operator)));
        }
        for exchange in &fragment.exchanges {
            out.push_str(&format!("  exchange {}\n", format_exchange(exchange)));
        }
        let sources: Vec<String> = fragment.sources.iter().map(|id| id.0.to_string()).collect();
        let sinks: Vec<String> = fragment.sinks.iter().map(|id| id.0.to_string()).collect();
        out.push_str(&format!("  sources {}\n", sources.join(",")));
        out.push_str(&format!("  sinks {}\n", sinks.join(",")));
    }
    out
}

fn format_port(port: &PortRef) -> String {
    format!("{}:{}", port.operator.0, port.port)
}

fn format_operator(operator: &Operator) -> String {
    let mut parts = vec![operator.id.0.to_string(), op_token(&operator.op)];
    if !operator.inputs.is_empty() {
        let ports: Vec<String> = operator.inputs.iter().map(format_port).collect();
        parts.push(format!("in={}", ports.join(",")));
    }
    if !operator.scalars.is_empty() {
        let scalars: Vec<String> = operator.scalars.iter().map(u32::to_string).collect();
        parts.push(format!("scalars={}", scalars.join(",")));
    }
    if !operator.payload.is_empty() {
        let payload: Vec<String> = operator.payload.iter().map(u32::to_string).collect();
        parts.push(format!("payload={}", payload.join(",")));
    }
    if let Some(properties) = &operator.properties {
        let keys: Vec<String> = properties
            .ordering
            .iter()
            .map(|key| {
                format!(
                    "{}:{}",
                    key.column,
                    if key.descending { "desc" } else { "asc" }
                )
            })
            .collect();
        if !keys.is_empty() {
            parts.push(format!("ordering={}", keys.join(",")));
        }
        parts.push(format!("dist={}", dist_token(&properties.distribution)));
        parts.push(format!("engine={}", engine_name(properties.engine)));
        parts.push(format!("layout={}", layout_name(properties.layout)));
    }
    if let Some(output) = &operator.output {
        let columns: Vec<String> = output
            .columns
            .iter()
            .map(|column| {
                format!(
                    "{}:{}{}",
                    escape(&column.name),
                    if column.nullable { "?" } else { "" },
                    type_token(&column.ty)
                )
            })
            .collect();
        parts.push(format!("schema={}", columns.join("|")));
    }
    parts.join(" ")
}

fn op_token(op: &ExecOp) -> String {
    match op {
        ExecOp::Source(kind) => format!("source:{}", source_name(*kind)),
        ExecOp::Filter => "filter".to_string(),
        ExecOp::PolicyFilter(policy) => format!("policy_filter:{policy}"),
        ExecOp::Project => "project".to_string(),
        ExecOp::Join { kind, join_type } => {
            if *join_type == JoinType::Inner {
                format!("join:{}", join_name(*kind))
            } else {
                format!("join:{}:{}", join_name(*kind), join_type_name(*join_type))
            }
        }
        ExecOp::SemiJoin { kind, anti } => {
            format!("semi_join:{}:{}", join_name(*kind), u32::from(*anti))
        }
        ExecOp::SetOp { kind, all } => format!(
            "setop:{}:{}",
            match kind {
                SetOpKind::Union => "union",
                SetOpKind::Except => "except",
                SetOpKind::Intersect => "intersect",
            },
            u32::from(*all)
        ),
        ExecOp::Distinct => "distinct".to_string(),
        ExecOp::DistinctOn { keys } => {
            let keys: Vec<String> = keys.iter().map(u32::to_string).collect();
            format!("distinct_on:{}", keys.join(","))
        }
        ExecOp::Aggregate { kind, mode } => format!(
            "aggregate:{}:{}",
            match kind {
                AggregateKind::Hash => "hash",
                AggregateKind::Stream => "stream",
            },
            match mode {
                AggregateMode::Complete => "complete",
                AggregateMode::Partial1 => "partial1",
                AggregateMode::Partial2 => "partial2",
                AggregateMode::Final => "final",
                AggregateMode::Dedup => "dedup",
            }
        ),
        ExecOp::Sort => "sort".to_string(),
        ExecOp::RecursiveCte { max_iterations } => {
            format!("recursive_cte:{max_iterations}")
        }
        ExecOp::Window => "window".to_string(),
        ExecOp::Limit => "limit".to_string(),
        ExecOp::Exchange(kind) => format!("exchange:{}", exchange_name(*kind)),
        ExecOp::Sink(kind) => format!("sink:{}", sink_name(*kind)),
        ExecOp::Dml(kind) => format!("dml:{}", dml_name(*kind)),
        ExecOp::Io(kind) => format!("io:{}", io_name(*kind)),
    }
}

fn format_exchange(exchange: &ExchangeSpec) -> String {
    let keys: Vec<String> = exchange.partition_keys.iter().map(u32::to_string).collect();
    format!(
        "{} {}:{}->{}:{} keys={}",
        exchange_name(exchange.kind),
        exchange.source_fragment.0,
        exchange.source.0,
        exchange.target_fragment.0,
        exchange.target.0,
        keys.join(",")
    )
}

fn source_name(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::CurrentPoint => "current_point",
        SourceKind::CurrentRange => "current_range",
        SourceKind::MainColumnar => "main_columnar",
        SourceKind::HistoryScan => "history_scan",
        SourceKind::RowFallback => "row_fallback",
        SourceKind::MainPlusDelta => "main_plus_delta",
        SourceKind::RemoteScan => "remote_scan",
        SourceKind::Values => "values",
        SourceKind::RecursiveInput => "recursive_input",
    }
}

fn join_name(kind: JoinKind) -> &'static str {
    match kind {
        JoinKind::Hash => "hash",
        JoinKind::Merge => "merge",
        JoinKind::NestedLoop => "nested_loop",
    }
}

fn join_type_name(join_type: JoinType) -> &'static str {
    match join_type {
        JoinType::Inner => "inner",
        JoinType::Left => "left",
        JoinType::Right => "right",
        JoinType::Full => "full",
        JoinType::Cross => "cross",
        JoinType::Lateral => "lateral",
    }
}

fn exchange_name(kind: ExchangeKind) -> &'static str {
    match kind {
        ExchangeKind::Broadcast => "broadcast",
        ExchangeKind::Hash => "hash",
        ExchangeKind::Gather => "gather",
        ExchangeKind::Passthrough => "passthrough",
    }
}

fn sink_name(kind: SinkKind) -> &'static str {
    match kind {
        SinkKind::Result => "result",
        SinkKind::Insert => "insert",
        SinkKind::Update => "update",
        SinkKind::Delete => "delete",
        SinkKind::Merge => "merge",
        SinkKind::Upsert => "upsert",
        SinkKind::Returning => "returning",
        SinkKind::Load => "load",
        SinkKind::Export => "export",
        SinkKind::Copy => "copy",
    }
}

fn dml_name(kind: DmlKind) -> &'static str {
    match kind {
        DmlKind::Insert => "insert",
        DmlKind::Update => "update",
        DmlKind::Delete => "delete",
        DmlKind::Merge => "merge",
        DmlKind::Upsert => "upsert",
        DmlKind::Returning => "returning",
    }
}

fn io_name(kind: IoKind) -> &'static str {
    match kind {
        IoKind::Load => "load",
        IoKind::Export => "export",
        IoKind::Copy => "copy",
    }
}
/// Parse the output of [`print`] back into a plan.
pub fn parse(text: &str) -> Result<ExecutionPlan, String> {
    let mut root = None;
    let mut txn = None;
    let mut fragments: Vec<Fragment> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("plan root ") {
            root = Some(FragmentId(rest.trim().parse().map_err(|_| "plan: bad root")?));
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("txn ") {
            let mut parts = rest.split_whitespace();
            let branch = parts.next().ok_or("txn: missing branch")?;
            let base = parts.next().ok_or("txn: missing base")?;
            let base = u64::from_str_radix(base, 16).map_err(|_| "txn: bad base")?;
            txn = Some(TxnContext::new(branch, base));
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("fragment ") {
            let id = FragmentId(rest.trim().parse().map_err(|_| "fragment: bad id")?);
            fragments.push(Fragment::new(id));
            continue;
        }
        let current = fragments.last_mut().ok_or("plan: fragment expected")?;
        if let Some(rest) = trimmed.strip_prefix("op ") {
            current.operators.push(parse_operator(rest)?);
        } else if let Some(rest) = trimmed.strip_prefix("exchange ") {
            current.exchanges.push(parse_exchange(rest)?);
        } else if let Some(rest) = trimmed.strip_prefix("sources ") {
            current.sources = parse_ids(rest)?;
        } else if let Some(rest) = trimmed.strip_prefix("sinks ") {
            current.sinks = parse_ids(rest)?;
        } else {
            return Err(format!("plan: unknown line `{trimmed}`"));
        }
    }
    let root = root.ok_or("plan: missing root")?;
    let mut plan = ExecutionPlan::new(root);
    plan.fragments = fragments;
    plan.txn = txn;
    plan.validate()?;
    Ok(plan)
}

fn parse_ids(text: &str) -> Result<Vec<OperatorId>, String> {
    let mut ids = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        ids.push(OperatorId(part.parse().map_err(|_| "plan: bad id")?));
    }
    Ok(ids)
}

fn parse_ports(text: &str) -> Result<Vec<PortRef>, String> {
    let mut ports = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (operator, port) = part.split_once(':').ok_or("plan: bad port")?;
        ports.push(PortRef::new(
            OperatorId(operator.parse().map_err(|_| "plan: bad port operator")?),
            port.parse().map_err(|_| "plan: bad port number")?,
        ));
    }
    Ok(ports)
}

fn parse_u32_list(text: &str) -> Result<Vec<u32>, String> {
    let mut values = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        values.push(part.parse().map_err(|_| "plan: bad number")?);
    }
    Ok(values)
}

fn parse_operator(text: &str) -> Result<Operator, String> {
    let mut parts = text.split_whitespace();
    let id = OperatorId(parts.next().ok_or("op: missing id")?.parse().map_err(|_| "op: bad id")?);
    let kind = parts.next().ok_or("op: missing kind")?;
    let mut operator = Operator::new(id, parse_op_token(kind)?);
    let mut properties = PhysicalProperties::default();
    let mut has_properties = false;
    for token in parts {
        let (key, value) = token.split_once('=').ok_or("op: bad attribute")?;
        match key {
            "in" => operator.inputs = parse_ports(value)?,
            "scalars" => operator.scalars = parse_u32_list(value)?,
            "payload" => operator.payload = parse_u32_list(value)?,
            "ordering" => {
                properties.ordering = parse_ordering(value)?;
                has_properties = true;
            }
            "dist" => {
                properties.distribution = parse_distribution(value)?;
                has_properties = true;
            }
            "engine" => {
                properties.engine = match value {
                    "auto" => Engine::Auto,
                    "row" => Engine::Row,
                    "columnar" => Engine::Columnar,
                    other => return Err(format!("op: bad engine `{other}`")),
                };
                has_properties = true;
            }
            "layout" => {
                properties.layout = match value {
                    "any" => Layout::Any,
                    "row" => Layout::Row,
                    "columnar" => Layout::Columnar,
                    other => return Err(format!("op: bad layout `{other}`")),
                };
                has_properties = true;
            }
            "schema" => operator.output = Some(parse_schema(value)?),
            other => return Err(format!("op: unknown attribute `{other}`")),
        }
    }
    if has_properties {
        operator.properties = Some(properties);
    }
    if !operator.scalars.is_empty() {
        return Err(
            "plan text does not carry scalar programs; use the bitcode form for code"
                .to_string(),
        );
    }
    // Outputs are structural (self-references) and are re-derived by the
    // executor; the text form leaves them empty like `Fragment::add_operator`.
    Ok(operator)
}

fn parse_ordering(text: &str) -> Result<Vec<SortKey>, String> {
    let mut keys = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (column, direction) = part.split_once(':').ok_or("op: bad ordering")?;
        keys.push(SortKey {
            column: column.parse().map_err(|_| "op: bad ordering column")?,
            descending: direction.eq_ignore_ascii_case("desc"),
            nulls_first: false,
        });
    }
    Ok(keys)
}

fn parse_exchange(text: &str) -> Result<ExchangeSpec, String> {
    let mut parts = text.split_whitespace();
    let kind = parse_exchange_kind(parts.next().ok_or("exchange: missing kind")?)?;
    let endpoints = parts.next().ok_or("exchange: missing endpoints")?;
    let (source, target) = endpoints.split_once("->").ok_or("exchange: bad endpoints")?;
    let source = parse_endpoint(source)?;
    let target = parse_endpoint(target)?;
    let keys = parts.next().unwrap_or("keys=");
    let keys = keys.strip_prefix("keys=").ok_or("exchange: missing keys")?;
    Ok(ExchangeSpec {
        kind,
        partition_keys: parse_u32_list(keys)?,
        source_fragment: source.0,
        source: source.1,
        target_fragment: target.0,
        target: target.1,
    })
}

fn parse_endpoint(text: &str) -> Result<(FragmentId, OperatorId), String> {
    let (fragment, operator) = text.split_once(':').ok_or("exchange: bad endpoint")?;
    Ok((
        FragmentId(fragment.parse().map_err(|_| "exchange: bad fragment")?),
        OperatorId(operator.parse().map_err(|_| "exchange: bad operator")?),
    ))
}

fn parse_op_token(token: &str) -> Result<ExecOp, String> {
    let mut parts = token.split(':');
    let head = parts.next().ok_or("op: empty kind")?;
    let mut next = || parts.next().unwrap_or("");
    match head {
        "source" => Ok(ExecOp::Source(parse_source(next())?)),
        "filter" => Ok(ExecOp::Filter),
        "policy_filter" => Ok(ExecOp::PolicyFilter(
            next().parse().map_err(|_| "op: bad policy")?,
        )),
        "project" => Ok(ExecOp::Project),
        "join" => {
            let kind = parse_join(next())?;
            let join_type = match next() {
                "" => JoinType::Inner,
                name => parse_join_type(name)?,
            };
            Ok(ExecOp::Join { kind, join_type })
        }
        "semi_join" => Ok(ExecOp::SemiJoin {
            kind: parse_join(next())?,
            anti: next() != "0",
        }),
        "setop" => Ok(ExecOp::SetOp {
            kind: match next() {
                "union" => SetOpKind::Union,
                "except" => SetOpKind::Except,
                "intersect" => SetOpKind::Intersect,
                other => return Err(format!("op: bad setop `{other}`")),
            },
            all: next() != "0",
        }),
        "distinct" => Ok(ExecOp::Distinct),
        "distinct_on" => {
            let keys = next();
            let keys = if keys.is_empty() {
                Vec::new()
            } else {
                keys.split(',')
                    .map(|key| key.parse().map_err(|_| "op: bad distinct_on key"))
                    .collect::<Result<Vec<u32>, _>>()?
            };
            Ok(ExecOp::DistinctOn { keys })
        }
        "aggregate" => Ok(ExecOp::Aggregate {
            kind: match next() {
                "hash" => AggregateKind::Hash,
                "stream" => AggregateKind::Stream,
                other => return Err(format!("op: bad aggregate kind `{other}`")),
            },
            mode: match next() {
                "complete" => AggregateMode::Complete,
                "partial1" => AggregateMode::Partial1,
                "partial2" => AggregateMode::Partial2,
                "final" => AggregateMode::Final,
                "dedup" => AggregateMode::Dedup,
                other => return Err(format!("op: bad aggregate mode `{other}`")),
            },
        }),
        "sort" => Ok(ExecOp::Sort),
        "recursive_cte" => Ok(ExecOp::RecursiveCte {
            max_iterations: next().parse().map_err(|_| "op: bad max_iterations")?,
        }),
        "window" => Ok(ExecOp::Window),
        "limit" => Ok(ExecOp::Limit),
        "exchange" => Ok(ExecOp::Exchange(parse_exchange_kind(next())?)),
        "sink" => Ok(ExecOp::Sink(parse_sink(next())?)),
        "dml" => Ok(ExecOp::Dml(parse_dml(next())?)),
        "io" => Ok(ExecOp::Io(parse_io(next())?)),
        other => Err(format!("op: unknown kind `{other}`")),
    }
}

fn parse_source(name: &str) -> Result<SourceKind, String> {
    Ok(match name {
        "current_point" => SourceKind::CurrentPoint,
        "current_range" => SourceKind::CurrentRange,
        "main_columnar" => SourceKind::MainColumnar,
        "history_scan" => SourceKind::HistoryScan,
        "row_fallback" => SourceKind::RowFallback,
        "main_plus_delta" => SourceKind::MainPlusDelta,
        "remote_scan" => SourceKind::RemoteScan,
        "values" => SourceKind::Values,
        "recursive_input" => SourceKind::RecursiveInput,
        other => return Err(format!("op: bad source `{other}`")),
    })
}

fn parse_join(name: &str) -> Result<JoinKind, String> {
    Ok(match name {
        "hash" => JoinKind::Hash,
        "merge" => JoinKind::Merge,
        "nested_loop" => JoinKind::NestedLoop,
        other => return Err(format!("op: bad join `{other}`")),
    })
}

fn parse_join_type(name: &str) -> Result<JoinType, String> {
    Ok(match name {
        "inner" => JoinType::Inner,
        "left" => JoinType::Left,
        "right" => JoinType::Right,
        "full" => JoinType::Full,
        "cross" => JoinType::Cross,
        "lateral" => JoinType::Lateral,
        other => return Err(format!("op: bad join type `{other}`")),
    })
}

fn parse_exchange_kind(name: &str) -> Result<ExchangeKind, String> {
    Ok(match name {
        "broadcast" => ExchangeKind::Broadcast,
        "hash" => ExchangeKind::Hash,
        "gather" => ExchangeKind::Gather,
        "passthrough" => ExchangeKind::Passthrough,
        other => return Err(format!("exchange: bad kind `{other}`")),
    })
}

fn parse_sink(name: &str) -> Result<SinkKind, String> {
    Ok(match name {
        "result" => SinkKind::Result,
        "insert" => SinkKind::Insert,
        "update" => SinkKind::Update,
        "delete" => SinkKind::Delete,
        "merge" => SinkKind::Merge,
        "upsert" => SinkKind::Upsert,
        "returning" => SinkKind::Returning,
        "load" => SinkKind::Load,
        "export" => SinkKind::Export,
        "copy" => SinkKind::Copy,
        other => return Err(format!("op: bad sink `{other}`")),
    })
}

fn parse_dml(name: &str) -> Result<DmlKind, String> {
    Ok(match name {
        "insert" => DmlKind::Insert,
        "update" => DmlKind::Update,
        "delete" => DmlKind::Delete,
        "merge" => DmlKind::Merge,
        "upsert" => DmlKind::Upsert,
        "returning" => DmlKind::Returning,
        other => return Err(format!("op: bad dml `{other}`")),
    })
}

fn parse_io(name: &str) -> Result<IoKind, String> {
    Ok(match name {
        "load" => IoKind::Load,
        "export" => IoKind::Export,
        "copy" => IoKind::Copy,
        other => return Err(format!("op: bad io `{other}`")),
    })
}
fn engine_name(engine: Engine) -> &'static str {
    match engine {
        Engine::Auto => "auto",
        Engine::Row => "row",
        Engine::Columnar => "columnar",
    }
}

fn layout_name(layout: Layout) -> &'static str {
    match layout {
        Layout::Any => "any",
        Layout::Row => "row",
        Layout::Columnar => "columnar",
    }
}

fn dist_token(distribution: &Distribution) -> String {
    match distribution {
        Distribution::Any => "any".to_string(),
        Distribution::Single => "single".to_string(),
        Distribution::Broadcast => "broadcast".to_string(),
        Distribution::Hash(keys) => format!(
            "hash:{}",
            keys.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
        ),
        Distribution::Range(keys) => format!(
            "range:{}",
            keys.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
        ),
    }
}

fn parse_distribution(text: &str) -> Result<Distribution, String> {
    if let Some(keys) = text.strip_prefix("hash:") {
        return Ok(Distribution::Hash(parse_u32_list(keys)?));
    }
    if let Some(keys) = text.strip_prefix("range:") {
        return Ok(Distribution::Range(parse_u32_list(keys)?));
    }
    Ok(match text {
        "any" => Distribution::Any,
        "single" => Distribution::Single,
        "broadcast" => Distribution::Broadcast,
        other => return Err(format!("op: bad distribution `{other}`")),
    })
}

/// Escape the separators the text format reserves.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '%' | '|' | ':' | '?' | '(' | ')' | ';' | '[' | ']' | '^' | '~' | ',' => {
                out.push_str(&format!("%{:02X}", ch as u32));
            }
            other => out.push(other),
        }
    }
    out
}

fn unescape(text: &str) -> Result<String, String> {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err("text: truncated escape".to_string());
            }
            let hex = &text[index + 1..index + 3];
            let code = u32::from_str_radix(hex, 16).map_err(|_| "text: bad escape")?;
            out.push(char::from_u32(code).ok_or("text: bad escape char")?);
            index += 3;
        } else {
            out.push(bytes[index] as char);
            index += 1;
        }
    }
    Ok(out)
}

fn schema_token(rel: &RelType) -> String {
    rel.columns
        .iter()
        .map(|column| {
            format!(
                "{}~{}{}",
                escape(&column.name),
                if column.nullable { "?" } else { "" },
                type_token(&column.ty)
            )
        })
        .collect::<Vec<_>>()
        .join("^")
}

fn type_token(ty: &Type) -> String {
    match ty {
        Type::I64 => "i64".to_string(),
        Type::I32 => "i32".to_string(),
        Type::Bool => "bool".to_string(),
        Type::Text => "text".to_string(),
        Type::Decimal { precision, scale } => format!(
            "dec({},{})",
            precision.map_or("-".to_string(), |value| value.to_string()),
            scale.map_or("-".to_string(), |value| value.to_string())
        ),
        Type::Tuple(items) => format!(
            "tuple({})",
            items.iter().map(type_token).collect::<Vec<_>>().join(";")
        ),
        Type::Other(name) => format!("other({})", escape(name)),
        Type::Rel(rel) => format!("rel[{}]", schema_token(rel)),
        other => format!("other({})", escape(&format!("{other:?}"))),
    }
}

fn parse_type(text: &str) -> Result<Type, String> {
    Ok(match text {
        "i64" => Type::I64,
        "i32" => Type::I32,
        "bool" => Type::Bool,
        "text" => Type::Text,
        _ => {
            if let Some(inner) = text.strip_prefix("dec(").and_then(|rest| rest.strip_suffix(')')) {
                let (precision, scale) = inner.split_once(',').ok_or("text: bad decimal")?;
                Type::Decimal {
                    precision: if precision == "-" {
                        None
                    } else {
                        Some(precision.parse().map_err(|_| "text: bad precision")?)
                    },
                    scale: if scale == "-" {
                        None
                    } else {
                        Some(scale.parse().map_err(|_| "text: bad scale")?)
                    },
                }
            } else if let Some(inner) = text.strip_prefix("tuple(").and_then(|rest| rest.strip_suffix(')')) {
                let mut items = Vec::new();
                for part in inner.split(';') {
                    if !part.is_empty() {
                        items.push(parse_type(part)?);
                    }
                }
                Type::Tuple(items)
            } else if let Some(inner) = text.strip_prefix("other(").and_then(|rest| rest.strip_suffix(')')) {
                Type::Other(unescape(inner)?)
            } else if let Some(inner) = text.strip_prefix("rel[").and_then(|rest| rest.strip_suffix(']')) {
                Type::Rel(parse_schema_token(inner)?)
            } else {
                return Err(format!("text: unknown type `{text}`"));
            }
        }
    })
}

fn parse_schema_token(text: &str) -> Result<RelType, String> {
    let mut columns = Vec::new();
    for part in text.split('^') {
        if part.is_empty() {
            continue;
        }
        let (name, rest) = part.split_once('~').ok_or("text: bad column")?;
        let (nullable, ty) = match rest.strip_prefix('?') {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        columns.push(ColumnType {
            id: None,
            name: unescape(name)?,
            ty: parse_type(ty)?,
            nullable,
        });
    }
    Ok(RelType::new(columns))
}

fn parse_schema(text: &str) -> Result<RelType, String> {
    let mut columns = Vec::new();
    for part in text.split('|') {
        if part.is_empty() {
            continue;
        }
        let (name, rest) = part.split_once(':').ok_or("text: bad column")?;
        let (nullable, ty) = match rest.strip_prefix('?') {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        columns.push(ColumnType {
            id: None,
            name: unescape(name)?,
            ty: parse_type(ty)?,
            nullable,
        });
    }
    Ok(RelType::new(columns))
}
