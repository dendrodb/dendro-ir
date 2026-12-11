//! Rustls-backed TLS handshake (H47).

use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;

use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConnection, ServerConfig, ServerConnection, StreamOwned};

fn certs(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>, String> {
    rustls_pemfile::certs(&mut BufReader::new(pem))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())
}

pub fn server_config(cert_pem: &[u8], key_pem: &[u8]) -> Result<Arc<ServerConfig>, String> {
    let certs = certs(cert_pem)?;
    let key = rustls_pemfile::private_key(&mut BufReader::new(key_pem))
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "tls: missing private key".to_string())?;
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|error| error.to_string())?;
    Ok(Arc::new(config))
}

pub fn client_config(root_pem: &[u8]) -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in certs(root_pem)? {
        roots.add(cert).map_err(|error| error.to_string())?;
    }
    Ok(Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ))
}

pub struct TlsAcceptor {
    config: Arc<ServerConfig>,
}

impl TlsAcceptor {
    pub fn new(config: Arc<ServerConfig>) -> Self {
        Self { config }
    }

    pub fn accept(
        &self,
        stream: TcpStream,
    ) -> Result<StreamOwned<ServerConnection, TcpStream>, String> {
        let connection = ServerConnection::new(self.config.clone()).map_err(|error| error.to_string())?;
        let mut tls = StreamOwned::new(connection, stream);
        // Drive the handshake before returning to the caller.
        tls.conn.complete_io(&mut tls.sock).map_err(|error| error.to_string())?;
        Ok(tls)
    }
}

pub struct TlsClient {
    config: Arc<rustls::ClientConfig>,
    server_name: ServerName<'static>,
}

impl TlsClient {
    pub fn new(config: Arc<rustls::ClientConfig>, server_name: &str) -> Result<Self, String> {
        let server_name = ServerName::try_from(server_name.to_string()).map_err(|error| error.to_string())?;
        Ok(Self { config, server_name })
    }

    pub fn connect(
        &self,
        stream: TcpStream,
    ) -> Result<StreamOwned<ClientConnection, TcpStream>, String> {
        let connection = ClientConnection::new(self.config.clone(), self.server_name.clone())
            .map_err(|error| error.to_string())?;
        let mut tls = StreamOwned::new(connection, stream);
        tls.conn.complete_io(&mut tls.sock).map_err(|error| error.to_string())?;
        Ok(tls)
    }
}

/// Convenience echo used by the TLS handshake test.
pub fn echo_once<S: Read + Write>(mut stream: S) -> Result<Vec<u8>, String> {
    let mut buffer = vec![0u8; 64];
    let read = stream.read(&mut buffer).map_err(|error| error.to_string())?;
    stream.write_all(&buffer[..read]).map_err(|error| error.to_string())?;
    Ok(buffer[..read].to_vec())
}
