//! Keyset/cursor pagination and query safety-governance contracts.
//!
//! This module defines:
//! - content-bound opaque keyset cursor payloads/tokens with checksum
//!   integrity and canonical filter/search fingerprints;
//! - per-query limits (`timeout_ms`, `max_rows`, `max_bytes`,
//!   `max_page_size`), cancellation tokens and a deterministic reference
//!   [`QueryGovernor`] for streamed pages/rows/bytes.
//!
//! Keyset cursor tokens are integrity-checked (corruption/tamper detected) and
//! bound to snapshot/scope/order/filter/search so tokens cannot be replayed
//! across unrelated queries.  Actual row policies, filters and tenant bindings
//! are still always enforced by the lowered semantic query.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use dendro_ir::crypto::{base64_decode, base64_encode, sha256};

pub const KEYSET_CURSOR_VERSION: &str = "dendro.keyset-cursor/v1";
pub const QUERY_GOVERNANCE_VERSION: &str = "dendro.query-governance/v1";
const CURSOR_PREFIX: &str = "dck1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    #[default]
    Asc,
    Desc,
}

impl SortDirection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }

    pub const fn comparison_op(self) -> &'static str {
        match self {
            Self::Asc => ">",
            Self::Desc => "<",
        }
    }
}

/// One stable sort key participating in keyset pagination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeysetOrderKey {
    /// Canonical semantic field id.
    pub field: String,
    #[serde(default)]
    pub direction: SortDirection,
}

/// Typed cursor boundary value for one keyset sort key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeysetCursorValue {
    Null,
    Bool(bool),
    Int(i64),
    /// Canonical numeric literal (finite decimal/float, e.g. `"12.50"` or `"-1e3"`).
    Number(String),
    Text(String),
}

/// Validate a canonical numeric literal accepted in cursor payloads / SQL
/// literal emission: no whitespace, no NaN/Inf, must have at least one digit.
pub fn validate_number_literal(text: &str) -> Result<(), String> {
    let value = text.trim();
    if value.is_empty() || value != text {
        return Err("numeric literal must be non-empty without surrounding whitespace".to_string());
    }
    let bytes = value.as_bytes();
    let mut index = 0usize;
    if matches!(bytes.get(index), Some(b'-' | b'+')) {
        index += 1;
    }
    let mut digits = 0usize;
    while matches!(bytes.get(index), Some(b'0'..=b'9')) {
        digits += 1;
        index += 1;
    }
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        while matches!(bytes.get(index), Some(b'0'..=b'9')) {
            digits += 1;
            index += 1;
        }
    }
    if digits == 0 {
        return Err(format!("`{text}` is not a numeric literal"));
    }
    if index < bytes.len() && matches!(bytes[index], b'e' | b'E') {
        index += 1;
        if matches!(bytes.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        let mut exponent_digits = 0usize;
        while matches!(bytes.get(index), Some(b'0'..=b'9')) {
            exponent_digits += 1;
            index += 1;
        }
        if exponent_digits == 0 {
            return Err(format!("`{text}` has an invalid exponent"));
        }
    }
    if index != bytes.len() {
        return Err(format!("`{text}` is not a valid numeric literal"));
    }
    Ok(())
}

/// Opaque keyset cursor payload bound to one semantic query shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeysetCursorPayload {
    #[serde(default = "default_cursor_version")]
    pub version: String,
    pub snapshot_id: String,
    pub content_hash: String,
    pub object_id: String,
    pub order: Vec<KeysetOrderKey>,
    #[serde(default)]
    pub filter_fingerprint: String,
    #[serde(default)]
    pub scope: String,
    pub values: Vec<KeysetCursorValue>,
}

fn default_cursor_version() -> String {
    KEYSET_CURSOR_VERSION.to_string()
}

