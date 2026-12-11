//! Arrow-backed chunk boundary.
//!
//! The reference VM uses binary::Chunk (Vec<Vec<Value>>) for correctness.  This
//! module is the transition point to the production Arrow path: convert a
//! reference chunk to a RecordBatch and back, with an optional selection vector.
//! Operators that have a columnar path (filter, sort, slice, hash exchange,
//! window ranking) live here; the Arrow VM falls back to runtime hooks for the
//! rest.

use std::sync::Arc;

use arrow_array::{
    Array, ArrayRef, BooleanArray, Float64Array, Int64Array, NullArray, RecordBatch, StringArray,
};
use arrow_array::UInt32Array;
use arrow_schema::{DataType, Field, Schema};
use arrow_select::concat::concat_batches;
use arrow_select::filter::filter_record_batch;
use arrow_select::take::take;

use crate::scalar::{CompareOp, CompiledFilter, ScalarProgram, Value};
use crate::vm::Chunk;

impl ArrowChunk {
    /// Columnar filter fast path: a simple `column <op> constant` predicate is
    /// evaluated directly on the Arrow array, without materialising Values.
    /// Returns `None` when the program is not that shape or the column type is
    /// not supported, so callers can fall back to the runtime hook.
    pub fn filter_program(&self, program: &ScalarProgram) -> Option<Result<Self, String>> {
        let compiled = program.compile_filter()?;
        Some(self.filter_compiled(&compiled))
    }

    /// Columnar sort by the given keys; the comparator reads typed arrays, not
    /// `Value`s, and materialisation goes through the `take` kernel.
    pub fn sort(&self, keys: &[crate::memo::SortKey]) -> Result<Self, String> {
        if keys.is_empty() {
            return Ok(self.clone());
        }
        let rows = self.batch.num_rows();
        let mut order: Vec<u32> = match self.selection() {
            Some(selection) => selection.to_vec(),
            None => (0..rows as u32).collect(),
        };
        let mut error: Option<String> = None;
        order.sort_by(|left, right| {
            if error.is_some() {
                return std::cmp::Ordering::Equal;
            }
            match compare_rows(&self.batch, *left as usize, *right as usize, keys) {
                Ok(ordering) => ordering,
                Err(message) => {
                    error = Some(message);
                    std::cmp::Ordering::Equal
                }
            }
        });
        if let Some(message) = error {
            return Err(message);
        }
        let indices = UInt32Array::from(order);
        let columns: Vec<ArrayRef> = self
            .batch
            .columns()
            .iter()
            .map(|column| take(column.as_ref(), &indices, None))
            .collect::<Result<_, _>>()
            .map_err(|error| format!("arrow chunk: sort: {error}"))?;
        let batch = RecordBatch::try_new(self.batch.schema(), columns)
            .map_err(|error| format!("arrow chunk: sort: {error}"))?;
        ArrowChunk::new(batch, None)
    }

    /// Sort a whole stream: chunks are concatenated first so the result is a
    /// single globally ordered batch, matching the Value VM.
    pub fn sort_stream(
        chunks: &[ArrowChunk],
        keys: &[crate::memo::SortKey],
    ) -> Result<Self, String> {
        match chunks {
            [] => Err("arrow chunk: cannot sort an empty stream".to_string()),
            [only] => only.sort(keys),
            _ => {
                let batches: Vec<RecordBatch> = chunks.iter().map(|c| c.batch.clone()).collect();
                let schema = batches[0].schema();
                let merged = concat_batches(&schema, &batches)
                    .map_err(|error| format!("arrow chunk: concat: {error}"))?;
                ArrowChunk::new(merged, None)?.sort(keys)
            }
        }
    }

    /// Row-wise slice, used by LIMIT/OFFSET over a columnar chunk.
    pub fn slice(&self, offset: usize, length: usize) -> Result<Self, String> {
        let rows = self.batch.num_rows();
        if offset >= rows {
            let batch = self.batch.slice(0, 0);
            return ArrowChunk::new(batch, None);
        }
        let length = length.min(rows - offset);
        let batch = self.batch.slice(offset, length);
        ArrowChunk::new(batch, None)
    }

