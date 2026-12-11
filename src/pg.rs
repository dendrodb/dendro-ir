//! PostgreSQL v3 wire contract (H36): frontend codec and session state machine.
//!
//! Phase 1 supports startup, simple Query, extended Parse/Bind/Execute/Sync and
//! text-format rows.  TCP/TLS and the planner binding remain host-owned.

use std::collections::BTreeMap;

use crate::auth::{AuthMethod, AuthStore};
use crate::scram::ScramServer;
use crate::meta::SqlType;
use crate::protocol::ProtocolSession;

/// Text-format result rows returned by a gateway handler.
pub type PgRows = Vec<Vec<Option<String>>>;

pub const OID_BOOL: u32 = 16;
pub const OID_INT8: u32 = 20;
pub const OID_INT2: u32 = 21;
pub const OID_INT4: u32 = 23;
pub const OID_BYTEA: u32 = 17;
pub const OID_TEXT: u32 = 25;
pub const OID_FLOAT4: u32 = 700;
pub const OID_FLOAT8: u32 = 701;
pub const OID_TIMESTAMP: u32 = 1114;
pub const OID_TIMESTAMPTZ: u32 = 1184;
pub const OID_NUMERIC: u32 = 1700;
pub const OID_UUID: u32 = 2950;

pub fn oid_for(ty: &SqlType) -> u32 {
    match ty {
        SqlType::Bool => OID_BOOL,
        SqlType::Int { bits: 16, .. } => OID_INT2,
        SqlType::Int { bits: 32, .. } => OID_INT4,
        SqlType::Int { .. } => OID_INT8,
        SqlType::Text { .. } | SqlType::Enum { .. } => OID_TEXT,
        SqlType::Decimal { .. } => OID_NUMERIC,
        SqlType::Timestamp { instant: true, .. } => OID_TIMESTAMPTZ,
        SqlType::Timestamp { .. } => OID_TIMESTAMP,
        SqlType::Uuid => OID_UUID,
        _ => OID_TEXT,
    }
}

pub fn encode_binary(oid: u32, text: &str) -> Option<Vec<u8>> {
    match oid {
        OID_INT2 => text.parse::<i16>().ok().map(|value| value.to_be_bytes().to_vec()),
        OID_INT4 => text.parse::<i32>().ok().map(|value| value.to_be_bytes().to_vec()),
        OID_INT8 => text.parse::<i64>().ok().map(|value| value.to_be_bytes().to_vec()),
        OID_BOOL => match text {
            "t" | "true" | "1" => Some(vec![1]),
            "f" | "false" | "0" => Some(vec![0]),
            _ => None,
        },
        OID_TEXT => Some(text.as_bytes().to_vec()),
        _ => None,
    }
}

fn decode_numeric(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() < 8 {
        return Err(format!("pg: binary numeric header must be 8 bytes, got {}", bytes.len()));
    }
    let read_i16 = |offset: usize| i16::from_be_bytes([bytes[offset], bytes[offset + 1]]);
    let ndigits = read_i16(0);
    let weight = read_i16(2);
    let sign = u16::from_be_bytes([bytes[4], bytes[5]]);
    let dscale = read_i16(6);
    if ndigits < 0 || weight < -1 || dscale < 0 {
        return Err("pg: invalid binary numeric header".to_string());
    }
    let needed = 8 + 2 * ndigits as usize;
    if bytes.len() != needed {
        return Err(format!(
            "pg: binary numeric expects {needed} bytes, got {}",
            bytes.len()
        ));
    }
    match sign {
        0xC000 => return Ok("NaN".to_string()),
        0xD000 => return Ok("Infinity".to_string()),
        0xF000 => return Ok("-Infinity".to_string()),
        0x0000 | 0x4000 => {}
        other => return Err(format!("pg: unsupported numeric sign {other:#x}")),
    }
    let digits: Vec<i16> = (0..ndigits as usize)
        .map(|index| i16::from_be_bytes([bytes[8 + index * 2], bytes[9 + index * 2]]))
        .collect();
    let mut out = String::new();
    if sign == 0x4000 {
        out.push('-');
    }
    if weight < 0 {
        out.push('0');
    } else {
        for group in 0..=weight as usize {
            let digit = digits.get(group).copied().unwrap_or(0);
            if group == 0 {
                out.push_str(&digit.to_string());
            } else {
                out.push_str(&format!("{digit:04}"));
            }
        }
    }
    if dscale > 0 {
        let mut fraction = String::new();
        let mut group = weight as i32 + 1;
        while fraction.len() < dscale as usize {
            let digit = if group >= 0 {
                digits.get(group as usize).copied().unwrap_or(0)
            } else {
                0
            };
            fraction.push_str(&format!("{digit:04}"));
            group += 1;
        }
        fraction.truncate(dscale as usize);
        out.push('.');
        out.push_str(&fraction);
    }
    Ok(out)
}

/// PostgreSQL timestamps count microseconds from 2000-01-01.
fn format_timestamp(micros: i64, with_tz: bool) -> Result<String, String> {
    const UNIX_EPOCH_OFFSET: i64 = 946_684_800_000_000;
    let total = micros
        .checked_add(UNIX_EPOCH_OFFSET)
        .ok_or_else(|| "pg: timestamp out of range".to_string())?;
    let day = 86_400_000_000i64;
    let mut days = total.div_euclid(day);
    let mut rem = total.rem_euclid(day);
    // Howard Hinnant's civil_from_days.
    days += 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let secs = rem / 1_000_000;
    rem %= 1_000_000;
    let hour = secs / 3600;
    let minute = (secs % 3600) / 60;
    let second = secs % 60;
    Ok(format!(
        "{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{rem:06}{}",
        if with_tz { "Z" } else { "" }
    ))
}