impl KeysetCursorPayload {
    pub fn new(
        snapshot_id: impl Into<String>,
        content_hash: impl Into<String>,
        object_id: impl Into<String>,
        order: Vec<KeysetOrderKey>,
        filter_fingerprint: impl Into<String>,
        scope: impl Into<String>,
        values: Vec<KeysetCursorValue>,
    ) -> Self {
        Self {
            version: default_cursor_version(),
            snapshot_id: snapshot_id.into(),
            content_hash: content_hash.into(),
            object_id: object_id.into(),
            order,
            filter_fingerprint: filter_fingerprint.into(),
            scope: scope.into(),
            values,
        }
    }

    pub fn binding(&self) -> KeysetCursorBinding {
        KeysetCursorBinding {
            snapshot_id: self.snapshot_id.clone(),
            content_hash: self.content_hash.clone(),
            object_id: self.object_id.clone(),
            order: self.order.clone(),
            filter_fingerprint: self.filter_fingerprint.clone(),
            scope: self.scope.clone(),
        }
    }

    /// Structural validation independent of a particular request binding.
    pub fn validate_structure(&self) -> Result<(), String> {
        if self.version != KEYSET_CURSOR_VERSION {
            return Err(format!(
                "unsupported keyset cursor version `{}` (expected `{KEYSET_CURSOR_VERSION}`)",
                self.version
            ));
        }
        if self.snapshot_id.trim().is_empty() || self.content_hash.trim().is_empty() {
            return Err("keyset cursor requires snapshot_id and content_hash".to_string());
        }
        if self.object_id.trim().is_empty() {
            return Err("keyset cursor requires object_id".to_string());
        }
        if self.scope.trim().is_empty() {
            return Err("keyset cursor requires query scope".to_string());
        }
        if self.order.is_empty() {
            return Err("keyset cursor requires at least one order key".to_string());
        }
        let mut seen = std::collections::BTreeSet::new();
        for key in &self.order {
            if key.field.trim().is_empty() {
                return Err("keyset cursor order key field must be non-empty".to_string());
            }
            if !seen.insert(key.field.to_ascii_lowercase()) {
                return Err(format!(
                    "keyset cursor repeats order field `{}`",
                    key.field
                ));
            }
        }
        if self.order.len() != self.values.len() {
            return Err(format!(
                "keyset cursor has {} order keys but {} values",
                self.order.len(),
                self.values.len()
            ));
        }
        for (index, value) in self.values.iter().enumerate() {
            match value {
                KeysetCursorValue::Null => {
                    return Err(format!(
                        "keyset cursor value[{index}] must not be NULL for non-nullable keyset field"
                    ))
                }
                KeysetCursorValue::Number(number) => validate_number_literal(number)?,
                KeysetCursorValue::Text(_) | KeysetCursorValue::Bool(_) | KeysetCursorValue::Int(_) => {}
            }
        }
        Ok(())
    }

    pub fn validate_binding(&self, binding: &KeysetCursorBinding) -> Result<(), String> {
        self.validate_structure()?;
        if self.snapshot_id != binding.snapshot_id {
            return Err("keyset cursor was issued for a different snapshot".to_string());
        }
        if self.content_hash != binding.content_hash {
            return Err("keyset cursor was issued for a different semantic content hash".to_string());
        }
        if !self.object_id.eq_ignore_ascii_case(&binding.object_id) {
            return Err(format!(
                "keyset cursor targets `{}` but request targets `{}`",
                self.object_id, binding.object_id
            ));
        }
        if self.scope != binding.scope {
            return Err("keyset cursor scope does not match the current query scope".to_string());
        }
        if self.filter_fingerprint != binding.filter_fingerprint {
            return Err(
                "keyset cursor filter/search fingerprint does not match the current query"
                    .to_string(),
            );
        }
        if self.order != binding.order {
            return Err(
                "keyset cursor order keys/directions do not match the current $orderby".to_string(),
            );
        }
        Ok(())
    }
}

/// Query-context binding a cursor must match before its key predicate is built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeysetCursorBinding {
    pub snapshot_id: String,
    pub content_hash: String,
    pub object_id: String,
    pub order: Vec<KeysetOrderKey>,
    pub filter_fingerprint: String,
    pub scope: String,
}

fn base64url_encode(bytes: &[u8]) -> String {
    base64_encode(bytes)
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_string()
}

fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    if text.is_empty()
        || text
            .chars()
            .any(|ch| !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'))
    {
        return None;
    }
    let mut standard = text.replace('-', "+").replace('_', "/");
    while standard.len() % 4 != 0 {
        standard.push('=');
    }
    base64_decode(&standard)
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// SHA-256 fingerprint binding a cursor to normalized filter/search text.
pub fn query_filter_fingerprint(filter: Option<&str>, search: Option<&str>) -> String {
    let material = format!(
        "filter={}\nsearch={}",
        filter.map(str::trim).unwrap_or(""),
        search.map(str::trim).unwrap_or("")
    );
    hex_lower(&sha256(material.as_bytes()))
}

/// Encode a keyset cursor as an opaque, integrity-checked token:
/// `dck1.<base64url-json>.<checksum-hex>`.
pub fn encode_keyset_cursor(payload: &KeysetCursorPayload) -> Result<String, String> {
    payload.validate_structure()?;
    let json = serde_json::to_vec(payload)
        .map_err(|error| format!("serialize keyset cursor: {error}"))?;
    let checksum = hex_lower(&sha256(&json)[..16]);
    Ok(format!(
        "{CURSOR_PREFIX}.{}.{}",
        base64url_encode(&json),
        checksum
    ))
}

/// Decode and integrity-check an opaque keyset cursor token.
pub fn decode_keyset_cursor(token: &str) -> Result<KeysetCursorPayload, String> {
    let token = token.trim();
    let mut parts = token.split('.');
    let prefix = parts
        .next()
        .ok_or_else(|| "keyset cursor token is empty".to_string())?;
    if prefix != CURSOR_PREFIX {
        return Err(format!(
            "unsupported keyset cursor token prefix `{prefix}`"
        ));
    }
    let encoded = parts
        .next()
        .ok_or_else(|| "keyset cursor token is missing payload".to_string())?;
    let checksum = parts
        .next()
        .ok_or_else(|| "keyset cursor token is missing checksum".to_string())?;
    if parts.next().is_some() {
        return Err("keyset cursor token has unexpected trailing parts".to_string());
    }
    let json = base64url_decode(encoded)
        .ok_or_else(|| "keyset cursor payload is not valid base64url".to_string())?;
    let expected = hex_lower(&sha256(&json)[..16]);
    if !constant_time_eq(checksum.as_bytes(), expected.as_bytes()) {
        return Err("keyset cursor checksum mismatch (corrupted or tampered token)".to_string());
    }
    let payload: KeysetCursorPayload = serde_json::from_slice(&json)
        .map_err(|error| format!("keyset cursor payload is not valid JSON: {error}"))?;
    payload.validate_structure()?;
    Ok(payload)
}

// ---------------------------------------------------------------------------
// Query limits / cancellation / streaming governance
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct QueryLimits {
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub max_rows: Option<u64>,
    #[serde(default)]
    pub max_bytes: Option<u64>,
    #[serde(default)]
    pub max_page_size: Option<u32>,
}

impl QueryLimits {
    pub fn validate(&self) -> Result<(), QueryGovernanceError> {
        if self.timeout_ms == Some(0) {
            return Err(QueryGovernanceError::config(
                QueryLimitKind::Timeout,
                "timeout_ms must be positive when set",
            ));
        }
        if self.max_rows == Some(0) {
            return Err(QueryGovernanceError::config(
                QueryLimitKind::MaxRows,
                "max_rows must be positive when set",
            ));
        }
        if self.max_bytes == Some(0) {
            return Err(QueryGovernanceError::config(
                QueryLimitKind::MaxBytes,
                "max_bytes must be positive when set",
            ));
        }
        if self.max_page_size == Some(0) {
            return Err(QueryGovernanceError::config(
                QueryLimitKind::MaxPageSize,
                "max_page_size must be positive when set",
            ));
        }
        Ok(())
    }

    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }

    pub fn with_max_rows(mut self, max_rows: u64) -> Self {
        self.max_rows = Some(max_rows);
        self
    }

    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = Some(max_bytes);
        self
    }

    pub fn with_max_page_size(mut self, max_page_size: u32) -> Self {
        self.max_page_size = Some(max_page_size);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryLimitKind {
    Timeout,
    MaxRows,
    MaxBytes,
    MaxPageSize,
    Cancelled,
}

impl QueryLimitKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::MaxRows => "max_rows",
            Self::MaxBytes => "max_bytes",
            Self::MaxPageSize => "max_page_size",
            Self::Cancelled => "cancelled",
        }
    }

    pub const fn code(self) -> &'static str {
        match self {
            Self::Timeout => "query_timeout",
            Self::MaxRows => "query_max_rows",
            Self::MaxBytes => "query_max_bytes",
            Self::MaxPageSize => "query_max_page_size",
            Self::Cancelled => "query_cancelled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryGovernanceError {
    pub kind: QueryLimitKind,
    pub limit: u64,
    pub observed: u64,
    pub message: String,
}