    /// Gather logical rows by index, through the `take` kernel.
    pub fn take_rows(&self, rows: &[u32]) -> Result<Self, String> {
        let physical: Vec<u32> = match self.selection() {
            Some(selection) => rows
                .iter()
                .map(|row| {
                    selection
                        .get(*row as usize)
                        .copied()
                        .ok_or_else(|| format!("arrow chunk: take row {row} out of range"))
                })
                .collect::<Result<_, _>>()?,
            None => {
                let len = self.batch.num_rows();
                if let Some(bad) = rows.iter().find(|row| **row as usize >= len) {
                    return Err(format!("arrow chunk: take row {bad} out of range"));
                }
                rows.to_vec()
            }
        };
        let indices = UInt32Array::from(physical);
        let columns: Vec<ArrayRef> = self
            .batch
            .columns()
            .iter()
            .map(|column| take(column.as_ref(), &indices, None))
            .collect::<Result<_, _>>()
            .map_err(|error| format!("arrow chunk: take: {error}"))?;
        let batch = RecordBatch::try_new(self.batch.schema(), columns)
            .map_err(|error| format!("arrow chunk: take: {error}"))?;
        ArrowChunk::new(batch, None)
    }

    /// Concatenate chunks with a shared schema; selections are materialised
    /// first so the result carries no selection of its own.
    pub fn concat(chunks: &[ArrowChunk]) -> Result<Self, String> {
        let mut batches = Vec::with_capacity(chunks.len());
        for chunk in chunks {
            match chunk.selection() {
                Some(selection) => batches.push(chunk.take_rows(selection)?.batch),
                None => batches.push(chunk.batch.clone()),
            }
        }
        match batches.as_slice() {
            [] => Err("arrow chunk: cannot concat an empty stream".to_string()),
            [only] => ArrowChunk::new(only.clone(), None),
            _ => {
                let schema = batches[0].schema();
                let merged = concat_batches(&schema, &batches)
                    .map_err(|error| format!("arrow chunk: concat: {error}"))?;
                ArrowChunk::new(merged, None)
            }
        }
    }

    /// FNV-1a over the Debug-encoded key values, byte-for-byte identical to the
    /// reference VM's exchange seed, so a key mixes the same way in both VMs.
    pub fn hash_keys(&self, row: usize, keys: &[usize]) -> Result<u64, String> {
        let physical = self.physical_row(row)?;
        let mut seed = String::new();
        for key in keys {
            let text = match self.batch.columns().get(*key) {
                Some(array) => debug_cell(array, physical)?,
                None => "Null".to_string(),
            };
            seed.push_str(&text);
            seed.push('|');
        }
        Ok(crate::plan_key::fnv1a64(seed.as_bytes()))
    }

    /// Window ranking and aggregate functions via the shared semantics in
    /// crate::window.  Returns None when the payload is not a window spec this
    /// path understands, so callers can fall back to the runtime hook.
    pub fn window(&self, operator: &crate::exec_plan::Operator) -> Option<Result<Self, String>> {
        let spec = match crate::window::WindowSpec::parse(&operator.payload) {
            Ok(spec) => spec,
            Err(_) => return None,
        };
        Some(self.window_spec(&spec))
    }

    fn window_spec(&self, spec: &crate::window::WindowSpec) -> Result<Self, String> {
        let values = self.to_value_chunk()?;
        let computed = crate::window::compute_chunk(&values, spec)?;
        ArrowChunk::from_value_chunk(&computed)
    }

    fn physical_row(&self, row: usize) -> Result<usize, String> {
        match self.selection() {
            Some(selection) => selection
                .get(row)
                .map(|index| *index as usize)
                .ok_or_else(|| format!("arrow chunk: row {row} out of range")),
            None => {
                if row >= self.batch.num_rows() {
                    return Err(format!("arrow chunk: row {row} out of range"));
                }
                Ok(row)
            }
        }
    }

    fn filter_compiled(&self, filter: &CompiledFilter) -> Result<Self, String> {
        let array = self.batch.column(filter.column).clone();
        let mask = build_mask(&array, filter)?;
        let mask = match self.selection() {
            Some(selection) => {
                let mut selected = vec![false; mask.len()];
                for row in selection {
                    if let Some(slot) = selected.get_mut(*row as usize) {
                        *slot = true;
                    }
                }
                let combined: Vec<Option<bool>> = (0..mask.len())
                    .map(|index| Some(mask.value(index) && selected[index]))
                    .collect();
                BooleanArray::from(combined)
            }
            None => mask,
        };
        let batch = filter_record_batch(&self.batch, &mask)
            .map_err(|error| format!("arrow chunk: filter: {error}"))?;
        ArrowChunk::new(batch, None)
    }
}