/// Decode one binary-format Bind parameter into its text representation.
/// `08P01` callers map any `Err` to protocol violation.
pub fn decode_binary_param(oid: u32, bytes: &[u8]) -> Result<String, String> {
    fn fixed<const N: usize>(bytes: &[u8], name: &str) -> Result<[u8; N], String> {
        bytes
            .try_into()
            .map_err(|_| format!("pg: binary {name} must be {N} bytes, got {}", bytes.len()))
    }
    match oid {
        OID_BOOL => match bytes {
            [0] => Ok("f".to_string()),
            [1] => Ok("t".to_string()),
            _ => Err(format!("pg: binary bool must be 1 byte 0/1, got {bytes:?}")),
        },
        OID_INT2 => Ok(i16::from_be_bytes(fixed::<2>(bytes, "int2")?).to_string()),
        OID_INT4 => Ok(i32::from_be_bytes(fixed::<4>(bytes, "int4")?).to_string()),
        OID_INT8 => Ok(i64::from_be_bytes(fixed::<8>(bytes, "int8")?).to_string()),
        OID_FLOAT4 => Ok(f32::from_bits(u32::from_be_bytes(fixed::<4>(bytes, "float4")?))
            .to_string()),
        OID_FLOAT8 => Ok(f64::from_bits(u64::from_be_bytes(fixed::<8>(bytes, "float8")?))
            .to_string()),
        OID_TEXT => String::from_utf8(bytes.to_vec())
            .map_err(|error| format!("pg: binary text is not UTF-8: {error}")),
        OID_BYTEA => {
            let mut out = String::from("\\x");
            for byte in bytes {
                out.push_str(&format!("{byte:02x}"));
            }
            Ok(out)
        }
        OID_TIMESTAMP => {
            let micros = i64::from_be_bytes(fixed::<8>(bytes, "timestamp")?);
            format_timestamp(micros, false)
        }
        OID_TIMESTAMPTZ => {
            let micros = i64::from_be_bytes(fixed::<8>(bytes, "timestamp")?);
            format_timestamp(micros, true)
        }
        OID_UUID => {
            let bytes = fixed::<16>(bytes, "uuid")?;
            Ok(format!(
                "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
            ))
        }
        OID_NUMERIC => decode_numeric(bytes),
        other => Err(format!("pg: binary parameter type {other} is not supported")),
    }
}