impl QueryGovernanceError {
    fn config(kind: QueryLimitKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            limit: 0,
            observed: 0,
            message: message.into(),
        }
    }

    pub fn code(&self) -> &'static str {
        self.kind.code()
    }

    pub fn limit_error(kind: QueryLimitKind, limit: u64, observed: u64, message: impl Into<String>) -> Self {
        Self {
            kind,
            limit,
            observed,
            message: message.into(),
        }
    }
}

impl fmt::Display for QueryGovernanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {} (limit={}, observed={})",
            self.code(),
            self.message,
            self.limit,
            self.observed
        )
    }
}

/// Cooperative cancellation token shared by a query producer/streaming sink.
#[derive(Debug, Clone, Default)]
pub struct QueryCancelToken {
    cancelled: Arc<AtomicBool>,
}

impl QueryCancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// One streamed result page metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryStreamPage {
    pub rows: u64,
    pub bytes: u64,
    pub has_more: bool,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

impl QueryStreamPage {
    pub fn validate(&self) -> Result<(), String> {
        if self.has_more && self.next_cursor.as_deref().is_none_or(|value| value.trim().is_empty()) {
            return Err(
                "stream page with has_more=true requires a non-empty next_cursor".to_string(),
            );
        }
        if self.next_cursor.as_deref().is_some_and(|value| value.trim().is_empty()) {
            return Err("stream page next_cursor must not be empty when present".to_string());
        }
        Ok(())
    }
}

/// Streaming sink contract consuming governed result pages.
pub trait QueryStreamSink {
    fn on_page(&mut self, page: &QueryStreamPage) -> Result<(), QueryGovernanceError>;
}

/// Aggregate contract bundle tying limits, keyset cursor and streaming page
/// metadata to the query-governance version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryGovernanceContract {
    #[serde(default = "default_governance_version")]
    pub version: String,
    pub limits: QueryLimits,
    pub cursor: KeysetCursorPayload,
    pub page: QueryStreamPage,
    #[serde(default = "default_true_flag")]
    pub fail_closed: bool,
}

fn default_governance_version() -> String {
    QUERY_GOVERNANCE_VERSION.to_string()
}

fn default_true_flag() -> bool {
    true
}

/// Deterministic reference governor for timeout/rows/bytes/page-size/cancel
/// enforcement across streamed result pages.
#[derive(Debug, Clone)]
pub struct QueryGovernor {
    limits: QueryLimits,
    cancel: QueryCancelToken,
    started_ms: u64,
    rows: u64,
    bytes: u64,
    pages: u64,
}

impl QueryGovernor {
    pub fn new(
        limits: QueryLimits,
        cancel: QueryCancelToken,
        started_ms: u64,
    ) -> Result<Self, QueryGovernanceError> {
        limits.validate()?;
        Ok(Self {
            limits,
            cancel,
            started_ms,
            rows: 0,
            bytes: 0,
            pages: 0,
        })
    }

    pub fn limits(&self) -> &QueryLimits {
        &self.limits
    }

    pub fn cancel_token(&self) -> &QueryCancelToken {
        &self.cancel
    }

