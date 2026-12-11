//! Write-ahead log and checkpoint contract (H21).
//!
//! The host owns fsync; this reference log fixes record order, durable prefix,
//! idempotent replay and a checksummed manifest checkpoint so recovery can be
//! tested without a real disk.

use crate::lifecycle::{Encoding, Segment, SegmentKind, SegmentSet};
use crate::plan_key::fnv1a64;
use crate::scalar::Value;
use crate::storage::MemoryStorage;

#[derive(Clone, Debug, PartialEq)]
pub enum WalRecord {
    Insert {
        table: u32,
        key: i64,
        commit: i64,
        row: Vec<Value>,
    },
    Delete {
        table: u32,
        key: i64,
        commit: i64,
    },
    Commit {
        commit: i64,
    },
}

impl WalRecord {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            WalRecord::Insert {
                table,
                key,
                commit,
                row,
            } => {
                out.push(1);
                out.extend(table.to_le_bytes());
                out.extend(key.to_le_bytes());
                out.extend(commit.to_le_bytes());
                out.extend((row.len() as u32).to_le_bytes());
                for value in row {
                    encode_value(value, &mut out);
                }
            }
            WalRecord::Delete { table, key, commit } => {
                out.push(2);
                out.extend(table.to_le_bytes());
                out.extend(key.to_le_bytes());
                out.extend(commit.to_le_bytes());
            }
            WalRecord::Commit { commit } => {
                out.push(3);
                out.extend(commit.to_le_bytes());
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let mut cursor = 0usize;
        let tag = take(bytes, &mut cursor, 1)?[0];
        match tag {
            1 => {
                let table = u32::from_le_bytes(take(bytes, &mut cursor, 4)?.try_into().map_err(|_| "table")?);
                let key = i64::from_le_bytes(take(bytes, &mut cursor, 8)?.try_into().map_err(|_| "key")?);
                let commit = i64::from_le_bytes(take(bytes, &mut cursor, 8)?.try_into().map_err(|_| "commit")?);
                let count = u32::from_le_bytes(take(bytes, &mut cursor, 4)?.try_into().map_err(|_| "count")?) as usize;
                let mut row = Vec::with_capacity(count);
                for _ in 0..count {
                    row.push(decode_value(bytes, &mut cursor)?);
                }
                Ok(WalRecord::Insert {
                    table,
                    key,
                    commit,
                    row,
                })
            }
            2 => {
                let table = u32::from_le_bytes(take(bytes, &mut cursor, 4)?.try_into().map_err(|_| "table")?);
                let key = i64::from_le_bytes(take(bytes, &mut cursor, 8)?.try_into().map_err(|_| "key")?);
                let commit = i64::from_le_bytes(take(bytes, &mut cursor, 8)?.try_into().map_err(|_| "commit")?);
                Ok(WalRecord::Delete { table, key, commit })
            }
            3 => {
                let commit = i64::from_le_bytes(take(bytes, &mut cursor, 8)?.try_into().map_err(|_| "commit")?);
                Ok(WalRecord::Commit { commit })
            }
            other => Err(format!("wal: unknown record tag {other}")),
        }
    }
}

pub(crate) fn take<'a>(bytes: &'a [u8], cursor: &mut usize, size: usize) -> Result<&'a [u8], String> {
    if *cursor + size > bytes.len() {
        return Err("wal: truncated record".to_string());
    }
    let slice = &bytes[*cursor..*cursor + size];
    *cursor += size;
    Ok(slice)
}

pub(crate) fn encode_value(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Null => out.push(0),
        Value::Bool(value) => {
            out.push(1);
            out.push(u8::from(*value));
        }
        Value::Int(value) => {
            out.push(2);
            out.extend(value.to_le_bytes());
        }
        Value::Float(value) => {
            out.push(3);
            out.extend(value.to_le_bytes());
        }
        Value::Text(value) => {
            out.push(4);
            out.extend((value.len() as u32).to_le_bytes());
            out.extend(value.as_bytes());
        }
        Value::Json(value) => {
            out.push(5);
            out.extend((value.len() as u32).to_le_bytes());
            out.extend(value.as_bytes());
        }
        Value::Array(values) => {
            out.push(6);
            out.extend((values.len() as u32).to_le_bytes());
            for value in values {
                encode_value(value, out);
            }
        }
    }
}

pub(crate) fn decode_value(bytes: &[u8], cursor: &mut usize) -> Result<Value, String> {
    let tag = take(bytes, cursor, 1)?[0];
    match tag {
        0 => Ok(Value::Null),
        1 => Ok(Value::Bool(take(bytes, cursor, 1)?[0] != 0)),
        2 => Ok(Value::Int(i64::from_le_bytes(
            take(bytes, cursor, 8)?.try_into().map_err(|_| "int")?,
        ))),
        3 => Ok(Value::Float(f64::from_le_bytes(
            take(bytes, cursor, 8)?.try_into().map_err(|_| "float")?,
        ))),
        4 => {
            let len = u32::from_le_bytes(take(bytes, cursor, 4)?.try_into().map_err(|_| "len")?) as usize;
            let text = take(bytes, cursor, len)?;
            String::from_utf8(text.to_vec())
                .map(Value::Text)
                .map_err(|_| "wal: invalid utf8".to_string())
        }
        5 => {
            let len = u32::from_le_bytes(take(bytes, cursor, 4)?.try_into().map_err(|_| "len")?) as usize;
            let text = take(bytes, cursor, len)?;
            String::from_utf8(text.to_vec())
                .map(Value::Json)
                .map_err(|_| "wal: invalid utf8".to_string())
        }
        6 => {
            let count = u32::from_le_bytes(take(bytes, cursor, 4)?.try_into().map_err(|_| "len")?) as usize;
            let mut values = Vec::with_capacity(count);
            for _ in 0..count {
                values.push(decode_value(bytes, cursor)?);
            }
            Ok(Value::Array(values))
        }
        other => Err(format!("wal: unknown value tag {other}")),
    }
}