/// Bind one parameter to a scalar value using the statement's parameter OID.
pub fn bind_value(param: &PgParam, oid: u32) -> Result<crate::scalar::Value, String> {
    use crate::scalar::Value;
    fn text_value(oid: u32, text: &str) -> Result<Value, String> {
        match oid {
            OID_BOOL => match text {
                "t" | "true" | "1" => Ok(Value::Bool(true)),
                "f" | "false" | "0" => Ok(Value::Bool(false)),
                _ => Err(format!("pg: invalid bool parameter `{text}`")),
            },
            OID_INT2 | OID_INT4 | OID_INT8 => text
                .parse::<i64>()
                .map(Value::Int)
                .map_err(|_| format!("pg: invalid integer parameter `{text}`")),
            OID_FLOAT4 | OID_FLOAT8 => text
                .parse::<f64>()
                .map(Value::Float)
                .map_err(|_| format!("pg: invalid float parameter `{text}`")),
            _ => Ok(Value::Text(text.to_string())),
        }
    }
    match param {
        PgParam::Null => Ok(Value::Null),
        PgParam::Text(text) => text_value(oid, text),
        PgParam::Binary(bytes) => {
            if oid == 0 {
                return Err("pg: binary parameter type OID is unspecified".to_string());
            }
            let text = decode_binary_param(oid, bytes)?;
            text_value(oid, &text)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PgField {
    pub name: String,
    pub type_oid: u32,
}

impl PgField {
    pub fn text(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            type_oid: OID_TEXT,
        }
    }

    pub fn binary_value(&self, text: &str) -> Option<Vec<u8>> {
        encode_binary(self.type_oid, text)
    }

    pub fn typed(name: impl Into<String>, ty: &SqlType) -> Self {
        Self {
            name: name.into(),
            type_oid: oid_for(ty),
        }
    }
}

/// One Bind parameter: text format keeps the wire string, binary format keeps
/// the raw bytes.  Typed decoding happens through [`decode_binary_param`] once
/// the statement's parameter OIDs are known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PgParam {
    Null,
    Text(String),
    Binary(Vec<u8>),
}

impl PgParam {
    pub fn is_binary(&self) -> bool {
        matches!(self, Self::Binary(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PgMessage {
    Startup {
        user: String,
        database: String,
    },
    Query(String),
    Parse {
        name: String,
        sql: String,
        param_oids: Vec<u32>,
    },
    Bind {
        portal: String,
        statement: String,
        params: Vec<PgParam>,
        result_format: i16,
    },
    Password(String),
    SaslInitial {
        mechanism: String,
        data: Vec<u8>,
    },
    SaslResponse(Vec<u8>),
    Execute {
        portal: String,
        max_rows: u32,
    },
    Describe {
        kind: u8,
        name: String,
    },
    Close {
        kind: u8,
        name: String,
    },
    Flush,
    Sync,
    Terminate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PgBackend {
    AuthenticationOk,
    AuthenticationCleartextPassword,
    AuthenticationSasl(Vec<String>),
    AuthenticationSaslContinue(Vec<u8>),
    AuthenticationSaslFinal(Vec<u8>),
    ParameterStatus {
        key: String,
        value: String,
    },
    ReadyForQuery(u8),
    ParseComplete,
    BindComplete,
    RowDescription(Vec<PgField>),
    DataRow(Vec<Option<String>>),
    DataRowBinary(Vec<Option<Vec<u8>>>),
    CommandComplete(String),
    EmptyQuery,
    NoData,
    CloseComplete,
    ParameterDescription(Vec<u32>),
    Error {
        code: String,
        message: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SqlState {
    Syntax,
    UndefinedObject,
    InvalidPassword,
    InvalidAuthorization,
    ProtocolViolation,
    UniqueViolation,
    SerializationFailure,
    TooManyConnections,
    Internal,
}

impl SqlState {
    pub fn code(self) -> &'static str {
        match self {
            SqlState::Syntax => "42601",
            SqlState::UndefinedObject => "42704",
            SqlState::InvalidPassword => "28P01",
            SqlState::InvalidAuthorization => "28000",
            SqlState::ProtocolViolation => "08P01",
            SqlState::UniqueViolation => "23505",
            SqlState::SerializationFailure => "40001",
            SqlState::TooManyConnections => "53300",
            SqlState::Internal => "XX000",
        }
    }

    pub fn from_message(message: &str) -> Self {
        let lower = message.to_ascii_lowercase();
        if lower.contains("unique") {
            SqlState::UniqueViolation
        } else if lower.contains("conflict") || lower.contains("serializ") {
            SqlState::SerializationFailure
        } else if lower.contains("quota") || lower.contains("connection") {
            SqlState::TooManyConnections
        } else if lower.contains("unknown") || lower.contains("does not exist") {
            SqlState::UndefinedObject
        } else if lower.contains("parse") || lower.contains("syntax") {
            SqlState::Syntax
        } else {
            SqlState::Internal
        }
    }
}

fn take<'a>(bytes: &'a [u8], cursor: &mut usize, size: usize) -> Result<&'a [u8], String> {
    if *cursor + size > bytes.len() {
        return Err("pg: truncated frame".to_string());
    }
    let slice = &bytes[*cursor..*cursor + size];
    *cursor += size;
    Ok(slice)
}

fn read_i16(bytes: &[u8], cursor: &mut usize) -> Result<i16, String> {
    Ok(i16::from_be_bytes(take(bytes, cursor, 2)?.try_into().map_err(|_| "i16")?))
}

fn read_i32(bytes: &[u8], cursor: &mut usize) -> Result<i32, String> {
    Ok(i32::from_be_bytes(take(bytes, cursor, 4)?.try_into().map_err(|_| "i32")?))
}

fn read_cstr(bytes: &[u8], cursor: &mut usize) -> Result<String, String> {
    let start = *cursor;
    while *cursor < bytes.len() && bytes[*cursor] != 0 {
        *cursor += 1;
    }
    if *cursor >= bytes.len() {
        return Err("pg: unterminated string".to_string());
    }
    let text = String::from_utf8(bytes[start..*cursor].to_vec())
        .map_err(|_| "pg: invalid utf8".to_string())?;
    *cursor += 1;
    Ok(text)
}

/// Decode one frontend message; returns it and the consumed byte count.
pub fn decode_frontend(bytes: &[u8]) -> Result<(PgMessage, usize), String> {
    if bytes.len() < 4 {
        return Err("pg: short message".to_string());
    }
    let length = u32::from_be_bytes(bytes[0..4].try_into().expect("length")) as usize;
    if length >= 8 && bytes.get(4..8) == Some(&[0, 3, 0, 0]) {
        let end = length;
        let mut cursor = 8usize;
        let mut user = String::new();
        let mut database = String::new();
        while cursor + 1 < end {
            let key = read_cstr(&bytes[..end], &mut cursor)?;
            if key.is_empty() {
                break;
            }
            let value = read_cstr(&bytes[..end], &mut cursor)?;
            if key == "user" {
                user = value;
            } else if key == "database" {
                database = value;
            }
        }
        return Ok((PgMessage::Startup { user, database }, end));
    }
    if bytes.len() < 5 {
        return Err("pg: short tagged message".to_string());
    }
    let tag = bytes[0] as char;
    let length = u32::from_be_bytes(bytes[1..5].try_into().expect("length")) as usize;
    let end = 1 + length;
    if end > bytes.len() || length < 4 {
        return Err("pg: bad message length".to_string());
    }
    let payload = &bytes[5..end];
    let mut cursor = 0usize;
    let message = match tag {
        'Q' => PgMessage::Query(read_cstr(payload, &mut cursor)?),
        'P' => {
            let name = read_cstr(payload, &mut cursor)?;
            let sql = read_cstr(payload, &mut cursor)?;
            let count = read_i16(payload, &mut cursor)?.max(0) as usize;
            let mut param_oids = Vec::with_capacity(count);
            for _ in 0..count {
                param_oids.push(read_i32(payload, &mut cursor)? as u32);
            }
            PgMessage::Parse {
                name,
                sql,
                param_oids,
            }
        }
        'B' => {
            let portal = read_cstr(payload, &mut cursor)?;
            let statement = read_cstr(payload, &mut cursor)?;
            let formats = read_i16(payload, &mut cursor)?.max(0) as usize;
            let mut format_codes = Vec::with_capacity(formats);
            for _ in 0..formats {
                let code = read_i16(payload, &mut cursor)?;
                if code != 0 && code != 1 {
                    return Err(format!("pg: invalid parameter format {code}"));
                }
                format_codes.push(code);
            }
            let count = read_i16(payload, &mut cursor)?.max(0) as usize;
            let mut params = Vec::with_capacity(count);
            for index in 0..count {
                // 0 formats = all text, 1 format = applies to every parameter,
                // otherwise one format per parameter (PostgreSQL Bind rules).
                let format = match format_codes.len() {
                    0 => 0,
                    1 => format_codes[0],
                    _ => *format_codes.get(index).ok_or_else(|| {
                        format!("pg: parameter format count {} < {count}", format_codes.len())
                    })?,
                };
                let len = read_i32(payload, &mut cursor)?;
                if len < 0 {
                    params.push(PgParam::Null);
                } else {
                    let bytes = take(payload, &mut cursor, len as usize)?;
                    params.push(if format == 1 {
                        PgParam::Binary(bytes.to_vec())
                    } else {
                        PgParam::Text(String::from_utf8_lossy(bytes).into_owned())
                    });
                }
            }
            let result_formats = read_i16(payload, &mut cursor)?.max(0) as usize;
            let result_format = if result_formats == 0 {
                0
            } else {
                read_i16(payload, &mut cursor)?
            };
            PgMessage::Bind {
                portal,
                statement,
                params,
                result_format,
            }
        }
        'E' => {
            let portal = read_cstr(payload, &mut cursor)?;
            let max_rows = read_i32(payload, &mut cursor)?.max(0) as u32;
            PgMessage::Execute { portal, max_rows }
        }
        'D' => {
            let kind = take(payload, &mut cursor, 1)?[0];
            let name = read_cstr(payload, &mut cursor)?;
            PgMessage::Describe { kind, name }
        }
        'C' => {
            let kind = take(payload, &mut cursor, 1)?[0];
            let name = read_cstr(payload, &mut cursor)?;
            PgMessage::Close { kind, name }
        }
        'H' => PgMessage::Flush,
        'p' => {
            if let Some(nul) = payload.iter().position(|byte| *byte == 0) {
                let mechanism = String::from_utf8_lossy(&payload[..nul]).into_owned();
                let rest = &payload[nul + 1..];
                if rest.len() >= 4 {
                    let len = i32::from_be_bytes(rest[..4].try_into().expect("len"));
                    if len >= 0 && rest.len() == 4 + len as usize {
                        return Ok((
                            PgMessage::SaslInitial {
                                mechanism,
                                data: rest[4..].to_vec(),
                            },
                            end,
                        ));
                    }
                }
                PgMessage::Password(mechanism)
            } else {
                PgMessage::SaslResponse(payload.to_vec())
            }
        }
        'S' => PgMessage::Sync,
        'X' => PgMessage::Terminate,
        other => return Err(format!("pg: unsupported tag {other}")),
    };
    Ok((message, end))
}

fn push_i32(out: &mut Vec<u8>, value: i32) {
    out.extend(value.to_be_bytes());
}

fn push_i16(out: &mut Vec<u8>, value: i16) {
    out.extend(value.to_be_bytes());
}

fn push_cstr(out: &mut Vec<u8>, value: &str) {
    out.extend(value.as_bytes());
    out.push(0);
}

fn tagged(tag: u8, payload: Vec<u8>) -> Vec<u8> {
    let mut out = vec![tag];
    push_i32(&mut out, (payload.len() + 4) as i32);
    out.extend(payload);
    out
}

pub fn encode_frontend(message: &PgMessage) -> Vec<u8> {
    match message {
        PgMessage::Startup { user, database } => {
            let mut payload = Vec::new();
            push_i32(&mut payload, 0x0003_0000);
            push_cstr(&mut payload, "user");
            push_cstr(&mut payload, user);
            push_cstr(&mut payload, "database");
            push_cstr(&mut payload, database);
            payload.push(0);
            let mut out = Vec::new();
            push_i32(&mut out, (payload.len() + 4) as i32);
            out.extend(payload);
            out
        }
        PgMessage::Query(sql) => {
            let mut payload = Vec::new();
            push_cstr(&mut payload, sql);
            tagged(b'Q', payload)
        }
        PgMessage::Parse {
            name,
            sql,
            param_oids,
        } => {
            let mut payload = Vec::new();
            push_cstr(&mut payload, name);
            push_cstr(&mut payload, sql);
            push_i16(&mut payload, param_oids.len() as i16);
            for oid in param_oids {
                push_i32(&mut payload, *oid as i32);
            }
            tagged(b'P', payload)
        }
        PgMessage::Bind {
            portal,
            statement,
            params,
            result_format,
        } => {
            let mut payload = Vec::new();
            push_cstr(&mut payload, portal);
            push_cstr(&mut payload, statement);
            let per_param = params.iter().any(PgParam::is_binary);
            if per_param {
                push_i16(&mut payload, params.len() as i16);
                for param in params {
                    push_i16(&mut payload, i16::from(param.is_binary()));
                }
            } else {
                push_i16(&mut payload, 0);
            }
            push_i16(&mut payload, params.len() as i16);
            for param in params {
                match param {
                    PgParam::Text(value) => {
                        push_i32(&mut payload, value.len() as i32);
                        payload.extend(value.as_bytes());
                    }
                    PgParam::Binary(value) => {
                        push_i32(&mut payload, value.len() as i32);
                        payload.extend(value);
                    }
                    PgParam::Null => push_i32(&mut payload, -1),
                }
            }
            if *result_format == 0 {
                push_i16(&mut payload, 0);
            } else {
                push_i16(&mut payload, 1);
                push_i16(&mut payload, *result_format);
            }
            tagged(b'B', payload)
        }
        PgMessage::Password(password) => {
            let mut payload = Vec::new();
            push_cstr(&mut payload, password);
            tagged(b'p', payload)
        }
        PgMessage::SaslInitial { mechanism, data } => {
            let mut payload = Vec::new();
            push_cstr(&mut payload, mechanism);
            push_i32(&mut payload, data.len() as i32);
            payload.extend(data);
            tagged(b'p', payload)
        }
        PgMessage::SaslResponse(data) => tagged(b'p', data.clone()),
        PgMessage::Execute { portal, max_rows } => {
            let mut payload = Vec::new();
            push_cstr(&mut payload, portal);
            push_i32(&mut payload, *max_rows as i32);
            tagged(b'E', payload)
        }
        PgMessage::Describe { kind, name } => {
            let mut payload = vec![*kind];
            push_cstr(&mut payload, name);
            tagged(b'D', payload)
        }
        PgMessage::Close { kind, name } => {
            let mut payload = vec![*kind];
            push_cstr(&mut payload, name);
            tagged(b'C', payload)
        }
        PgMessage::Flush => tagged(b'H', Vec::new()),
        PgMessage::Sync => tagged(b'S', Vec::new()),
        PgMessage::Terminate => tagged(b'X', Vec::new()),
    }
}

pub fn encode_backend(message: &PgBackend) -> Vec<u8> {
    match message {
        PgBackend::AuthenticationOk => tagged(b'R', 0i32.to_be_bytes().to_vec()),
        PgBackend::AuthenticationCleartextPassword => {
            tagged(b'R', 3i32.to_be_bytes().to_vec())
        }
        PgBackend::AuthenticationSasl(mechanisms) => {
            let mut payload = 10i32.to_be_bytes().to_vec();
            for mechanism in mechanisms {
                payload.extend(mechanism.as_bytes());
                payload.push(0);
            }
            payload.push(0);
            tagged(b'R', payload)
        }
        PgBackend::AuthenticationSaslContinue(data) => {
            let mut payload = 11i32.to_be_bytes().to_vec();
            payload.extend(data);
            tagged(b'R', payload)
        }
        PgBackend::AuthenticationSaslFinal(data) => {
            let mut payload = 12i32.to_be_bytes().to_vec();
            payload.extend(data);
            tagged(b'R', payload)
        }
        PgBackend::ParameterStatus { key, value } => {
            let mut payload = Vec::new();
            push_cstr(&mut payload, key);
            push_cstr(&mut payload, value);
            tagged(b'S', payload)
        }
        PgBackend::ReadyForQuery(status) => tagged(b'Z', vec![*status]),
        PgBackend::ParseComplete => tagged(b'1', Vec::new()),
        PgBackend::BindComplete => tagged(b'2', Vec::new()),
        PgBackend::EmptyQuery => tagged(b'I', Vec::new()),
        PgBackend::NoData => tagged(b'n', Vec::new()),
        PgBackend::CloseComplete => tagged(b'3', Vec::new()),
        PgBackend::ParameterDescription(oids) => {
            let mut payload = Vec::new();
            push_i16(&mut payload, oids.len() as i16);
            for oid in oids {
                push_i32(&mut payload, *oid as i32);
            }
            tagged(b't', payload)
        },
        PgBackend::RowDescription(fields) => {
            let mut payload = Vec::new();
            push_i16(&mut payload, fields.len() as i16);
            for field in fields {
                push_cstr(&mut payload, &field.name);
                push_i32(&mut payload, 0);
                push_i16(&mut payload, 0);
                push_i32(&mut payload, field.type_oid as i32);
                push_i16(&mut payload, -1);
                push_i32(&mut payload, -1);
                push_i16(&mut payload, 0);
            }
            tagged(b'T', payload)
        }
        PgBackend::DataRowBinary(values) => {
            let mut payload = Vec::new();
            push_i16(&mut payload, values.len() as i16);
            for value in values {
                match value {
                    Some(bytes) => {
                        push_i32(&mut payload, bytes.len() as i32);
                        payload.extend(bytes);
                    }
                    None => push_i32(&mut payload, -1),
                }
            }
            tagged(b'D', payload)
        }
        PgBackend::DataRow(values) => {
            let mut payload = Vec::new();
            push_i16(&mut payload, values.len() as i16);
            for value in values {
                match value {
                    Some(text) => {
                        push_i32(&mut payload, text.len() as i32);
                        payload.extend(text.as_bytes());
                    }
                    None => push_i32(&mut payload, -1),
                }
            }
            tagged(b'D', payload)
        }
        PgBackend::CommandComplete(tag) => {
            let mut payload = Vec::new();
            push_cstr(&mut payload, tag);
            tagged(b'C', payload)
        }
        PgBackend::Error { code, message } => {
            let mut payload = Vec::new();
            payload.push(b'S');
            push_cstr(&mut payload, "ERROR");
            payload.push(b'C');
            push_cstr(&mut payload, code);
            payload.push(b'M');
            push_cstr(&mut payload, message);
            payload.push(0);
            tagged(b'E', payload)
        }
    }
}


fn read_cstr_payload(bytes: &[u8], cursor: &mut usize) -> Result<String, String> {
    read_cstr(bytes, cursor)
}

/// Decode one backend message (used by gateway tests and clients).
pub fn decode_backend(bytes: &[u8]) -> Result<(PgBackend, usize), String> {
    if bytes.len() < 5 {
        return Err("pg: short backend message".to_string());
    }
    let tag = bytes[0] as char;
    let length = u32::from_be_bytes(bytes[1..5].try_into().expect("length")) as usize;
    let end = 1 + length;
    if length < 4 || end > bytes.len() {
        return Err("pg: bad backend length".to_string());
    }
    let payload = &bytes[5..end];
    let mut cursor = 0usize;
    let message = match tag {
        'R' => {
            let code = read_i32(payload, &mut cursor).unwrap_or(0);
            match code {
                3 => PgBackend::AuthenticationCleartextPassword,
                10 => {
                    let mut mechanisms = Vec::new();
                    loop {
                        let mechanism = read_cstr_payload(payload, &mut cursor)?;
                        if mechanism.is_empty() {
                            break;
                        }
                        mechanisms.push(mechanism);
                    }
                    PgBackend::AuthenticationSasl(mechanisms)
                }
                11 => PgBackend::AuthenticationSaslContinue(payload[cursor..].to_vec()),
                12 => PgBackend::AuthenticationSaslFinal(payload[cursor..].to_vec()),
                _ => PgBackend::AuthenticationOk,
            }
        }
        'S' => PgBackend::ParameterStatus {
            key: read_cstr_payload(payload, &mut cursor)?,
            value: read_cstr_payload(payload, &mut cursor)?,
        },
        'Z' => PgBackend::ReadyForQuery(payload.first().copied().unwrap_or(b'I')),
        '1' => PgBackend::ParseComplete,
        '2' => PgBackend::BindComplete,
        'I' => PgBackend::EmptyQuery,
        'n' => PgBackend::NoData,
        '3' => PgBackend::CloseComplete,
        't' => {
            let count = read_i16(payload, &mut cursor)?.max(0) as usize;
            let mut oids = Vec::with_capacity(count);
            for _ in 0..count {
                oids.push(read_i32(payload, &mut cursor)?.max(0) as u32);
            }
            PgBackend::ParameterDescription(oids)
        },
        'T' => {
            let count = read_i16(payload, &mut cursor)?.max(0) as usize;
            let mut fields = Vec::with_capacity(count);
            for _ in 0..count {
                let name = read_cstr_payload(payload, &mut cursor)?;
                let _ = take(payload, &mut cursor, 18)?;
                fields.push(PgField { name, type_oid: 25 });
            }
            PgBackend::RowDescription(fields)
        }
        'D' => {
            let count = read_i16(payload, &mut cursor)?.max(0) as usize;
            let mut row = Vec::with_capacity(count);
            for _ in 0..count {
                let len = read_i32(payload, &mut cursor)?;
                if len < 0 {
                    row.push(None);
                } else {
                    let text = take(payload, &mut cursor, len as usize)?;
                    row.push(Some(String::from_utf8_lossy(text).into_owned()));
                }
            }
            PgBackend::DataRow(row)
        }
        'C' => PgBackend::CommandComplete(read_cstr_payload(payload, &mut cursor)?),
        'E' => {
            let mut code = String::new();
            let mut message = String::new();
            while cursor < payload.len() && payload[cursor] != 0 {
                let field = payload[cursor] as char;
                cursor += 1;
                let value = read_cstr_payload(payload, &mut cursor)?;
                if field == 'C' {
                    code = value;
                } else if field == 'M' {
                    message = value;
                }
            }
            PgBackend::Error { code, message }
        }
        other => return Err(format!("pg: unsupported backend tag {other}")),
    };
    Ok((message, end))
}

/// Host hook for the gateway: SQL text to fields and text rows.
pub trait PgHandler {
    fn execute(&mut self, sql: &str) -> Result<(Vec<PgField>, PgRows), String>;

    /// Extended-protocol execution.  Hosts that understand bound parameters
    /// override this; the default keeps the pair with `execute`.
    fn execute_params(
        &mut self,
        sql: &str,
        _params: &[crate::scalar::Value],
    ) -> Result<(Vec<PgField>, PgRows), String> {
        self.execute(sql)
    }
}

/// Blocking gateway loop for one connection; TCP/TLS is provided by the host.
fn read_frame<S: std::io::Read>(stream: &mut S) -> Result<Option<Vec<u8>>, String> {
    let mut head = [0u8; 4];
    match stream.read_exact(&mut head) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error.to_string()),
    }
    let frame = if head[0].is_ascii_alphabetic() {
        let mut fifth = [0u8; 1];
        stream.read_exact(&mut fifth).map_err(|error| error.to_string())?;
        let length = u32::from_be_bytes([head[1], head[2], head[3], fifth[0]]) as usize;
        if length < 4 {
            return Err("pg: bad frontend length".to_string());
        }
        let mut rest = vec![0u8; length - 4];
        stream.read_exact(&mut rest).map_err(|error| error.to_string())?;
        let mut bytes = Vec::with_capacity(1 + length);
        bytes.extend_from_slice(&head);
        bytes.push(fifth[0]);
        bytes.extend(rest);
        bytes
    } else {
        let length = u32::from_be_bytes(head) as usize;
        if length < 4 {
            return Err("pg: bad startup length".to_string());
        }
        let mut rest = vec![0u8; length - 4];
        stream.read_exact(&mut rest).map_err(|error| error.to_string())?;
        let mut bytes = head.to_vec();
        bytes.extend(rest);
        bytes
    };
    Ok(Some(frame))
}

/// Decode a frontend frame; on a protocol error send `08P01` and signal close.
fn decode_or_protocol<S: std::io::Write>(
    stream: &mut S,
    frame: &[u8],
) -> Result<Option<PgMessage>, String> {
    match decode_frontend(frame) {
        Ok((message, _)) => Ok(Some(message)),
        Err(error) => {
            let backend = PgBackend::Error {
                code: SqlState::ProtocolViolation.code().into(),
                message: error,
            };
            stream
                .write_all(&encode_backend(&backend))
                .map_err(|write| write.to_string())?;
            Ok(None)
        }
    }
}

pub fn serve_connection<S: std::io::Read + std::io::Write, H: PgHandler>(
    stream: &mut S,
    handler: &mut H,
) -> Result<(), String> {
    serve_connection_auth(stream, handler, None)
}

pub fn serve_connection_auth<S: std::io::Read + std::io::Write, H: PgHandler>(
    stream: &mut S,
    handler: &mut H,
    auth: Option<&AuthStore>,
) -> Result<(), String> {
    let mut session = PgSession::new();
    loop {
        let Some(frame) = read_frame(stream)? else {
            return Ok(());
        };
        let Some(message) = decode_or_protocol(stream, &frame)? else {
            return Ok(());
        };
        if let PgMessage::Startup { user, .. } = &message {
            if let Some(auth) = auth {
                match auth.method(user) {
                    None => {
                        let backend = PgBackend::Error {
                            code: SqlState::InvalidPassword.code().into(),
                            message: format!("unknown user {user}"),
                        };
                        stream.write_all(&encode_backend(&backend)).map_err(|e| e.to_string())?;
                        return Ok(());
                    }
                    Some(AuthMethod::Password) => {
                        stream
                            .write_all(&encode_backend(&PgBackend::AuthenticationCleartextPassword))
                            .map_err(|e| e.to_string())?;
                        let Some(frame) = read_frame(stream)? else { return Ok(()) };
                        let Some(message) = decode_or_protocol(stream, &frame)? else {
            return Ok(());
        };
                        let ok = matches!(message, PgMessage::Password(password) if auth.verify(user, &password).is_some());
                        if !ok {
                            let backend = PgBackend::Error {
                                code: SqlState::InvalidPassword.code().into(),
                                message: "password authentication failed".into(),
                            };
                            stream.write_all(&encode_backend(&backend)).map_err(|e| e.to_string())?;
                            return Ok(());
                        }
                    }
                    Some(AuthMethod::ScramSha256) => {
                        let Some(credential) = auth.scram_credential(user) else {
                            let backend = PgBackend::Error {
                                code: SqlState::InvalidPassword.code().into(),
                                message: "missing SCRAM credential".into(),
                            };
                            stream.write_all(&encode_backend(&backend)).map_err(|e| e.to_string())?;
                            return Ok(());
                        };
                        let mut scram = ScramServer::new(credential);
                        stream
                            .write_all(&encode_backend(&PgBackend::AuthenticationSasl(vec![
                                "SCRAM-SHA-256".into()
                            ])))
                            .map_err(|e| e.to_string())?;
                        let Some(frame) = read_frame(stream)? else { return Ok(()) };
                        let Some(message) = decode_or_protocol(stream, &frame)? else {
            return Ok(());
        };
                        let PgMessage::SaslInitial { mechanism, data } = message else {
                            return Ok(());
                        };
                        if mechanism != "SCRAM-SHA-256" {
                            let backend = PgBackend::Error {
                                code: SqlState::InvalidAuthorization.code().into(),
                                message: format!("unsupported SASL mechanism {mechanism}"),
                            };
                            stream
                                .write_all(&encode_backend(&backend))
                                .map_err(|e| e.to_string())?;
                            return Ok(());
                        }
                        let server_first = scram
                            .client_first(&String::from_utf8_lossy(&data))
                            .map_err(|e| e.to_string())?;
                        stream
                            .write_all(&encode_backend(&PgBackend::AuthenticationSaslContinue(
                                server_first.into_bytes(),
                            )))
                            .map_err(|e| e.to_string())?;
                        let Some(frame) = read_frame(stream)? else { return Ok(()) };
                        let Some(message) = decode_or_protocol(stream, &frame)? else {
            return Ok(());
        };
                        let PgMessage::SaslResponse(data) = message else {
                            return Ok(());
                        };
                        let server_final = match scram.client_final(&String::from_utf8_lossy(&data)) {
                            Ok(final_message) => final_message,
                            Err(error) => {
                                let backend = PgBackend::Error {
                                    code: SqlState::InvalidPassword.code().into(),
                                    message: error,
                                };
                                stream.write_all(&encode_backend(&backend)).map_err(|e| e.to_string())?;
                                return Ok(());
                            }
                        };
                        stream
                            .write_all(&encode_backend(&PgBackend::AuthenticationSaslFinal(
                                server_final.into_bytes(),
                            )))
                            .map_err(|e| e.to_string())?;
                    }
                    Some(_) => {}
                }
            }
            for backend in [
                PgBackend::AuthenticationOk,
                PgBackend::ParameterStatus {
                    key: "server_version".into(),
                    value: "16.0".into(),
                },
                PgBackend::ReadyForQuery(b'I'),
            ] {
                stream.write_all(&encode_backend(&backend)).map_err(|e| e.to_string())?;
            }
            continue;
        }
        if let PgMessage::Query(sql) = &message {
            match handler.execute(sql) {
                Ok((fields, rows)) => session.set_result(fields, rows),
                Err(error) => {
                    let backend = PgBackend::Error {
                        code: SqlState::from_message(&error).code().into(),
                        message: error,
                    };
                    stream
                        .write_all(&encode_backend(&backend))
                        .map_err(|error| error.to_string())?;
                    continue;
                }
            }
        }
        let terminate = matches!(message, PgMessage::Terminate);
        let responses = session.handle(message);
        let bind_complete = responses
            .iter()
            .any(|backend| matches!(backend, PgBackend::BindComplete));
        if bind_complete {
            if let Some((sql, params)) = session.take_bind() {
                match handler.execute_params(&sql, &params) {
                    Ok((fields, rows)) => session.set_result(fields, rows),
                    Err(error) => {
                        let backend = PgBackend::Error {
                            code: SqlState::from_message(&error).code().into(),
                            message: error,
                        };
                        stream
                            .write_all(&encode_backend(&backend))
                            .map_err(|error| error.to_string())?;
                    }
                }
            }
        }
        for backend in responses {
            stream
                .write_all(&encode_backend(&backend))
                .map_err(|error| error.to_string())?;
        }
        if terminate {
            return Ok(());
        }
    }
}

/// Minimal session state machine; rows are supplied by the executor per query.
#[derive(Clone, Debug, Default)]
struct Portal {
    position: usize,
    binary: bool,
}

#[derive(Clone, Debug, Default)]
pub struct PgSession {
    protocol: ProtocolSession,
    statements: BTreeMap<String, u64>,
    portals: BTreeMap<String, Portal>,
    fields: Vec<PgField>,
    rows: Vec<Vec<Option<String>>>,
    last_bind: Option<(String, Vec<crate::scalar::Value>)>,
}

impl PgSession {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take the SQL text and bound values from the last successful Bind.
    pub fn take_bind(&mut self) -> Option<(String, Vec<crate::scalar::Value>)> {
        self.last_bind.take()
    }

    /// Configure the result set returned by Query/Execute.
    pub fn set_result(&mut self, fields: Vec<PgField>, rows: Vec<Vec<Option<String>>>) {
        self.fields = fields;
        self.rows = rows;
    }

    fn data_row(&self, row: &[Option<String>], binary: bool) -> PgBackend {
        if binary {
            PgBackend::DataRowBinary(
                row.iter()
                    .enumerate()
                    .map(|(index, value)| {
                        value.as_deref().and_then(|text| {
                            self.fields.get(index).and_then(|field| field.binary_value(text))
                        })
                    })
                    .collect(),
            )
        } else {
            PgBackend::DataRow(row.to_vec())
        }
    }

    fn row_description(&self) -> PgBackend {
        if self.fields.is_empty() {
            PgBackend::NoData
        } else {
            PgBackend::RowDescription(self.fields.clone())
        }
    }

    pub fn handle(&mut self, message: PgMessage) -> Vec<PgBackend> {
        match message {
            PgMessage::Startup { .. } => vec![
                PgBackend::AuthenticationOk,
                PgBackend::ParameterStatus {
                    key: "server_version".into(),
                    value: "16.0".into(),
                },
                PgBackend::ReadyForQuery(b'I'),
            ],
            PgMessage::Query(sql) if sql.trim().is_empty() => vec![PgBackend::EmptyQuery, PgBackend::ReadyForQuery(b'I')],
            PgMessage::Query(_) => {
                let mut out = vec![self.row_description()];
                for row in &self.rows {
                    out.push(PgBackend::DataRow(row.clone()));
                }
                out.push(PgBackend::CommandComplete(format!("SELECT {}", self.rows.len())));
                out.push(PgBackend::ReadyForQuery(b'I'));
                out
            }
            PgMessage::Parse {
                name,
                sql,
                param_oids,
            } => {
                let statement = self.protocol.prepare(sql);
                if !param_oids.is_empty() {
                    self.protocol.set_param_oids(statement.id, param_oids);
                }
                self.statements.insert(name, statement.id);
                vec![PgBackend::ParseComplete]
            }
            PgMessage::Bind {
                portal,
                statement,
                params,
                result_format,
            } => {
                let Some(id) = self.statements.get(&statement).copied() else {
                    return vec![PgBackend::Error {
                        code: SqlState::UndefinedObject.code().into(),
                        message: format!("unknown statement {statement}"),
                    }];
                };
                let oids = self
                    .protocol
                    .statement(id)
                    .map(|statement| statement.param_oids.clone())
                    .unwrap_or_default();
                let mut values = Vec::with_capacity(params.len());
                for (index, param) in params.iter().enumerate() {
                    let oid = oids.get(index).copied().unwrap_or(0);
                    match bind_value(param, oid) {
                        Ok(value) => values.push(value),
                        Err(error) => {
                            return vec![PgBackend::Error {
                                code: SqlState::ProtocolViolation.code().into(),
                                message: error,
                            }]
                        }
                    }
                }
                let sql = self
                    .protocol
                    .statement(id)
                    .map(|statement| statement.sql.clone())
                    .unwrap_or_default();
                match self.protocol.execute(id, &values, Vec::new()) {
                    Ok(_) => {
                        self.last_bind = Some((sql, values));
                        self.portals.insert(
                            portal,
                            Portal {
                                position: 0,
                                binary: result_format == 1,
                            },
                        );
                        vec![PgBackend::BindComplete]
                    }
                    Err(error) => vec![PgBackend::Error {
                        code: SqlState::ProtocolViolation.code().into(),
                        message: error,
                    }],
                }
            }
            PgMessage::Execute { portal, max_rows } => {
                let Some(entry) = self.portals.get(&portal) else {
                    return vec![PgBackend::Error {
                        code: SqlState::UndefinedObject.code().into(),
                        message: format!("unknown portal {portal}"),
                    }];
                };
                let start = entry.position;
                let binary = entry.binary;
                let end = if max_rows == 0 {
                    self.rows.len()
                } else {
                    (start + max_rows as usize).min(self.rows.len())
                };
                let mut out: Vec<PgBackend> = self.rows[start..end]
                    .iter()
                    .map(|row| self.data_row(row, binary))
                    .collect();
                if let Some(entry) = self.portals.get_mut(&portal) {
                    entry.position = end;
                }
                if end >= self.rows.len() {
                    out.push(PgBackend::CommandComplete(format!("SELECT {}", self.rows.len())));
                }
                out
            }
            PgMessage::Describe { kind, name } => {
                if kind == b'S' {
                    match self.statements.get(&name) {
                        Some(id) => {
                            let params = self.protocol.statement(*id).map_or(0, |stmt| stmt.param_count);
                            let oids = vec![OID_TEXT; params];
                            vec![PgBackend::ParameterDescription(oids), self.row_description()]
                        }
                        None => vec![PgBackend::Error {
                            code: SqlState::UndefinedObject.code().into(),
                            message: format!("unknown statement {name}"),
                        }],
                    }
                } else if self.portals.contains_key(&name) {
                    vec![self.row_description()]
                } else {
                    vec![PgBackend::Error {
                        code: SqlState::UndefinedObject.code().into(),
                        message: format!("unknown portal {name}"),
                    }]
                }
            }
            PgMessage::Close { kind, name } => {
                if kind == b'S' {
                    self.statements.remove(&name);
                } else {
                    self.portals.remove(&name);
                }
                vec![PgBackend::CloseComplete]
            }
            PgMessage::Flush => Vec::new(),
            PgMessage::Password(_)
            | PgMessage::SaslInitial { .. }
            | PgMessage::SaslResponse(_) => vec![PgBackend::Error {
                code: SqlState::ProtocolViolation.code().into(),
                message: "unexpected authentication message".into(),
            }],
            PgMessage::Sync => vec![PgBackend::ReadyForQuery(b'I')],
            PgMessage::Terminate => Vec::new(),
        }
    }
}
