//! The connection to the server, with or without TLS.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use rustls::crypto::aws_lc_rs;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

pub enum Stream {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Stream {
    /// Blocks until connected.
    pub fn open(addr: impl ToSocketAddrs) -> io::Result<Self> {
        open_tcp(addr).map(Stream::Plain)
    }

    /// Blocks until connected and the certificate is verified for `name`.
    /// Without a `config`, trusts the certificate authorities of the system.
    pub fn open_tls(addr: impl ToSocketAddrs, name: ServerName<'static>, config: Option<Arc<ClientConfig>>) -> io::Result<Self> {
        let config = match config {
            Some(config) => config,
            None => system_config()?,
        };
        let mut connection = ClientConnection::new(config, name).map_err(io::Error::other)?;
        let mut tcp = open_tcp(addr)?;

        tcp.set_read_timeout(Some(CONNECT_TIMEOUT))?;
        tcp.set_write_timeout(Some(CONNECT_TIMEOUT))?;
        while connection.is_handshaking() {
            connection.complete_io(&mut tcp).map_err(|e| match e.kind() {
                ErrorKind::WouldBlock | ErrorKind::TimedOut => io::Error::new(ErrorKind::TimedOut, "TLS handshake timed out"),
                kind => io::Error::new(kind, format!("TLS handshake failed: {e}")),
            })?;
        }
        Ok(Stream::Tls(Box::new(StreamOwned::new(connection, tcp))))
    }

    pub fn set_nonblocking(&self) -> io::Result<()> {
        match self {
            Stream::Plain(tcp) => tcp.set_nonblocking(true),
            Stream::Tls(tls) => tls.sock.set_nonblocking(true),
        }
    }

    pub fn is_tls(&self) -> bool {
        matches!(self, Stream::Tls(_))
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(tcp) => tcp.read(buf),
            Stream::Tls(tls) => match tls.read(buf) {
                // Many servers close without the TLS goodbye
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(0),
                result => result,
            },
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(tcp) => tcp.write(buf),
            Stream::Tls(tls) => tls.write(buf),
        }
    }

    /// With TLS, written data may stay in memory until this succeeds.
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(tcp) => tcp.flush(),
            Stream::Tls(tls) => tls.flush(),
        }
    }
}

fn open_tcp(addr: impl ToSocketAddrs) -> io::Result<TcpStream> {
    let mut error = io::Error::new(ErrorKind::NotFound, "Address not found");
    for addr in addr.to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(e) => error = e,
        }
    }
    Err(error)
}

fn system_config() -> io::Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if roots.is_empty() {
        return Err(io::Error::new(ErrorKind::NotFound, "No certificate authorities found in the system"));
    }
    config_with_roots(roots).map_err(io::Error::other)
}

/// Configuration that trusts only the given certificate authorities.
pub fn config_with_roots(roots: RootCertStore) -> Result<Arc<ClientConfig>, rustls::Error> {
    let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}