#[derive(Clone, Debug, Default)]
pub struct WriteAheadLog {
    records: Vec<WalRecord>,
    durable: usize,
}

impl WriteAheadLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a record and return its 1-based LSN.
    pub fn append(&mut self, record: WalRecord) -> u64 {
        self.records.push(record);
        self.records.len() as u64
    }

    /// Mark every record appended so far durable.
    pub fn sync(&mut self) {
        self.durable = self.records.len();
    }

    /// Drop records that were never synced (simulates a crash).
    pub fn lose_undurable(&mut self) -> usize {
        let lost = self.records.len() - self.durable;
        self.records.truncate(self.durable);
        lost
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn durable(&self) -> usize {
        self.durable
    }

    pub fn records(&self) -> &[WalRecord] {
        &self.records
    }

    /// Replay records with LSN greater than `after`; returns the new LSN.
    pub fn replay_into(&self, storage: &mut MemoryStorage, after: u64) -> u64 {
        let mut lsn = after;
        for record in self.records.iter().skip(after as usize) {
            match record {
                WalRecord::Insert {
                    table,
                    key,
                    commit,
                    row,
                } => storage.insert(*table, *key, *commit, row.clone()),
                WalRecord::Delete { table, key, commit } => storage.delete(*table, *key, *commit),
                WalRecord::Commit { .. } => {}
            }
            lsn += 1;
        }
        lsn
    }
}

/// Checksummed durable state: the commit, WAL position and segment manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageCheckpoint {
    pub commit: i64,
    pub wal_lsn: u64,
    pub manifest: SegmentSet,
}

impl StorageCheckpoint {
    pub fn new(commit: i64, wal_lsn: u64, manifest: SegmentSet) -> Self {
        Self {
            commit,
            wal_lsn,
            manifest,
        }
    }

    /// Encode as: payload length-derived fields + trailing FNV checksum.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(self.commit.to_le_bytes());
        bytes.extend(self.wal_lsn.to_le_bytes());
        bytes.extend((self.manifest.len() as u32).to_le_bytes());
        for segment in self.manifest.segments() {
            bytes.extend(segment.id.to_le_bytes());
            bytes.push(match segment.kind {
                SegmentKind::Main => 0,
                SegmentKind::Delta => 1,
            });
            bytes.extend(segment.rows.to_le_bytes());
            bytes.extend(segment.min_commit.to_le_bytes());
            bytes.extend(segment.max_commit.to_le_bytes());
            bytes.push(match segment.encoding {
                Encoding::Plain => 0,
                Encoding::Dictionary => 1,
                Encoding::Rle => 2,
            });
            bytes.extend(segment.checksum.to_le_bytes());
        }
        let checksum = fnv1a64(&bytes);
        bytes.extend(checksum.to_le_bytes());
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 8 {
            return Err("checkpoint: truncated".to_string());
        }
        let split = bytes.len() - 8;
        let (payload, checksum) = bytes.split_at(split);
        let expected = u64::from_le_bytes(checksum.try_into().map_err(|_| "checksum")?);
        if fnv1a64(payload) != expected {
            return Err("checkpoint: checksum mismatch".to_string());
        }
        let mut cursor = 0usize;
        let mut take = |size: usize| -> Result<&[u8], String> {
            if cursor + size > payload.len() {
                return Err("checkpoint: truncated payload".to_string());
            }
            let slice = &payload[cursor..cursor + size];
            cursor += size;
            Ok(slice)
        };
        let commit = i64::from_le_bytes(take(8)?.try_into().map_err(|_| "commit")?);
        let wal_lsn = u64::from_le_bytes(take(8)?.try_into().map_err(|_| "lsn")?);
        let count = u32::from_le_bytes(take(4)?.try_into().map_err(|_| "count")?) as usize;
        let mut manifest = SegmentSet::new();
        for _ in 0..count {
            let id = u64::from_le_bytes(take(8)?.try_into().map_err(|_| "id")?);
            let kind = match take(1)?[0] {
                0 => SegmentKind::Main,
                1 => SegmentKind::Delta,
                _ => return Err("checkpoint: unknown segment kind".to_string()),
            };
            let rows = u64::from_le_bytes(take(8)?.try_into().map_err(|_| "rows")?);
            let min_commit = i64::from_le_bytes(take(8)?.try_into().map_err(|_| "min")?);
            let max_commit = i64::from_le_bytes(take(8)?.try_into().map_err(|_| "max")?);
            let encoding = match take(1)?[0] {
                0 => Encoding::Plain,
                1 => Encoding::Dictionary,
                2 => Encoding::Rle,
                _ => return Err("checkpoint: unknown encoding".to_string()),
            };
            let checksum = u64::from_le_bytes(take(8)?.try_into().map_err(|_| "sum")?);
            manifest.insert(Segment::new(
                id,
                kind,
                rows,
                min_commit,
                max_commit,
                encoding,
                checksum,
            ));
        }
        Ok(Self {
            commit,
            wal_lsn,
            manifest,
        })
    }
}
