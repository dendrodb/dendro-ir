//! H47: SCRAM-SHA-256 handshake through the TCP gateway.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

use dendro_ir::auth::AuthStore;
use dendro_ir::crypto::{base64_decode, base64_encode, hmac_sha256, pbkdf2_sha256, sha256};
use dendro_ir::pg::{
    decode_backend, encode_frontend, serve_connection_auth, PgBackend, PgField, PgHandler,
    PgMessage,
};

struct Echo;

impl PgHandler for Echo {
    fn execute(&mut self, sql: &str) -> Result<(Vec<PgField>, Vec<Vec<Option<String>>>), String> {
        Ok((vec![PgField::text("q")], vec![vec![Some(sql.into())]]))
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
fn scram_auth_completes_over_tcp() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = std::thread::spawn(move || {
        let mut store = AuthStore::new();
        store.add_scram_user("alice", "pencil", b"salt".to_vec(), 4096, ["analyst"]);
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
    match read_backend(&mut client) {
        PgBackend::AuthenticationSasl(mechanisms) => assert_eq!(mechanisms, vec!["SCRAM-SHA-256"]),
        other => panic!("expected SASL, got {other:?}"),
    }
    let client_first_bare = "n=alice,r=clientnonce";
    client
        .write_all(&encode_frontend(&PgMessage::SaslInitial {
            mechanism: "SCRAM-SHA-256".into(),
            data: format!("n,,{client_first_bare}").into_bytes(),
        }))
        .expect("sasl initial");
    let server_first = match read_backend(&mut client) {
        PgBackend::AuthenticationSaslContinue(data) => String::from_utf8(data).expect("utf8"),
        other => panic!("expected continue, got {other:?}"),
    };
    let attr = |name: &str| {
        server_first
            .split(',')
            .find_map(|part| {
                let (key, value) = part.split_once('=')?;
                (key == name).then(|| value.to_string())
            })
            .expect("attribute")
    };
    let nonce = attr("r");
    let salt = base64_decode(&attr("s")).expect("salt");
    let iterations: u32 = attr("i").parse().expect("iterations");
    let salted = pbkdf2_sha256(b"pencil", &salt, iterations, 32);
    let client_key = hmac_sha256(&salted, b"Client Key");
    let stored_key = sha256(&client_key);
    let without_proof = format!("c=biws,r={nonce}");
    let auth_message = format!("{client_first_bare},{server_first},{without_proof}");
    let signature = hmac_sha256(&stored_key, auth_message.as_bytes());
    let mut proof = [0u8; 32];
    for index in 0..32 {
        proof[index] = client_key[index] ^ signature[index];
    }
    let final_message = format!("{without_proof},p={}", base64_encode(&proof));
    client
        .write_all(&encode_frontend(&PgMessage::SaslResponse(final_message.into_bytes())))
        .expect("sasl response");
    assert!(matches!(read_backend(&mut client), PgBackend::AuthenticationSaslFinal(_)));
    assert_eq!(read_backend(&mut client), PgBackend::AuthenticationOk);
    assert!(matches!(read_backend(&mut client), PgBackend::ParameterStatus { .. }));
    assert_eq!(read_backend(&mut client), PgBackend::ReadyForQuery(b'I'));
    client
        .write_all(&encode_frontend(&PgMessage::Terminate))
        .expect("terminate");
    server.join().expect("server");
}

#[test]
fn unsupported_sasl_mechanism_returns_28000() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = std::thread::spawn(move || {
        let mut store = AuthStore::new();
        store.add_scram_user("alice", "pencil", b"salt".to_vec(), 4096, ["analyst"]);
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
    assert!(matches!(read_backend(&mut client), PgBackend::AuthenticationSasl(_)));
    client
        .write_all(&encode_frontend(&PgMessage::SaslInitial {
            mechanism: "SCRAM-SHA-256-PLUS".into(),
            data: b"n,,n=alice,r=nonce".to_vec(),
        }))
        .expect("sasl initial");
    match read_backend(&mut client) {
        PgBackend::Error { code, message } => {
            assert_eq!(code, "28000");
            assert!(message.contains("SCRAM-SHA-256-PLUS"), "{message}");
        }
        other => panic!("expected Error, got {other:?}"),
    }
    server.join().expect("server");
}
