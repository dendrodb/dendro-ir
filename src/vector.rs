//! Vectorized join/aggregate/sort and spill (H23).
//!
//! These are batch-at-a-time reference kernels over `Chunk`; the host may back
//! them with Arrow compute kernels.  Results are compared against a row-wise
//! reference in the tests.

use std::collections::HashMap;

use crate::scalar::Value;
use crate::vm::Chunk;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AggKind {
    Count,
    Sum,
    Min,
    Max,
    Avg,
}

fn key_of(row: &[Value], key: usize) -> Result<String, String> {
    row.get(key)
        .map(|value| format!("{value:?}"))
        .ok_or_else(|| format!("vector: key column {key} out of range"))
}

fn as_number(value: &Value) -> Option<f64> {
    match value {
        Value::Int(value) => Some(*value as f64),
        Value::Float(value) => Some(*value),
        Value::Bool(value) => Some(if *value { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// Hash join over batches; output columns are all left columns then all right.
pub fn hash_join(
    left: &[Chunk],
    right: &[Chunk],
    left_key: usize,
    right_key: usize,
) -> Result<Vec<Chunk>, String> {
    let left_width = left.first().map_or(0, Chunk::column_count);
    let right_width = right.first().map_or(0, Chunk::column_count);
    let mut table: HashMap<String, Vec<Vec<Value>>> = HashMap::new();
    for chunk in left {
        for index in 0..chunk.len() {
            let row = chunk.row(index).ok_or("vector: row out of range")?;
            table.entry(key_of(&row, left_key)?).or_default().push(row);
        }
    }
    let mut columns: Vec<Vec<Value>> = vec![Vec::new(); left_width + right_width];
    for chunk in right {
        for index in 0..chunk.len() {
            let row = chunk.row(index).ok_or("vector: row out of range")?;
            if let Some(matches) = table.get(&key_of(&row, right_key)?) {
                for left_row in matches {
                    for column in 0..left_width {
                        columns[column].push(left_row[column].clone());
                    }
                    for column in 0..right_width {
                        columns[left_width + column].push(row[column].clone());
                    }
                }
            }
        }
    }
    Ok(vec![Chunk::new(columns)?])
}

type GroupState = (Vec<Value>, Vec<(f64, u64, Option<Value>)>);

/// Grouped aggregation over batches: keys first, then one column per aggregate.
pub fn aggregate(
    input: &[Chunk],
    keys: &[usize],
    aggregates: &[(AggKind, usize)],
) -> Result<Vec<Chunk>, String> {
    let mut groups: HashMap<String, GroupState> = HashMap::new();
    for chunk in input {
        for index in 0..chunk.len() {
            let row = chunk.row(index).ok_or("vector: row out of range")?;
            let key = keys
                .iter()
                .map(|key| key_of(&row, *key))
                .collect::<Result<Vec<_>, _>>()?
                .join("|");
            let entry = groups.entry(key).or_insert_with(|| {
                let key_values = keys.iter().map(|key| row[*key].clone()).collect();
                (key_values, vec![(0.0, 0, None); aggregates.len()])
            });
            for (slot, (kind, column)) in aggregates.iter().enumerate() {
                let value = row.get(*column).cloned().unwrap_or(Value::Null);
                let state = &mut entry.1[slot];
                state.1 += 1;
                if let Some(number) = as_number(&value) {
                    state.0 += number;
                }
                let extreme = state.2.as_ref().and_then(as_number);
                let number = as_number(&value);
                if *kind == AggKind::Min
                    && extreme.is_none_or(|current| number.is_none_or(|value| value < current))
                {
                    state.2 = Some(value.clone());
                }
                if *kind == AggKind::Max
                    && extreme.is_none_or(|current| number.is_none_or(|value| value > current))
                {
                    state.2 = Some(value);
                }
            }
        }
    }
    let mut columns: Vec<Vec<Value>> = vec![Vec::new(); keys.len() + aggregates.len()];
    for (key_values, states) in groups.into_values() {
        for (index, value) in key_values.into_iter().enumerate() {
            columns[index].push(value);
        }
        for (slot, (kind, _)) in aggregates.iter().enumerate() {
            let (sum, count, extreme) = &states[slot];
            let value = match kind {
                AggKind::Count => Value::Int(*count as i64),
                AggKind::Sum => Value::Float(*sum),
                AggKind::Avg => Value::Float(if *count == 0 { 0.0 } else { sum / *count as f64 }),
                AggKind::Min | AggKind::Max => extreme.clone().unwrap_or(Value::Null),
            };
            columns[keys.len() + slot].push(value);
        }
    }
    Ok(vec![Chunk::new(columns)?])
}

fn sort_key(value: &Value) -> (u8, f64, String) {
    match value {
        Value::Int(value) => (0, *value as f64, String::new()),
        Value::Float(value) => (0, *value, String::new()),
        Value::Bool(value) => (0, if *value { 1.0 } else { 0.0 }, String::new()),
        Value::Text(value) | Value::Json(value) => (1, 0.0, value.clone()),
        Value::Array(value) => (1, 0.0, format!("{value:?}")),
        Value::Null => (2, 0.0, String::new()),
    }
}

/// Stable batch sort on one column.
pub fn sort(input: &[Chunk], key: usize, descending: bool) -> Result<Vec<Chunk>, String> {
    let width = input.first().map_or(0, Chunk::column_count);
    let mut rows: Vec<Vec<Value>> = Vec::new();
    for chunk in input {
        for index in 0..chunk.len() {
            let row = chunk.row(index).ok_or("vector: row out of range")?;
            if key >= row.len() {
                return Err(format!("vector: sort key {key} out of range"));
            }
            rows.push(row);
        }
    }
    rows.sort_by(|left, right| {
        let order = sort_key(&left[key]).partial_cmp(&sort_key(&right[key])).unwrap_or(std::cmp::Ordering::Equal);
        if descending { order.reverse() } else { order }
    });
    let mut columns: Vec<Vec<Value>> = vec![Vec::new(); width];
    for row in rows {
        for (column, value) in row.into_iter().enumerate() {
            columns[column].push(value);
        }
    }
    Ok(vec![Chunk::new(columns)?])
}

/// Keeps at most `limit_rows` in memory; older batches move to spill.
#[derive(Clone, Debug)]
pub struct SpillManager {
    limit_rows: usize,
    live: Vec<Chunk>,
    spilled: Vec<Chunk>,
    live_rows: usize,
    spilled_rows: usize,
}

impl SpillManager {
    pub fn new(limit_rows: usize) -> Self {
        Self {
            limit_rows: limit_rows.max(1),
            live: Vec::new(),
            spilled: Vec::new(),
            live_rows: 0,
            spilled_rows: 0,
        }
    }

    pub fn push(&mut self, chunk: Chunk) {
        self.live_rows += chunk.len();
        self.live.push(chunk);
        if self.live_rows > self.limit_rows {
            self.spilled_rows += self.live_rows;
            self.live_rows = 0;
            self.spilled.append(&mut self.live);
        }
    }

    pub fn spilled_rows(&self) -> usize {
        self.spilled_rows
    }

    /// All batches, spilled first, with their original relative order kept.
    pub fn drain(mut self) -> Vec<Chunk> {
        self.spilled.append(&mut self.live);
        self.spilled
    }
}
