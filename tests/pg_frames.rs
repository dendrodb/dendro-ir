//! H36: frontend codec roundtrip and extended-protocol session flow.

use dendro_ir::pg::{
    decode_backend, decode_frontend, encode_backend, encode_frontend, PgBackend, PgField, PgMessage, PgParam,
    PgSession, SqlState,
};

fn roundtrip(message: PgMessage) {
    let bytes = encode_frontend(&message);
    let (decoded, consumed) = decode_frontend(&bytes).expect("decode");
    assert_eq!(decoded, message);
    assert_eq!(consumed, bytes.len());
}

#[test]
fn every_supported_frontend_message_roundtrips() {
    roundtrip(PgMessage::Startup {
        user: "alice".into(),
        database: "app".into(),
    });
    roundtrip(PgMessage::Query("select 1".into()));
    roundtrip(PgMessage::Parse {
        name: "s1".into(),
        sql: "select $1".into(),
        param_oids: vec![20],
    });
    roundtrip(PgMessage::Bind {
        portal: "p1".into(),
        statement: "s1".into(),
        params: vec![PgParam::Text("x".into()), PgParam::Null],
        result_format: 0,
    });
    roundtrip(PgMessage::Execute {
        portal: "p1".into(),
        max_rows: 10,
    });
    roundtrip(PgMessage::Sync);
    roundtrip(PgMessage::Terminate);
}

#[test]
fn startup_then_extended_query_reaches_command_complete() {
    let mut session = PgSession::new();
    let out = session.handle(PgMessage::Startup {
        user: "alice".into(),
        database: "app".into(),
    });
    assert_eq!(out.len(), 3);
    assert_eq!(out[0], PgBackend::AuthenticationOk);
    assert!(matches!(out[2], PgBackend::ReadyForQuery(b'I')));

    session.set_result(
        vec![PgField::text("id")],
        vec![vec![Some("1".into())], vec![None]],
    );
    assert_eq!(
        session.handle(PgMessage::Parse {
        name: "s1".into(),
        sql: "select $1".into(),
        param_oids: vec![],
    }),
        vec![PgBackend::ParseComplete]
    );
    assert_eq!(
        session.handle(PgMessage::Bind {
            portal: "p1".into(),
            statement: "s1".into(),
            params: vec![PgParam::Text("x".into())],
            result_format: 0,
        }),
        vec![PgBackend::BindComplete]
    );
    let described = session.handle(PgMessage::Describe {
        kind: b'P',
        name: "p1".into(),
    });
    assert!(matches!(described[0], PgBackend::RowDescription(_)));

    let out = session.handle(PgMessage::Execute {
        portal: "p1".into(),
        max_rows: 0,
    });
    assert_eq!(out[0], PgBackend::DataRow(vec![Some("1".into())]));
    assert_eq!(out[1], PgBackend::DataRow(vec![None]));
    assert_eq!(out[2], PgBackend::CommandComplete("SELECT 2".into()));
    assert_eq!(session.handle(PgMessage::Sync), vec![PgBackend::ReadyForQuery(b'I')]);
}

#[test]
fn binding_an_unknown_statement_returns_an_error() {
    let mut session = PgSession::new();
    let out = session.handle(PgMessage::Bind {
        portal: "p1".into(),
        statement: "missing".into(),
        params: vec![],
        result_format: 0,
    });
    match &out[0] {
        PgBackend::Error { code, .. } => assert_eq!(code, SqlState::UndefinedObject.code()),
        other => panic!("expected error, got {other:?}"),
    }
}

#[test]
fn error_frames_carry_sqlstate_and_checksum_free_payload() {
    let bytes = encode_backend(&PgBackend::Error {
        code: SqlState::UniqueViolation.code().into(),
        message: "duplicate key".into(),
    });
    assert_eq!(bytes[0], b'E');
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("23505"));
    assert!(text.contains("duplicate key"));
}

#[test]
fn backend_sasl_mechanisms_are_parsed_from_the_wire() {
    let mechanisms = vec!["SCRAM-SHA-256".to_string(), "SCRAM-SHA-256-PLUS".to_string()];
    let bytes = encode_backend(&PgBackend::AuthenticationSasl(mechanisms.clone()));
    let (decoded, consumed) = decode_backend(&bytes).expect("decode SASL");
    assert_eq!(consumed, bytes.len());
    assert_eq!(decoded, PgBackend::AuthenticationSasl(mechanisms));
}
