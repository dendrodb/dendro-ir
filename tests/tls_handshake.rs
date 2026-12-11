//! H47: real rustls handshake with a CA-signed certificate.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

use dendro_ir::tls::{client_config, server_config, TlsAcceptor, TlsClient};

fn openssl(dir: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("openssl");
    assert!(output.status.success(), "openssl {args:?}: {output:?}");
}

fn generate_cert(dir: &std::path::Path) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    std::fs::write(dir.join("san.cnf"), "subjectAltName=DNS:localhost\n").expect("san");
    openssl(dir, &[
        "req", "-x509", "-newkey", "rsa:2048", "-nodes",
        "-keyout", "ca-key.pem", "-out", "ca.pem",
        "-days", "1", "-subj", "/CN=Test CA",
        "-addext", "basicConstraints=critical,CA:TRUE",
    ]);
    openssl(dir, &[
        "req", "-newkey", "rsa:2048", "-nodes",
        "-keyout", "key.pem", "-out", "server.csr",
        "-subj", "/CN=localhost",
    ]);
    openssl(dir, &[
        "x509", "-req", "-in", "server.csr",
        "-CA", "ca.pem", "-CAkey", "ca-key.pem", "-CAcreateserial",
        "-out", "cert.pem", "-days", "1", "-extfile", "san.cnf",
    ]);
    (
        std::fs::read(dir.join("cert.pem")).expect("cert"),
        std::fs::read(dir.join("key.pem")).expect("key"),
        std::fs::read(dir.join("ca.pem")).expect("ca"),
    )
}

#[test]
fn a_rustls_handshake_carries_data() {
    let dir = std::env::temp_dir().join("dendro-tls-test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let (cert, key, ca) = generate_cert(&dir);
    let server_config = server_config(&cert, &key).expect("server config");
    let client_config = client_config(&ca).expect("client config");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let acceptor = TlsAcceptor::new(server_config);
        let mut tls = acceptor.accept(stream).expect("handshake");
        let mut buffer = [0u8; 16];
        let read = tls.read(&mut buffer).expect("read");
        tls.write_all(&buffer[..read]).expect("write");
    });

    let stream = TcpStream::connect(addr).expect("connect");
    let client = TlsClient::new(client_config, "localhost").expect("client");
    let mut tls = client.connect(stream).expect("handshake");
    tls.write_all(b"ping").expect("write");
    let mut buffer = [0u8; 4];
    tls.read_exact(&mut buffer).expect("read");
    assert_eq!(&buffer, b"ping");
    server.join().expect("server");
    let _ = std::fs::remove_dir_all(&dir);
}
