//! Wire-protocol contract (H30): prepared statements, cursors, CDC and
//! external table projection mapping.

use std::collections::BTreeMap;

use crate::meta::SqlType;
use crate::scalar::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedStatement {
    pub id: u64,
    pub sql: String,
    pub param_count: usize,
    /// Parameter type OIDs supplied by Parse (0 = unspecified).
    pub param_oids: Vec<u32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cursor {
    rows: Vec<Vec<Value>>,
    position: usize,
}

impl Cursor {
    pub fn new(rows: Vec<Vec<Value>>) -> Self {
        Self { rows, position: 0 }
    }

    pub fn fetch(&mut self, count: usize) -> Vec<Vec<Value>> {
        let end = (self.position + count).min(self.rows.len());
        let page = self.rows[self.position..end].to_vec();
        self.position = end;
        page
    }

    pub fn remaining(&self) -> usize {
        self.rows.len().saturating_sub(self.position)
    }

    pub fn reset(&mut self) {
        self.position = 0;
    }
}

#[derive(Clone, Debug, Default)]
pub struct ProtocolSession {
    next_id: u64,
    prepared: BTreeMap<u64, PreparedStatement>,
}

impl ProtocolSession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn prepare(&mut self, sql: impl Into<String>) -> PreparedStatement {
        self.next_id += 1;
        let sql = sql.into();
        let param_count = if sql.contains('$') {
            sql.split('$')
                .skip(1)
                .filter_map(|part| part.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<usize>().ok())
                .max()
                .unwrap_or(0)
        } else {
            sql.matches('?').count()
        };
        let statement = PreparedStatement {
            id: self.next_id,
            param_count,
            sql,
            param_oids: Vec::new(),
        };
        self.prepared.insert(statement.id, statement.clone());
        statement
    }

    pub fn statement(&self, id: u64) -> Option<&PreparedStatement> {
        self.prepared.get(&id)
    }

    /// Record the parameter type OIDs supplied by Parse.
    pub fn set_param_oids(&mut self, id: u64, oids: Vec<u32>) {
        if let Some(statement) = self.prepared.get_mut(&id) {
            statement.param_oids = oids;
        }
    }

    /// Bind parameters (validated by count) and return a cursor over `rows`.
    pub fn execute(&self, id: u64, params: &[Value], rows: Vec<Vec<Value>>) -> Result<Cursor, String> {
        let statement = self
            .prepared
            .get(&id)
            .ok_or_else(|| format!("protocol: unknown statement {id}"))?;
        if params.len() != statement.param_count {
            return Err(format!(
                "protocol: statement {id} expects {} parameters, got {}",
                statement.param_count,
                params.len()
            ));
        }
        Ok(Cursor::new(rows))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CdcOp {
    Insert,
    Update,
    Delete,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CdcEvent {
    pub offset: u64,
    pub op: CdcOp,
    pub table: String,
    pub key: i64,
    pub before: Option<Vec<Value>>,
    pub after: Option<Vec<Value>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CdcStream {
    events: Vec<CdcEvent>,
    next_offset: u64,
}

impl CdcStream {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append in offset order; duplicates and gaps are rejected.
    pub fn push(&mut self, event: CdcEvent) -> Result<(), String> {
        if event.offset != self.next_offset + 1 {
            return Err(format!(
                "cdc: expected offset {}, got {}",
                self.next_offset + 1,
                event.offset
            ));
        }
        self.next_offset = event.offset;
        self.events.push(event);
        Ok(())
    }

    pub fn next_offset(&self) -> u64 {
        self.next_offset
    }

    /// Events at or after `offset`, in commit order.
    pub fn drain_from(&self, offset: u64) -> Vec<CdcEvent> {
        self.events
            .iter()
            .filter(|event| event.offset >= offset)
            .cloned()
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalTable {
    pub name: String,
    pub columns: Vec<(String, SqlType)>,
}

impl ExternalTable {
    pub fn new(name: impl Into<String>, columns: Vec<(String, SqlType)>) -> Self {
        Self {
            name: name.into(),
            columns,
        }
    }

    /// Map external column names to scan ordinals; unknown names are errors.
    pub fn project(&self, names: &[&str]) -> Result<Vec<usize>, String> {
        names
            .iter()
            .map(|name| {
                self.columns
                    .iter()
                    .position(|(column, _)| column == name)
                    .ok_or_else(|| format!("external table {}: unknown column {name}", self.name))
            })
            .collect()
    }
}