fn cmp_matches(ordering: std::cmp::Ordering, op: CompareOp) -> bool {
    match op {
        CompareOp::Eq => ordering == std::cmp::Ordering::Equal,
        CompareOp::Ne => ordering != std::cmp::Ordering::Equal,
        CompareOp::Lt => ordering == std::cmp::Ordering::Less,
        CompareOp::Le => ordering != std::cmp::Ordering::Greater,
        CompareOp::Gt => ordering == std::cmp::Ordering::Greater,
        CompareOp::Ge => ordering != std::cmp::Ordering::Less,
    }
}

fn build_mask(array: &ArrayRef, filter: &CompiledFilter) -> Result<BooleanArray, String> {
    // NULL never satisfies a filter, matching SQL three-valued semantics.
    if let (Some(values), Value::Int(constant)) = (
        array.as_any().downcast_ref::<Int64Array>(),
        &filter.constant,
    ) {
        let keep: Vec<Option<bool>> = (0..values.len())
            .map(|index| {
                Some(if values.is_null(index) {
                    false
                } else {
                    cmp_matches(values.value(index).cmp(constant), filter.op)
                })
            })
            .collect();
        return Ok(BooleanArray::from(keep));
    }

    if let (Some(values), constant) = (
        array.as_any().downcast_ref::<Float64Array>(),
        &filter.constant,
    ) {
        let constant = match constant {
            Value::Float(value) => *value,
            Value::Int(value) => *value as f64,
            _ => return Err("arrow chunk: filter constant type mismatch".to_string()),
        };
        let keep: Vec<Option<bool>> = (0..values.len())
            .map(|index| {
                Some(if values.is_null(index) {
                    false
                } else {
                    cmp_matches(
                        values
                            .value(index)
                            .partial_cmp(&constant)
                            .unwrap_or(std::cmp::Ordering::Equal),
                        filter.op,
                    )
                })
            })
            .collect();
        return Ok(BooleanArray::from(keep));
    }

    if let (Some(values), Value::Text(constant)) = (
        array.as_any().downcast_ref::<StringArray>(),
        &filter.constant,
    ) {
        let keep: Vec<Option<bool>> = (0..values.len())
            .map(|index| {
                Some(if values.is_null(index) {
                    false
                } else {
                    cmp_matches(values.value(index).cmp(constant.as_str()), filter.op)
                })
            })
            .collect();
        return Ok(BooleanArray::from(keep));
    }

    if let (Some(values), Value::Bool(constant)) = (
        array.as_any().downcast_ref::<BooleanArray>(),
        &filter.constant,
    ) {
        let keep: Vec<Option<bool>> = (0..values.len())
            .map(|index| {
                Some(if values.is_null(index) {
                    false
                } else {
                    cmp_matches(values.value(index).cmp(constant), filter.op)
                })
            })
            .collect();
        return Ok(BooleanArray::from(keep));
    }

    Err(format!(
        "arrow chunk: no columnar filter for {:?} against {:?}",
        array.data_type(),
        filter.constant
    ))
}

enum SortValue {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
    Bool(bool),
}

fn sort_value(array: &ArrayRef, row: usize) -> SortValue {
    if array.is_null(row) {
        return SortValue::Null;
    }
    if let Some(values) = array.as_any().downcast_ref::<Int64Array>() {
        return SortValue::Int(values.value(row));
    }
    if let Some(values) = array.as_any().downcast_ref::<Float64Array>() {
        return SortValue::Float(values.value(row));
    }
    if let Some(values) = array.as_any().downcast_ref::<StringArray>() {
        return SortValue::Text(values.value(row).to_string());
    }
    if let Some(values) = array.as_any().downcast_ref::<BooleanArray>() {
        return SortValue::Bool(values.value(row));
    }
    SortValue::Null
}

