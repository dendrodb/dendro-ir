//! H40/H46: real TCP gateway with and without AuthStore.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

use dendro_ir::auth::AuthStore;
use dendro_ir::crypto::{base64_decode, base64_encode, hmac_sha256, pbkdf2_sha256, sha256};
use dendro_ir::pg::{
    decode_backend, encode_frontend, serve_connection, serve_connection_auth, PgBackend,
    PgField, PgHandler, PgMessage, PgParam, OID_INT4,
};

struct Echo;

impl PgHandler for Echo {
    fn execute(&mut self, sql: &str) -> Result<(Vec<PgField>, Vec<Vec<Option<String>>>), String> {
        Ok((
            vec![PgField::text("query")],
            vec![vec![Some(sql.to_string())]],
        ))
    }
}

fn read_backend(stream: &mut TcpStream) -> PgBackend {
    let mut head = [0u8; 5];
    stream.read_exact(&mut head).expect("header");
    let length = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    let mut rest = vec![0u8; length - 4];
    stream.read_exact(&mut rest).expect("payload");
    let mut frame = head.to_vec();
    frame.extend(rest);
    decode_backend(&frame).expect("decode").0
}

#[test]
fn psql_style_client_gets_rows_over_tcp() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        serve_connection(&mut stream, &mut Echo).expect("serve");
    });

    let mut client = TcpStream::connect(addr).expect("connect");
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .expect("timeout");
    client
        .write_all(&encode_frontend(&PgMessage::Startup {
            user: "alice".into(),
            database: "app".into(),
        }))
        .expect("startup");
    assert_eq!(read_backend(&mut client), PgBackend::AuthenticationOk);
    assert!(matches!(read_backend(&mut client), PgBackend::ParameterStatus { .. }));
    assert_eq!(read_backend(&mut client), PgBackend::ReadyForQuery(b'I'));

    client
        .write_all(&encode_frontend(&PgMessage::Query("select 1".into())))
        .expect("query");
    assert!(matches!(read_backend(&mut client), PgBackend::RowDescription(_)));
    assert_eq!(
        read_backend(&mut client),
        PgBackend::DataRow(vec![Some("select 1".into())])
    );
    assert_eq!(
        read_backend(&mut client),
        PgBackend::CommandComplete("SELECT 1".into())
    );
    assert_eq!(read_backend(&mut client), PgBackend::ReadyForQuery(b'I'));

    client
        .write_all(&encode_frontend(&PgMessage::Terminate))
        .expect("terminate");
    server.join().expect("server");
}

#[test]
fn cleartext_auth_accepts_valid_credentials() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = std::thread::spawn(move || {
        let mut store = AuthStore::new();
        store.add_user("alice", "secret", ["analyst"]);
        let (mut stream, _) = listener.accept().expect("accept");
        serve_connection_auth(&mut stream, &mut Echo, Some(&store)).expect("serve");
    });

    let mut client = TcpStream::connect(addr).expect("connect");
    client
        .write_all(&encode_frontend(&PgMessage::Startup {
            user: "alice".into(),
            database: "app".into(),
        }))
        .expect("startup");
    assert_eq!(
        read_backend(&mut client),
        PgBackend::AuthenticationCleartextPassword
    );
    client
        .write_all(&encode_frontend(&PgMessage::Password("secret".into())))
        .expect("password");
    assert_eq!(read_backend(&mut client), PgBackend::AuthenticationOk);
    assert!(matches!(read_backend(&mut client), PgBackend::ParameterStatus { .. }));
    assert_eq!(read_backend(&mut client), PgBackend::ReadyForQuery(b'I'));
    client
        .write_all(&encode_frontend(&PgMessage::Terminate))
        .expect("terminate");
    server.join().expect("server");
}

#[test]
fn invalid_parameter_format_returns_08p01() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        serve_connection(&mut stream, &mut Echo).expect("serve");
    });

    let mut client = TcpStream::connect(addr).expect("connect");
    client
        .write_all(&encode_frontend(&PgMessage::Startup {
            user: "alice".into(),
            database: "app".into(),
        }))
        .expect("startup");
    assert_eq!(read_backend(&mut client), PgBackend::AuthenticationOk);
    assert!(matches!(read_backend(&mut client), PgBackend::ParameterStatus { .. }));
    assert_eq!(read_backend(&mut client), PgBackend::ReadyForQuery(b'I'));

    let mut payload = Vec::new();
    payload.extend(b"p\0");
    payload.extend(b"s\0");
    payload.extend(1i16.to_be_bytes());
    payload.extend(2i16.to_be_bytes());
    payload.extend(0i16.to_be_bytes());
    let mut frame = vec![b'B'];
    frame.extend(((payload.len() + 4) as i32).to_be_bytes());
    frame.extend(payload);
    client.write_all(&frame).expect("bind");
    match read_backend(&mut client) {
        PgBackend::Error { code, message } => {
            assert_eq!(code, "08P01");
            assert!(message.contains("invalid parameter format"), "{message}");
        }
        other => panic!("expected Error, got {other:?}"),
    }
    server.join().expect("server");
}

struct ParamEcho;

impl PgHandler for ParamEcho {
    fn execute(&mut self, sql: &str) -> Result<(Vec<PgField>, Vec<Vec<Option<String>>>), String> {
        Ok((vec![PgField::text("q")], vec![vec![Some(sql.into())]]))
    }

    fn execute_params(
        &mut self,
        _sql: &str,
        params: &[dendro_ir::scalar::Value],
    ) -> Result<(Vec<PgField>, Vec<Vec<Option<String>>>), String> {
        Ok((
            vec![PgField::text("p")],
            vec![params.iter().map(|value| Some(format!("{value:?}"))).collect()],
        ))
    }
}

#[test]
fn extended_protocol_passes_bound_values_to_the_host() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        serve_connection(&mut stream, &mut ParamEcho).expect("serve");
    });

    let mut client = TcpStream::connect(addr).expect("connect");
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .expect("timeout");
    client
        .write_all(&encode_frontend(&PgMessage::Startup {
            user: "alice".into(),
            database: "app".into(),
        }))
        .expect("startup");
    assert_eq!(read_backend(&mut client), PgBackend::AuthenticationOk);
    assert!(matches!(read_backend(&mut client), PgBackend::ParameterStatus { .. }));
    assert_eq!(read_backend(&mut client), PgBackend::ReadyForQuery(b'I'));

    client
        .write_all(&encode_frontend(&PgMessage::Parse {
            name: "s".into(),
            sql: "select $1".into(),
            param_oids: vec![OID_INT4],
        }))
        .expect("parse");
    assert_eq!(read_backend(&mut client), PgBackend::ParseComplete);
    client
        .write_all(&encode_frontend(&PgMessage::Bind {
            portal: "p".into(),
            statement: "s".into(),
            params: vec![PgParam::Binary(42i32.to_be_bytes().to_vec())],
            result_format: 0,
        }))
        .expect("bind");
    assert_eq!(read_backend(&mut client), PgBackend::BindComplete);
    client
        .write_all(&encode_frontend(&PgMessage::Execute {
            portal: "p".into(),
            max_rows: 0,
        }))
        .expect("execute");
    assert_eq!(
        read_backend(&mut client),
        PgBackend::DataRow(vec![Some("Int(42)".into())])
    );
    assert!(matches!(read_backend(&mut client), PgBackend::CommandComplete(_)));
    client
        .write_all(&encode_frontend(&PgMessage::Terminate))
        .expect("terminate");
    server.join().expect("server");
}
