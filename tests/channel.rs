//! IR channel contract: standard (`std.*`) vs dialect (`pg.*` / `mysql.*` /
//! `sqlite.*` / `duckdb.*`) namespaces, validated against registered op metadata.

use dendro_ir::channel::{channel_of_op, check_channel, Channel, Dialect};

#[test]
fn registered_ops_classify_into_expected_channels() {
    assert_eq!(channel_of_op("std.scan").unwrap(), Channel::Standard);
    assert_eq!(channel_of_op("std.filter").unwrap(), Channel::Standard);
    assert_eq!(channel_of_op("std.return").unwrap(), Channel::Standard);

    assert_eq!(
        channel_of_op("pg.distinct_on").unwrap(),
        Channel::Dialect(Dialect::Pg)
    );
    assert_eq!(
        channel_of_op("pg.returning").unwrap(),
        Channel::Dialect(Dialect::Pg)
    );
    assert_eq!(
        channel_of_op("mysql.on_duplicate_key_update").unwrap(),
        Channel::Dialect(Dialect::Mysql)
    );
    assert_eq!(
        channel_of_op("sqlite.indexed_by").unwrap(),
        Channel::Dialect(Dialect::Sqlite)
    );
    assert_eq!(
        channel_of_op("duckdb.qualify").unwrap(),
        Channel::Dialect(Dialect::Duckdb)
    );
    assert_eq!(
        channel_of_op("duckdb.token").unwrap(),
        Channel::Dialect(Dialect::Duckdb)
    );
}

#[test]
fn channel_check_accepts_matching_namespace_and_rejects_cross_channel() {
    assert!(check_channel(Channel::Standard, "std.scan").is_ok());
    assert!(check_channel(Channel::Standard, "pg.distinct_on").is_err());
    assert!(check_channel(Channel::Standard, "mysql.on_duplicate_key_update").is_err());

    let pg = Channel::Dialect(Dialect::Pg);
    assert!(check_channel(pg, "pg.distinct_on").is_ok());
    assert!(check_channel(pg, "std.scan").is_err());
    assert!(check_channel(pg, "mysql.on_duplicate_key_update").is_err());

    let mysql = Channel::Dialect(Dialect::Mysql);
    assert!(check_channel(mysql, "mysql.on_duplicate_key_update").is_ok());
    assert!(check_channel(mysql, "pg.distinct_on").is_err());

    let sqlite = Channel::Dialect(Dialect::Sqlite);
    assert!(check_channel(sqlite, "sqlite.indexed_by").is_ok());
    assert!(check_channel(sqlite, "std.scan").is_err());

    let duckdb = Channel::Dialect(Dialect::Duckdb);
    assert!(check_channel(duckdb, "duckdb.qualify").is_ok());
    assert!(check_channel(duckdb, "sqlite.indexed_by").is_err());
}

#[test]
fn unregistered_ops_are_rejected_by_both_classifier_and_check() {
    assert!(channel_of_op("std.not_registered").is_err());
    assert!(channel_of_op("not.registered").is_err());
    assert!(check_channel(Channel::Standard, "std.not_registered").is_err());
    assert!(check_channel(Channel::Dialect(Dialect::Pg), "pg.not_registered").is_err());
}

#[test]
fn dialect_names_and_prefixes_are_canonical() {
    for dialect in [Dialect::Pg, Dialect::Mysql, Dialect::Sqlite, Dialect::Duckdb] {
        assert_eq!(dialect.name(), dialect.op_prefix());
        assert_eq!(Dialect::from_name(dialect.name()), Some(dialect));
        assert_eq!(dialect.to_string(), dialect.name());
        assert_eq!(Channel::Dialect(dialect).dialect(), Some(dialect));
    }
    assert_eq!(Dialect::from_name("postgres"), None);
    assert_eq!(Channel::Standard.dialect(), None);
}
