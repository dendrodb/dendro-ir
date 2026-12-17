//! Wire protocol contract (`dendro-ir::wire`).
//!
//! The wire contract is part of the IR crate because it is a pure, IO-free
//! type/behaviour contract shared by the PG/MySQL wire crates and engines
//! (`spec/wire.allium`).  Protocol implementations live in the separate wire
//! crates (`dendro-pgwire`, `dendro-mywire`); engines implement
//! [`WireSession`] without depending on a storage-engine crate.

use thiserror::Error;

// ---------------------------------------------------------------------------
// Wire dialect
// ---------------------------------------------------------------------------

/// Wire dialect tag carried by a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SqlDialect {
    Pg,
    MySql,
}

impl SqlDialect {
    pub const fn name(self) -> &'static str {
        match self {
            SqlDialect::Pg => "pg",
            SqlDialect::MySql => "mysql",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "pg" | "postgres" | "postgresql" => Some(SqlDialect::Pg),
            "mysql" | "maria" | "mariadb" => Some(SqlDialect::MySql),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// SQLSTATE error
// ---------------------------------------------------------------------------



/// SQL 前端错误：携带 SQLSTATE（PG/MySQL 协议层共用映射）。
/// 存储/IO 错误不进入本 crate——前端只面对语法、计划与重写。
#[derive(Error, Debug, Clone)]
#[error("{message}")]
pub struct SqlError {
    pub state: &'static str,
    pub message: String,
}

impl SqlError {
    pub fn new(state: &'static str, message: impl Into<String>) -> Self {
        Self {
            state,
            message: message.into(),
        }
    }
    pub fn syntax(msg: impl Into<String>) -> Self {
        Self::new("42601", msg)
    }
    pub fn undefined_table(msg: impl Into<String>) -> Self {
        Self::new("42P01", msg)
    }
    pub fn undefined_column(msg: impl Into<String>) -> Self {
        Self::new("42703", msg)
    }
    pub fn duplicate_table(msg: impl Into<String>) -> Self {
        Self::new("42P07", msg)
    }
    pub fn duplicate_key(msg: impl Into<String>) -> Self {
        Self::new("23505", msg)
    }
    pub fn serialization(msg: impl Into<String>) -> Self {
        Self::new("40001", msg)
    }
    pub fn not_supported(msg: impl Into<String>) -> Self {
        Self::new("0A000", msg)
    }
    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new("XX000", msg)
    }
    pub fn invalid_text(msg: impl Into<String>) -> Self {
        Self::new("22P02", msg)
    }
    pub fn datatype_mismatch(msg: impl Into<String>) -> Self {
        Self::new("42804", msg)
    }
    pub fn division_by_zero() -> Self {
        Self::new("22012", "division by zero")
    }
    pub fn undefined_branch(msg: impl Into<String>) -> Self {
        Self::new("3D000", msg)
    }
    pub fn io(msg: impl Into<String>) -> Self {
        Self::new("58030", msg)
    }
}

pub type Result<T> = std::result::Result<T, SqlError>;


// ---------------------------------------------------------------------------
// Values / rows / session contract / connection guard
// ---------------------------------------------------------------------------

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

/// 结果 `Result` 别名（wire 层错误用 [`SqlError`]，自带 SQLSTATE）。
pub type WireResult<T> = std::result::Result<T, SqlError>;

// ---------------------------------------------------------------------------
// 列类型 / 值 / 行集（与 dendro_core::types 对齐）
// ---------------------------------------------------------------------------

/// 物理列类型（wire 编码输入；方言渲染在各 wire member 侧）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColType {
    Bool,
    Int32,
    Int64,
    Float64,
    Utf8,
    Bytes,
    Date32,
    TimestampMs,
}

impl ColType {
    pub fn type_name(self) -> &'static str {
        match self {
            ColType::Bool => "boolean",
            ColType::Int32 => "integer",
            ColType::Int64 => "bigint",
            ColType::Float64 => "double precision",
            ColType::Utf8 => "text",
            ColType::Bytes => "bytea",
            ColType::Date32 => "date",
            ColType::TimestampMs => "timestamp without time zone",
        }
    }

    pub fn pg_oid(self) -> u32 {
        match self {
            ColType::Bool => 16,
            ColType::Int32 => 23,
            ColType::Int64 => 20,
            ColType::Float64 => 701,
            ColType::Utf8 => 25,
            ColType::Bytes => 17,
            ColType::Date32 => 1082,
            ColType::TimestampMs => 1114,
        }
    }
}