fn compare_rows(
    batch: &RecordBatch,
    left: usize,
    right: usize,
    keys: &[crate::memo::SortKey],
) -> Result<std::cmp::Ordering, String> {
    for key in keys {
        let array = batch.column(key.column as usize);
        let left_value = sort_value(array, left);
        let right_value = sort_value(array, right);
        // NULLS FIRST/LAST is absolute: direction only reverses non-NULL values.
        let ordering = match (&left_value, &right_value) {
            (SortValue::Null, SortValue::Null) => std::cmp::Ordering::Equal,
            (SortValue::Null, _) => {
                if key.nulls_first {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                }
            }
            (_, SortValue::Null) => {
                if key.nulls_first {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Less
                }
            }
            (SortValue::Int(a), SortValue::Int(b)) => {
                let ordering = a.cmp(b);
                if key.descending {
                    ordering.reverse()
                } else {
                    ordering
                }
            }
            (SortValue::Float(a), SortValue::Float(b)) => {
                let ordering = a.total_cmp(b);
                if key.descending {
                    ordering.reverse()
                } else {
                    ordering
                }
            }
            (SortValue::Text(a), SortValue::Text(b)) => {
                let ordering = a.cmp(b);
                if key.descending {
                    ordering.reverse()
                } else {
                    ordering
                }
            }
            (SortValue::Bool(a), SortValue::Bool(b)) => {
                let ordering = a.cmp(b);
                if key.descending {
                    ordering.reverse()
                } else {
                    ordering
                }
            }
            _ => return Err("arrow chunk: sort keys have mixed types".to_string()),
        };
        if ordering != std::cmp::Ordering::Equal {
            return Ok(ordering);
        }
    }
    Ok(std::cmp::Ordering::Equal)
}

#[derive(Clone, Debug)]
pub struct ArrowChunk {
    batch: RecordBatch,
    selection: Option<Vec<u32>>,
}

impl ArrowChunk {
    pub fn new(batch: RecordBatch, selection: Option<Vec<u32>>) -> Result<Self, String> {
        if let Some(selection) = &selection {
            if selection
                .iter()
                .any(|index| *index as usize >= batch.num_rows())
            {
                return Err("arrow chunk: selection out of range".to_string());
            }
        }
        Ok(Self { batch, selection })
    }

    pub fn from_value_chunk(chunk: &Chunk) -> Result<Self, String> {
        let mut fields = Vec::with_capacity(chunk.column_count());
        let mut arrays: Vec<ArrayRef> = Vec::with_capacity(chunk.column_count());
        for index in 0..chunk.column_count() {
            let column = chunk
                .column(index)
                .ok_or_else(|| format!("arrow chunk: missing column {index}"))?;
            let ty = infer_type(column)?;
            fields.push(Field::new(format!("c{index}"), ty.clone(), true));
            arrays.push(to_array(column, ty)?);
        }
        let schema = Arc::new(Schema::new(fields));
        let batch = RecordBatch::try_new(schema, arrays)
            .map_err(|error| format!("arrow chunk: {error}"))?;
        Ok(Self {
            batch,
            selection: None,
        })
    }

    pub fn batch(&self) -> &RecordBatch {
        &self.batch
    }

    pub fn selection(&self) -> Option<&[u32]> {
        self.selection.as_deref()
    }

