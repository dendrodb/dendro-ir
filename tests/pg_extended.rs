//! H46: type OIDs, Describe/Close/Flush and portal suspension.

use dendro_ir::meta::SqlType;
use dendro_ir::pg::{
    decode_binary_param, oid_for, PgBackend, PgField, PgMessage, PgParam, PgSession, OID_BOOL,
    OID_BYTEA, OID_FLOAT4, OID_FLOAT8, OID_INT4, OID_INT8, OID_TEXT, OID_TIMESTAMP,
};

#[test]
fn sql_types_map_to_postgres_oids() {
    assert_eq!(oid_for(&SqlType::Bool), OID_BOOL);
    assert_eq!(oid_for(&SqlType::Int { bits: 64, signed: true }), OID_INT8);
    assert_eq!(oid_for(&SqlType::Text { max: None, padded: false }), OID_TEXT);
    assert_eq!(oid_for(&SqlType::Decimal { p: None, s: None }), 1700);
    assert_eq!(oid_for(&SqlType::Uuid), 2950);
    let field = PgField::typed("id", &SqlType::Bool);
    assert_eq!(field.type_oid, OID_BOOL);
}

#[test]
fn describe_close_and_flush_follow_the_extended_protocol() {
    let mut session = PgSession::new();
    session.set_result(
        vec![PgField::text("id")],
        vec![vec![Some("1".into())], vec![Some("2".into())]],
    );
    session.handle(PgMessage::Parse {
        name: "s1".into(),
        sql: "select $1".into(),
    });

    let described = session.handle(PgMessage::Describe {
        kind: b'S',
        name: "s1".into(),
    });
    assert!(matches!(described[0], PgBackend::ParameterDescription(_)));
    assert!(matches!(described[1], PgBackend::RowDescription(_)));

    session.handle(PgMessage::Bind {
        portal: "p1".into(),
        statement: "s1".into(),
        params: vec![PgParam::Text("x".into())],
        result_format: 0,
    });
    assert!(session.handle(PgMessage::Flush).is_empty());

    let first = session.handle(PgMessage::Execute {
        portal: "p1".into(),
        max_rows: 1,
    });
    assert_eq!(first, vec![PgBackend::DataRow(vec![Some("1".into())])]);

    let second = session.handle(PgMessage::Execute {
        portal: "p1".into(),
        max_rows: 1,
    });
    assert_eq!(
        second,
        vec![
            PgBackend::DataRow(vec![Some("2".into())]),
            PgBackend::CommandComplete("SELECT 2".into()),
        ]
    );

    assert_eq!(
        session.handle(PgMessage::Close {
            kind: b'P',
            name: "p1".into(),
        }),
        vec![PgBackend::CloseComplete]
    );
    assert!(matches!(
        session.handle(PgMessage::Describe {
            kind: b'P',
            name: "p1".into(),
        })[0],
        PgBackend::Error { .. }
    ));
}

#[test]
fn binary_result_format_returns_network_order_values() {
    let mut session = PgSession::new();
    session.set_result(
        vec![PgField::typed("id", &SqlType::Int { bits: 64, signed: true })],
        vec![vec![Some("42".into())]],
    );
    session.handle(PgMessage::Parse {
        name: "s".into(),
        sql: "select 1".into(),
    });
    session.handle(PgMessage::Bind {
        portal: "p".into(),
        statement: "s".into(),
        params: vec![],
        result_format: 1,
    });
    let out = session.handle(PgMessage::Execute {
        portal: "p".into(),
        max_rows: 0,
    });
    match &out[0] {
        PgBackend::DataRowBinary(values) => {
            assert_eq!(values[0].as_deref(), Some(42i64.to_be_bytes().as_slice()));
        }
        other => panic!("expected binary row, got {other:?}"),
    }
}

#[test]
fn binary_parameter_formats_are_preserved_as_bytes() {
    let mut payload = Vec::new();
    payload.extend(b"p1\0");
    payload.extend(b"s1\0");
    payload.extend(1i16.to_be_bytes());
    payload.extend(1i16.to_be_bytes());
    payload.extend(1i16.to_be_bytes());
    payload.extend(4i32.to_be_bytes());
    payload.extend(42i32.to_be_bytes());
    payload.extend(0i16.to_be_bytes());
    let mut frame = vec![b'B'];
    frame.extend(((payload.len() + 4) as i32).to_be_bytes());
    frame.extend(payload);
    let (message, _) = dendro_ir::pg::decode_frontend(&frame).expect("binary bind");
    match message {
        PgMessage::Bind { params, .. } => {
            assert_eq!(
                params,
                vec![PgParam::Binary(42i32.to_be_bytes().to_vec())]
            );
            assert_eq!(
                decode_binary_param(OID_INT4, &42i32.to_be_bytes()).unwrap(),
                "42"
            );
        }
        other => panic!("expected Bind, got {other:?}"),
    }
}

#[test]
fn binary_parameter_decoding_covers_core_types() {
    assert_eq!(
        decode_binary_param(OID_INT8, &(-7i64).to_be_bytes()).unwrap(),
        "-7"
    );
    assert_eq!(
        decode_binary_param(OID_FLOAT4, &1.5f32.to_be_bytes()).unwrap(),
        "1.5"
    );
    assert_eq!(
        decode_binary_param(OID_FLOAT8, &2.25f64.to_be_bytes()).unwrap(),
        "2.25"
    );
    assert_eq!(
        decode_binary_param(OID_BOOL, &[1]).unwrap(),
        "t"
    );
    assert_eq!(
        decode_binary_param(OID_BYTEA, &[0x00, 0xff]).unwrap(),
        "\\x00ff"
    );
    assert_eq!(
        decode_binary_param(OID_TIMESTAMP, &1_700_000_000_000_000i64.to_be_bytes()).unwrap(),
        "1700000000000000"
    );
    assert_eq!(
        decode_binary_param(OID_TEXT, b"hello").unwrap(),
        "hello"
    );
    assert!(decode_binary_param(OID_INT4, &[1, 2, 3]).is_err());
    assert!(decode_binary_param(OID_BOOL, &[2]).is_err());
}

#[test]
fn invalid_parameter_format_is_rejected() {
    let mut payload = Vec::new();
    payload.extend(b"p1\0");
    payload.extend(b"s1\0");
    payload.extend(1i16.to_be_bytes());
    payload.extend(2i16.to_be_bytes());
    payload.extend(0i16.to_be_bytes());
    let mut frame = vec![b'B'];
    frame.extend(((payload.len() + 4) as i32).to_be_bytes());
    frame.extend(payload);
    let error = dendro_ir::pg::decode_frontend(&frame).expect_err("format 2 is invalid");
    assert!(error.contains("invalid parameter format"), "{error}");
}

#[test]
fn unknown_statement_describe_returns_an_error() {
    let mut session = PgSession::new();
    let out = session.handle(PgMessage::Describe {
        kind: b'S',
        name: "missing".into(),
    });
    assert!(matches!(out[0], PgBackend::Error { .. }));
}