/// 一个 SQL 值（行集元素；**保持方言中性**，渲染在 wire 层）。
#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue {
    Null,
    Bool(bool),
    Int32(i32),
    Int64(i64),
    Float64(f64),
    Utf8(String),
    Bytes(Vec<u8>),
    /// 自 1970-01-01 的天数
    Date32(i32),
    /// 自 Unix epoch 的毫秒数
    TimestampMs(i64),
}

impl SqlValue {
    pub fn is_null(&self) -> bool {
        matches!(self, SqlValue::Null)
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            SqlValue::Null => "unknown",
            SqlValue::Bool(_) => "boolean",
            SqlValue::Int32(_) => "int4",
            SqlValue::Int64(_) => "int8",
            SqlValue::Float64(_) => "float8",
            SqlValue::Utf8(_) => "text",
            SqlValue::Bytes(_) => "bytea",
            SqlValue::Date32(_) => "date",
            SqlValue::TimestampMs(_) => "timestamp",
        }
    }
}

/// 列元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnMeta {
    pub name: String,
    pub ty: ColType,
}

/// 行集（**纯 Rust，无 Arrow**；dendro-core 的 Arrow 版由适配层互转）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecordSet {
    pub columns: Vec<ColumnMeta>,
    pub rows: Vec<Vec<SqlValue>>,
}

impl RecordSet {
    pub fn empty(columns: Vec<ColumnMeta>) -> Self {
        Self {
            columns,
            rows: vec![],
        }
    }

    pub fn total_rows(&self) -> usize {
        self.rows.len()
    }

    /// 文本行（协议 text 格式），None=列内 NULL。
    pub fn text_rows(&self) -> Vec<Vec<Option<String>>> {
        self.rows
            .iter()
            .map(|r| {
                r.iter()
                    .map(|c| {
                        if c.is_null() {
                            None
                        } else {
                            Some(to_text(c.clone()))
                        }
                    })
                    .collect()
            })
            .collect()
    }
}

/// 值 → 协议文本（对齐 `dendro_core::sql::expr::to_text`）。
pub fn to_text(v: SqlValue) -> String {
    match v {
        SqlValue::Null => String::new(),
        SqlValue::Bool(b) => b.to_string(),
        SqlValue::Int32(i) => i.to_string(),
        SqlValue::Int64(i) => i.to_string(),
        SqlValue::Float64(f) => format_f64(f),
        SqlValue::Utf8(s) => s,
        SqlValue::Bytes(b) => b.iter().map(|x| *x as char).collect(),
        SqlValue::Date32(d) => format_date(d),
        SqlValue::TimestampMs(t) => format_ts_ms(t),
    }
}

/// `exec` / `exec_prepared` 的输出。
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    /// DDL/DML：tag 形如 `"INSERT 0 3"` / `"CREATE TABLE"`。
    Command { tag: String, affected: u64 },
    Rows(RecordSet),
}

/// 流式结果输出口：wire 层/代理按行写出，`row` 可以阻塞（socket 写回压）。
///
/// 实现必须处理有界内存：生产方在 `row` 返回前不应继续缓冲下一行；
/// 消费方通过阻塞/错误把背压传回上游（数据库、代理或内存运行时）。
pub trait OutputSink {
    /// 一条无结果集的命令输出（DDL/DML 等）。
    fn command(&mut self, tag: &str, affected: u64) -> WireResult<()>;
    /// 开始一个结果集；随后会有 0..N 次 `row`，最后 `end_rows`。
    fn begin_rows(&mut self, columns: &[ColumnMeta]) -> WireResult<()>;
    /// 输出一行；调用方可在此阻塞以施加背压。
    fn row(&mut self, row: &[SqlValue]) -> WireResult<()>;
    /// 结束当前结果集。
    fn end_rows(&mut self) -> WireResult<()>;
}

