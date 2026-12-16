//! 跨方言物理类型兼容判定（DESIGN §5）：`Exact | Lossy(原因) | No(原因)`。
//!
//! 原则：**有损必须显式 `Lossy`，禁止静默**；未知目标/类型一律 `No`（fail-closed）。
//! 只判定**类型可承载性**，不替代 legalization 的 op 能力表。

use crate::meta::SqlType;

/// 兼容结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compatibility {
    Exact,
    /// 可表示但有损（附带明确原因）。
    Lossy(&'static str),
    /// 不可表示（必须拒绝或走显式迁移）。
    No(&'static str),
}

impl Compatibility {
    pub fn is_exact(self) -> bool {
        matches!(self, Compatibility::Exact)
    }
    pub fn is_lossy(self) -> bool {
        matches!(self, Compatibility::Lossy(_))
    }
    pub fn reason(self) -> Option<&'static str> {
        match self {
            Compatibility::Exact => None,
            Compatibility::Lossy(r) | Compatibility::No(r) => Some(r),
        }
    }
}

/// `src` 物理类型能否作为 `target`（`"pg-16"` / `"mysql-8.0"` / `"sqlite-3.50"` /
/// `"duckdb-2.0.1"`，或裸方言名）表示。
pub fn compatible(src: &SqlType, target: &str) -> Compatibility {
    let dialect = target
        .split(['-', '_'])
        .next()
        .unwrap_or(target)
        .to_ascii_lowercase();
    match dialect.as_str() {
        "pg" | "postgres" | "postgresql" => to_pg(src),
        "mysql" | "maria" | "mariadb" => to_mysql(src),
        "sqlite" | "sqlite3" => to_sqlite(src),
        "duckdb" => to_duckdb(src),
        _ => Compatibility::No("unknown target dialect"),
    }
}

fn to_pg(src: &SqlType) -> Compatibility {
    match src {
        // PG 是类型最丰富的目标：标准类型/数组/枚举/向量(扩展)可承载。
        SqlType::Other { .. } => {
            Compatibility::No("escape-hatch type has no cross-dialect spelling")
        }
        SqlType::Int { bits: 128, .. } => Compatibility::No("PG has no 128-bit integer"),
        SqlType::Int { .. }
        | SqlType::Bool
        | SqlType::Float { .. }
        | SqlType::Decimal { .. }
        | SqlType::Text { .. }
        | SqlType::Bytes { .. }
        | SqlType::Date
        | SqlType::Time { .. }
        | SqlType::Timestamp { .. }
        | SqlType::Interval
        | SqlType::Json { .. }
        | SqlType::Uuid
        | SqlType::Enum { .. }
        | SqlType::Vector { .. }
        | SqlType::Array { .. } => Compatibility::Exact,
    }
}

fn to_mysql(src: &SqlType) -> Compatibility {
    match src {
        SqlType::Other { .. } => {
            Compatibility::No("escape-hatch type has no cross-dialect spelling")
        }
        SqlType::Int { bits: 128, .. } => Compatibility::No("MySQL has no 128-bit integer"),
        // timestamptz → DATETIME/TIMESTAMP 丢“时刻 vs 墙上时间”语义（DESIGN §5）。
        SqlType::Timestamp { instant: true, .. } => {
            Compatibility::Lossy("timestamptz -> MySQL DATETIME loses instant semantics")
        }
        // jsonb → JSON 丢归一化/key 序。
        SqlType::Json { normalized: true } => {
            Compatibility::Lossy("jsonb -> MySQL JSON loses normalization")
        }
        // 命名枚举无对应“schema 级类型”。
        SqlType::Enum { name: Some(_), .. } => {
            Compatibility::Lossy("named enum -> MySQL ENUM is inline, not a schema type")
        }
        SqlType::Interval => Compatibility::Lossy("interval -> MySQL approximation"),
        SqlType::Uuid => Compatibility::Lossy("uuid -> MySQL BINARY(16)/CHAR(36)"),
        SqlType::Array { .. } => Compatibility::No("MySQL has no array type"),
        SqlType::Vector { .. } => Compatibility::Lossy("vector -> MySQL extension-dependent"),
        SqlType::Text { .. }
        | SqlType::Bytes { .. }
        | SqlType::Bool
        | SqlType::Int { .. }
        | SqlType::Float { .. }
        | SqlType::Decimal { .. }
        | SqlType::Date
        | SqlType::Time { .. }
        | SqlType::Timestamp { instant: false, .. }
        | SqlType::Json { normalized: false }
        | SqlType::Enum { name: None, .. } => Compatibility::Exact,
    }
}