    pub fn len(&self) -> usize {
        self.selection
            .as_ref()
            .map_or(self.batch.num_rows(), Vec::len)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn to_value_chunk(&self) -> Result<Chunk, String> {
        let indices: Vec<usize> = match &self.selection {
            Some(selection) => selection.iter().map(|index| *index as usize).collect(),
            None => (0..self.batch.num_rows()).collect(),
        };
        let mut columns = Vec::with_capacity(self.batch.num_columns());
        for (column_index, array) in self.batch.columns().iter().enumerate() {
            columns.push(
                column_to_values(array, &indices)
                    .map_err(|error| format!("arrow chunk: column {column_index}: {error}"))?,
            );
        }
        Chunk::new(columns)
    }
}

fn infer_type(column: &[Value]) -> Result<DataType, String> {
    let mut ty: Option<DataType> = None;
    for value in column {
        let next = match value {
            Value::Null => continue,
            Value::Bool(_) => DataType::Boolean,
            Value::Int(_) => DataType::Int64,
            Value::Float(_) => DataType::Float64,
            Value::Text(_) | Value::Json(_) => DataType::Utf8,
            Value::Array(_) => {
                return Err("arrow chunk: array values are not columnar yet".to_string())
            }
        };
        match &ty {
            Some(existing) if existing != &next => {
                return Err("arrow chunk: mixed column types".to_string());
            }
            None => ty = Some(next),
            _ => {}
        }
    }
    Ok(ty.unwrap_or(DataType::Null))
}

fn to_array(column: &[Value], ty: DataType) -> Result<ArrayRef, String> {
    let array: ArrayRef = match ty {
        DataType::Boolean => Arc::new(BooleanArray::from(
            column
                .iter()
                .map(|value| match value {
                    Value::Bool(value) => Some(*value),
                    Value::Null => None,
                    _ => None,
                })
                .collect::<Vec<_>>(),
        )),
        DataType::Int64 => Arc::new(Int64Array::from(
            column
                .iter()
                .map(|value| match value {
                    Value::Int(value) => Some(*value),
                    Value::Null => None,
                    _ => None,
                })
                .collect::<Vec<_>>(),
        )),
        DataType::Float64 => Arc::new(Float64Array::from(
            column
                .iter()
                .map(|value| match value {
                    Value::Float(value) => Some(*value),
                    Value::Null => None,
                    _ => None,
                })
                .collect::<Vec<_>>(),
        )),
        DataType::Utf8 => {
            let values: Vec<Option<&str>> = column
                .iter()
                .map(|value| match value {
                    Value::Text(value) | Value::Json(value) => Some(value.as_str()),
                    _ => None,
                })
                .collect();
            Arc::new(StringArray::from(values))
        }
        DataType::Null => Arc::new(NullArray::new(column.len())),
        other => return Err(format!("arrow chunk: unsupported type {other:?}")),
    };
    Ok(array)
}

fn column_to_values(array: &ArrayRef, indices: &[usize]) -> Result<Vec<Value>, String> {
    if array.data_type() == &DataType::Null {
        return Ok(vec![Value::Null; indices.len()]);
    }
    if let Some(array) = array.as_any().downcast_ref::<BooleanArray>() {
        return Ok(indices
            .iter()
            .map(|index| {
                if array.is_null(*index) {
                    Value::Null
                } else {
                    Value::Bool(array.value(*index))
                }
            })
            .collect());
    }
    if let Some(array) = array.as_any().downcast_ref::<Int64Array>() {
        return Ok(indices
            .iter()
            .map(|index| {
                if array.is_null(*index) {
                    Value::Null
                } else {
                    Value::Int(array.value(*index))
                }
            })
            .collect());
    }
    if let Some(array) = array.as_any().downcast_ref::<Float64Array>() {
        return Ok(indices
            .iter()
            .map(|index| {
                if array.is_null(*index) {
                    Value::Null
                } else {
                    Value::Float(array.value(*index))
                }
            })
            .collect());
    }
    if let Some(array) = array.as_any().downcast_ref::<StringArray>() {
        return Ok(indices
            .iter()
            .map(|index| {
                if array.is_null(*index) {
                    Value::Null
                } else {
                    Value::Text(array.value(*index).to_string())
                }
            })
            .collect());
    }
    Err(format!("unsupported Arrow type {:?}", array.data_type()))
}

/// Debug form of one cell, matching `Value`'s derived Debug so the exchange
/// seed agrees with the reference VM.
fn debug_cell(array: &ArrayRef, row: usize) -> Result<String, String> {
    if array.is_null(row) {
        return Ok("Null".to_string());
    }
    if let Some(values) = array.as_any().downcast_ref::<Int64Array>() {
        return Ok(format!("Int({})", values.value(row)));
    }
    if let Some(values) = array.as_any().downcast_ref::<Float64Array>() {
        return Ok(format!("Float({:?})", values.value(row)));
    }
    if let Some(values) = array.as_any().downcast_ref::<StringArray>() {
        return Ok(format!("Text({:?})", values.value(row)));
    }
    if let Some(values) = array.as_any().downcast_ref::<BooleanArray>() {
        return Ok(format!("Bool({})", values.value(row)));
    }
    Err(format!(
        "arrow chunk: cannot hash key of type {:?}",
        array.data_type()
    ))
}