/// 把一个完整 `Output` 推入 sink（默认流式实现用）。
pub fn emit_output_to_sink(out: Output, sink: &mut dyn OutputSink) -> WireResult<()> {
    match out {
        Output::Command { tag, affected } => sink.command(&tag, affected),
        Output::Rows(rs) => {
            sink.begin_rows(&rs.columns)?;
            for row in &rs.rows {
                sink.row(row)?;
            }
            sink.end_rows()
        }
    }
}

/// 拉取式预编译游标启动结果。
///
/// `Rows` 只表示结果列已确定，后续行通过 [`WireSession::fetch_cursor`]
/// 按页拉取（每次 `fetch_cursor` 仅调用 [`OutputSink::row`]）；`Command`
/// 表示语句无结果集已执行完成。
#[derive(Debug, Clone, PartialEq)]
pub enum CursorStart {
    Command { tag: String, affected: u64 },
    Rows { columns: Vec<ColumnMeta> },
}

/// `fetch_cursor` 后游标状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorPage {
    /// 达到本次 `max_rows` 上限，仍有后续页，游标保持打开。
    Suspended,
    /// 结果集已耗尽，游标关闭。
    Completed,
}

/// 预编译语句元数据（`prepare` 返回；对齐 `dendro_core::engine::PrepareMeta`）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrepareMeta {
    pub param_types: Vec<ColType>,
    pub result_columns: Vec<ColumnMeta>,
}

// ---------------------------------------------------------------------------
// 数值/日期/时间戳格式化（对齐 dendro_core::types）
// ---------------------------------------------------------------------------

pub fn format_f64(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{v:.0}")
    } else {
        format!("{v}")
    }
}

