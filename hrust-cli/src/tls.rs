//! The VM's TLS: `hrust::vm::Host::tls` backed by rustls (`batteries/hrust_tls.rs`,
//! the same code the hrust-std crate compiles into `hrust_rt`). The core has no TLS.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;

#[path = "../../batteries/hrust_tls.rs"]
mod hrust_tls;

struct Rustls;

struct Conn(hrust_tls::Stream);

impl hrust::vm::TlsConnector for Rustls {
    fn connect(&self, host: &str, tcp: TcpStream) -> std::io::Result<Box<dyn hrust::vm::TlsStream>> {
        Ok(Box::new(Conn(hrust_tls::connect(host, tcp)?)))
    }
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

impl hrust::vm::TlsStream for Conn {
    fn tcp(&self) -> &TcpStream {
        &self.0.sock
    }
    fn close(&mut self) -> std::io::Result<()> {
        hrust_tls::close(&mut self.0)
    }
}

/// What the CLI supplies to the VM: rustls for `hrust_rt::tls_connect`.
pub fn host() -> hrust::vm::Host {
    hrust::vm::Host { tls: Some(Arc::new(Rustls)), ..Default::default() }
}