fn to_sqlite(src: &SqlType) -> Compatibility {
    match src {
        SqlType::Other { .. } => {
            Compatibility::No("escape-hatch type has no cross-dialect spelling")
        }
        // SQLite 只有 INTEGER 亲和（64 位）；无 128 位。
        SqlType::Int { bits, .. } if *bits > 64 => {
            Compatibility::No("SQLite INTEGER is 64-bit; 128-bit integer overflows")
        }
        // DESIGN §5 明确的有损：numeric 亲和大数走浮点丢精度。
        SqlType::Decimal { .. } => {
            Compatibility::Lossy("numeric -> SQLite NUMERIC affinity loses exact big decimals")
        }
        // timestamptz → 文本/整数 丢时刻语义。
        SqlType::Timestamp { instant: true, .. } => {
            Compatibility::Lossy("timestamptz -> SQLite TEXT loses instant semantics")
        }
        // 枚举 → TEXT+CHECK 丢排序。
        SqlType::Enum { .. } => {
            Compatibility::Lossy("enum -> SQLite TEXT+CHECK loses ordering")
        }
        // bytea → BLOB 64KB 上限（历史 SQLITE_MAX_LENGTH 语义）。
        SqlType::Bytes { .. } => {
            Compatibility::Lossy("bytes -> SQLite BLOB with legacy 64KB limit")
        }
        SqlType::Uuid => Compatibility::Lossy("uuid -> SQLite TEXT/BLOB affinity"),
        SqlType::Array { .. } => Compatibility::No("SQLite has no array type"),
        SqlType::Vector { .. } => Compatibility::No("SQLite has no vector type"),
        SqlType::Interval => Compatibility::Lossy("interval -> SQLite affinity"),
        SqlType::Time { .. } => Compatibility::Lossy("time -> SQLite affinity"),
        SqlType::Json { .. } => Compatibility::Lossy("json -> SQLite TEXT affinity"),
        SqlType::Bool
        | SqlType::Int { .. }
        | SqlType::Float { .. }
        | SqlType::Text { .. }
        | SqlType::Date
        | SqlType::Timestamp { instant: false, .. } => Compatibility::Exact,
    }
}

fn to_duckdb(src: &SqlType) -> Compatibility {
    match src {
        SqlType::Other { .. } => {
            Compatibility::No("escape-hatch type has no cross-dialect spelling")
        }
        SqlType::Int { .. }
        | SqlType::Bool
        | SqlType::Float { .. }
        | SqlType::Decimal { .. }
        | SqlType::Text { .. }
        | SqlType::Bytes { .. }
        | SqlType::Date
        | SqlType::Time { .. }
        | SqlType::Timestamp { .. }
        | SqlType::Interval
        | SqlType::Json { .. }
        | SqlType::Uuid
        | SqlType::Enum { .. }
        | SqlType::Vector { .. }
        | SqlType::Array { .. } => Compatibility::Exact,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pg_is_wide_but_rejects_escape_hatch() {
        assert_eq!(compatible(&SqlType::Bool, "pg-16"), Compatibility::Exact);
        assert_eq!(
            compatible(
                &SqlType::Array {
                    elem: Box::new(SqlType::Int { bits: 32, signed: true })
                },
                "pg-16"
            ),
            Compatibility::Exact
        );
        assert!(compatible(&SqlType::Other { raw: "inet".into() }, "pg-16").reason().is_some());
    }

    #[test]
    fn mysql_lossy_cases_are_explicit() {
        let ts = SqlType::Timestamp { instant: true, precision: None };
        assert!(matches!(compatible(&ts, "mysql-8.0"), Compatibility::Lossy(_)));
        assert!(matches!(
            compatible(&SqlType::Json { normalized: true }, "mysql-8.0"),
            Compatibility::Lossy(_)
        ));
        assert!(matches!(
            compatible(&SqlType::Array { elem: Box::new(SqlType::Bool) }, "mysql-8.0"),
            Compatibility::No(_)
        ));
    }

    #[test]
    fn sqlite_design_four_lossy_and_fail_closed() {
        assert!(matches!(
            compatible(&SqlType::Decimal { p: Some(38), s: Some(10) }, "sqlite-3.50"),
            Compatibility::Lossy(_)
        ));
        assert!(matches!(
            compatible(&SqlType::Timestamp { instant: true, precision: None }, "sqlite-3.50"),
            Compatibility::Lossy(_)
        ));
        assert!(matches!(
            compatible(&SqlType::Bytes { max: None }, "sqlite-3.50"),
            Compatibility::Lossy(_)
        ));
        assert!(matches!(
            compatible(&SqlType::Enum { name: None, values: vec!["a".into()] }, "sqlite-3.50"),
            Compatibility::Lossy(_)
        ));
        assert!(matches!(
            compatible(&SqlType::Int { bits: 128, signed: true }, "sqlite-3.50"),
            Compatibility::No(_)
        ));
        assert!(matches!(
            compatible(&SqlType::Bool, "oracle-23"),
            Compatibility::No(_)
        ));
    }
}