pub fn format_date(days: i32) -> String {
    let (y, m, d) = civil_from_days(days as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn format_ts_ms(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let hh = rem / 3_600_000;
    let mm = (rem % 3_600_000) / 60_000;
    let ss = (rem % 60_000) / 1000;
    let ms2 = rem % 1000;
    if ms2 == 0 {
        format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
    } else {
        format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}.{ms2:03}")
    }
}

/// 自 1970-01-01 的天数 → (年, 月, 日)。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// (年, 月, 日) → 自 1970-01-01 的天数（对齐 `dendro_core::types::days_from_civil`）。
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ---------------------------------------------------------------------------
// 连接数守卫（对齐 dendro_core::engine::{ConnGuard,ConnSession}）
// ---------------------------------------------------------------------------

/// 连接数守卫：PG/MySQL 两协议可共享一个计数器；accept 时 enter、连接结束 exit。
#[derive(Debug)]
pub struct ConnGuard {
    cur: AtomicUsize,
    max: usize,
    /// 因超限被拒绝的连接次数（可观测）。
    pub rejected: AtomicU64,
}

impl ConnGuard {
    pub fn new(max: usize) -> Self {
        Self {
            cur: AtomicUsize::new(0),
            max,
            rejected: AtomicU64::new(0),
        }
    }

    /// 进入连接。超限 → 53300 too_many_connections（计数器 +1）。
    pub fn enter(&self) -> WireResult<()> {
        if self.max == 0 {
            return Ok(());
        }
        match self.cur.try_update(Ordering::AcqRel, Ordering::Acquire, |c| {
            (c < self.max).then_some(c + 1)
        }) {
            Ok(_) => Ok(()),
            Err(_) => {
                self.rejected.fetch_add(1, Ordering::Relaxed);
                Err(SqlError::new(
                    "53300",
                    format!("too many connections (max {})", self.max),
                ))
            }
        }
    }

    pub fn exit(&self) {
        let _ = self.cur.try_update(Ordering::AcqRel, Ordering::Acquire, |c| {
            (c > 0).then_some(c - 1)
        });
    }

    pub fn active(&self) -> usize {
        self.cur.load(Ordering::Acquire)
    }

    pub fn max(&self) -> usize {
        self.max
    }
}

/// 连接生命周期守卫（恐慌安全）：Drop（含 panic 展开）必然 `exit()`。
#[derive(Debug)]
pub struct ConnSession {
    guard: Arc<ConnGuard>,
}

impl ConnSession {
    pub fn enter(guard: &Arc<ConnGuard>) -> WireResult<Self> {
        guard.enter()?;
        Ok(Self {
            guard: guard.clone(),
        })
    }
}

impl Drop for ConnSession {
    fn drop(&mut self) {
        self.guard.exit();
    }
}

// ---------------------------------------------------------------------------
// WireSession（从 dendro-core::engine::WireSession 下沉；形状对齐）
// ---------------------------------------------------------------------------

/// wire 层与引擎的唯一接缝。**Send**。
///
/// SQL 解析/改写/发射**在实现方内部**（C2=B：`dendro-parse→dendro-ir`；
/// 模式1 `emit_target_sql`→目标库；模式2 输出 IR）。
pub trait WireSession: Send {
    /// 执行一条（可能含多语句的）SQL 字符串，返回输出序列。
    fn exec(&mut self, sql: &str) -> WireResult<Vec<Output>>;

    /// 流式执行 SQL：边产生边推入 `sink`，返回产生的 Output 数量
    /// （0 表示空语句）。默认实现基于 `exec` 物化后逐行推送；代理/客户端
    /// 实现应覆盖它以逐行读取上游并传播背压。
    fn exec_stream(&mut self, sql: &str, sink: &mut dyn OutputSink) -> WireResult<usize> {
        let outputs = self.exec(sql)?;
        let count = outputs.len();
        for out in outputs {
            emit_output_to_sink(out, sink)?;
        }
        Ok(count)
    }

    /// 方言声明（**传输适配器唯一赋值点**，连接建立时一次）：
    /// pgwire=`Pg` / mywire=`MySql`（gate 仅处理 wire 方言）。
    /// 默认 no-op 供 mock。
    fn set_dialect(&mut self, _d: SqlDialect) {}

    /// 会话用户（pgwire startup 后注入）。默认 no-op。
    fn set_user(&mut self, _user: &str) {}

    /// 取消令牌（语句取消）。默认返回 dummy 供 mock。
    fn cancel_token(&self) -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }

    /// 预编译。
    fn prepare(&mut self, name: &str, sql: &str, hint: &[ColType]) -> WireResult<PrepareMeta>;

    /// 执行预编译。
    fn exec_prepared(&mut self, name: &str, params: &[SqlValue]) -> WireResult<Output>;

    /// 流式执行预编译语句（默认物化后逐行推送；代理/客户端实现应流式转发）。
    fn exec_prepared_stream(
        &mut self,
        name: &str,
        params: &[SqlValue],
        sink: &mut dyn OutputSink,
    ) -> WireResult<()> {
        let out = self.exec_prepared(name, params)?;
        emit_output_to_sink(out, sink)
    }

    /// 打开拉取式预编译游标（PG portal / MySQL server cursor）。
    ///
    /// - `cursor` 是调用方选择的游标 id（例如 PG portal 名 / MySQL 语句游标 id）；
    /// - 返回 `Ok(None)` 表示实现不支持拉取式游标，调用方可回退到物化路径；
    /// - `Rows` 后必须通过 [`Self::fetch_cursor`] 逐页拉取，`Completed` 时自动关闭；
    /// - 默认实现返回 `Ok(None)`。
    fn open_prepared_cursor(
        &mut self,
        cursor: &str,
        name: &str,
        params: &[SqlValue],
    ) -> WireResult<Option<CursorStart>> {
        let _ = (cursor, name, params);
        Ok(None)
    }

    /// 拉取游标至多 `max_rows` 行（`0` 表示不拉取行，只探测状态；
    /// `usize::MAX` 表示拉取到耗尽），仅调用 `sink.row`。
    ///
    /// 达到上限且仍有剩余行返回 `Suspended`（保持游标打开）；耗尽返回
    /// `Completed`（关闭游标）。默认实现不支持拉取式游标。
    fn fetch_cursor(
        &mut self,
        cursor: &str,
        max_rows: usize,
        sink: &mut dyn OutputSink,
    ) -> WireResult<CursorPage> {
        let _ = (cursor, max_rows, sink);
        Err(SqlError::not_supported(
            "prepared cursor streaming is not supported by this session",
        ))
    }

    /// 关闭游标（已完成则无操作）；未完成的游标实现应尽量排空/丢弃后
    /// 保持底层连接可用，或在失败时将连接标记为不可复用。
    fn close_cursor(&mut self, cursor: &str) -> WireResult<()> {
        let _ = cursor;
        Ok(())
    }

    /// 关闭预编译。
    fn close_prepared(&mut self, name: &str);

    /// 重置会话状态（COM_RESET_CONNECTION）：关闭预编译后调用。
    /// 实现方应清空变量/临时表并回滚未提交事务；默认 no-op 供 mock。
    fn reset(&mut self) {}

    /// ReadyForQuery 事务状态：`b'I'` 空闲 / `b'T'` 事务中 / `b'E'` 失败事务。
    fn txn_status(&self) -> u8 {
        b'I'
    }
}

