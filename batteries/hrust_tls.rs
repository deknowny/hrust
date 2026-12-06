//! The TLS client behind `hrust_rt::tls_connect` (`https://` in the `ureq`
//! battery), one source for both: `hrust-cli` compiles it into the VM's host
//! connector (`run`, feature `tls`), and the hrust-std crates compile it into
//! `hrust_rt` (package `hrust-std-rt`, feature `tls`, enabled by the `ureq`
//! battery). hrust does not implement TLS itself: this is rustls
//! with the ring provider and Mozilla's root certificates (webpki-roots).
//!
//! `HRUST_TLS_TEST_ROOT` names a PEM file of extra trusted roots. It exists for
//! tests against a local server with a self-signed certificate
//! (`hrust-cli/tests/cargo_std.rs`); leave it unset otherwise.

use std::io;
use std::net::TcpStream;
use std::sync::{Arc, OnceLock};

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};

/// An established TLS connection over TCP.
pub type Stream = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

fn config() -> io::Result<Arc<rustls::ClientConfig>> {
    static C: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();
    C.get_or_init(|| {
        let mut roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        if let Some(p) = std::env::var_os("HRUST_TLS_TEST_ROOT") {
            let certs = CertificateDer::pem_file_iter(&p).map_err(|e| format!("HRUST_TLS_TEST_ROOT: {}", e))?;
            for c in certs {
                let c = c.map_err(|e| format!("HRUST_TLS_TEST_ROOT: {}", e))?;
                roots.add(c).map_err(|e| format!("HRUST_TLS_TEST_ROOT: {}", e))?;
            }
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Arc::new(cfg))
    })
    .clone()
    .map_err(io::Error::other)
}

/// The client handshake for `host` over a connected `tcp`; certificate errors
/// are `io::Error`s of kind `InvalidData`.
pub fn connect(host: &str, tcp: TcpStream) -> io::Result<Stream> {
    let name = ServerName::try_from(host.to_string()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let conn = rustls::ClientConnection::new(config()?, name).map_err(io::Error::other)?;
    let mut s = rustls::StreamOwned::new(conn, tcp);
    while s.conn.is_handshaking() {
        s.conn.complete_io(&mut s.sock)?;
    }
    Ok(s)
}

/// Send the close notification.
pub fn close(s: &mut Stream) -> io::Result<()> {
    s.conn.send_close_notify();
    s.conn.complete_io(&mut s.sock).map(|_| ())
}