    pub fn rows(&self) -> u64 {
        self.rows
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn pages(&self) -> u64 {
        self.pages
    }

    pub fn deadline_ms(&self) -> Option<u64> {
        self.limits
            .timeout_ms
            .map(|timeout| self.started_ms.saturating_add(timeout))
    }

    pub fn check(&self, now_ms: u64) -> Result<(), QueryGovernanceError> {
        if self.cancel.is_cancelled() {
            return Err(QueryGovernanceError::limit_error(
                QueryLimitKind::Cancelled,
                1,
                1,
                "query was cancelled",
            ));
        }
        if let Some(limit) = self.limits.timeout_ms {
            let elapsed = now_ms.saturating_sub(self.started_ms);
            if elapsed >= limit {
                return Err(QueryGovernanceError::limit_error(
                    QueryLimitKind::Timeout,
                    limit,
                    elapsed,
                    format!("query exceeded timeout of {limit} ms"),
                ));
            }
        }
        Ok(())
    }

    pub fn check_page_size(&self, requested: u32) -> Result<(), QueryGovernanceError> {
        if let Some(limit) = self.limits.max_page_size {
            if requested > limit {
                return Err(QueryGovernanceError::limit_error(
                    QueryLimitKind::MaxPageSize,
                    limit as u64,
                    requested as u64,
                    format!(
                        "requested page size {requested} exceeds max_page_size {limit}"
                    ),
                ));
            }
        }
        Ok(())
    }

    pub fn observe_rows(&mut self, rows: u64, now_ms: u64) -> Result<(), QueryGovernanceError> {
        self.check(now_ms)?;
        let next = self.rows.saturating_add(rows);
        self.rows = next;
        if let Some(limit) = self.limits.max_rows {
            if next > limit {
                return Err(QueryGovernanceError::limit_error(
                    QueryLimitKind::MaxRows,
                    limit,
                    next,
                    format!("query exceeded max_rows {limit}"),
                ));
            }
        }
        Ok(())
    }

    pub fn observe_bytes(&mut self, bytes: u64, now_ms: u64) -> Result<(), QueryGovernanceError> {
        self.check(now_ms)?;
        let next = self.bytes.saturating_add(bytes);
        self.bytes = next;
        if let Some(limit) = self.limits.max_bytes {
            if next > limit {
                return Err(QueryGovernanceError::limit_error(
                    QueryLimitKind::MaxBytes,
                    limit,
                    next,
                    format!("query exceeded max_bytes {limit}"),
                ));
            }
        }
        Ok(())
    }

    pub fn observe_page(
        &mut self,
        page: &QueryStreamPage,
        now_ms: u64,
    ) -> Result<(), QueryGovernanceError> {
        page.validate().map_err(|message| {
            QueryGovernanceError::limit_error(
                QueryLimitKind::MaxRows,
                0,
                0,
                format!("invalid stream page: {message}"),
            )
        })?;
        self.check(now_ms)?;
        let next_rows = self.rows.saturating_add(page.rows);
        if let Some(limit) = self.limits.max_rows {
            if next_rows > limit {
                self.rows = next_rows;
                return Err(QueryGovernanceError::limit_error(
                    QueryLimitKind::MaxRows,
                    limit,
                    next_rows,
                    format!("query exceeded max_rows {limit}"),
                ));
            }
        }
        let next_bytes = self.bytes.saturating_add(page.bytes);
        if let Some(limit) = self.limits.max_bytes {
            if next_bytes > limit {
                self.bytes = next_bytes;
                return Err(QueryGovernanceError::limit_error(
                    QueryLimitKind::MaxBytes,
                    limit,
                    next_bytes,
                    format!("query exceeded max_bytes {limit}"),
                ));
            }
        }
        self.rows = next_rows;
        self.bytes = next_bytes;
        self.pages = self.pages.saturating_add(1);
        Ok(())
    }
}

impl QueryStreamSink for QueryGovernor {
    fn on_page(&mut self, page: &QueryStreamPage) -> Result<(), QueryGovernanceError> {
        let now = self.started_ms;
        self.observe_page(page, now)
    }
}