// ---------------------------------------------------------------------------
// 测试：mock WireSession 证明 trait 可实现 + 默认方法 + 工具函数（不依赖 dendro-core）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MockSession {
        dialect: Option<SqlDialect>,
        user: Option<String>,
        prepared: Vec<String>,
    }

    impl WireSession for MockSession {
        fn exec(&mut self, sql: &str) -> WireResult<Vec<Output>> {
            Ok(vec![Output::Command {
                tag: format!("MOCK ({sql})"),
                affected: 0,
            }])
        }

        fn set_dialect(&mut self, d: SqlDialect) {
            self.dialect = Some(d);
        }

        fn set_user(&mut self, user: &str) {
            self.user = Some(user.to_string());
        }

        fn prepare(&mut self, name: &str, _sql: &str, _hint: &[ColType]) -> WireResult<PrepareMeta> {
            self.prepared.push(name.to_string());
            Ok(PrepareMeta::default())
        }

        fn exec_prepared(&mut self, _name: &str, _params: &[SqlValue]) -> WireResult<Output> {
            Ok(Output::Rows(RecordSet::default()))
        }

        fn close_prepared(&mut self, name: &str) {
            self.prepared.retain(|n| n != name);
        }
    }

    #[test]
    fn mock_session_works_and_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<MockSession>();

        let mut s = MockSession::default();
        s.set_dialect(SqlDialect::Pg);
        s.set_user("alice");
        assert_eq!(s.dialect, Some(SqlDialect::Pg));
        assert_eq!(s.user.as_deref(), Some("alice"));
        assert!(!s.cancel_token().load(Ordering::SeqCst));
        assert_eq!(s.txn_status(), b'I');

        let out = s.exec("SELECT 1").unwrap();
        assert_eq!(out.len(), 1);
        s.prepare("p", "SELECT $1", &[ColType::Int64]).unwrap();
        assert_eq!(s.prepared, vec!["p".to_string()]);
        s.close_prepared("p");
        assert!(s.prepared.is_empty());
    }

    #[test]
    fn recordset_text_rows_and_totals() {
        let rs = RecordSet {
            columns: vec![ColumnMeta {
                name: "n".into(),
                ty: ColType::Int64,
            }],
            rows: vec![vec![SqlValue::Int64(1)], vec![SqlValue::Null]],
        };
        assert_eq!(rs.total_rows(), 2);
        let rows = rs.text_rows();
        assert_eq!(rows[0][0].as_deref(), Some("1"));
        assert!(rows[1][0].is_none());
    }

    #[test]
    fn format_and_civil_roundtrip() {
        assert_eq!(format_f64(2.0), "2");
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(format_date(0), "1970-01-01");
        assert_eq!(format_ts_ms(0), "1970-01-01 00:00:00");
    }

    #[test]
    fn conn_guard_enforces_limit_and_releases() {
        let g = Arc::new(ConnGuard::new(1));
        let s1 = ConnSession::enter(&g).unwrap();
        assert_eq!(g.active(), 1);
        assert!(g.enter().is_err());
        drop(s1);
        assert_eq!(g.active(), 0);
        assert!(g.enter().is_ok());
    }

    #[test]
    fn sql_dialect_and_sql_error_reused() {
        assert_ne!(SqlDialect::Pg, SqlDialect::MySql);
        let e = SqlError::undefined_table("no such table");
        assert_eq!(e.state, "42P01");
    }
}
