//! A local SOCKS5 listener that forwards CONNECT requests through a
//! [`Connector`] (Tor, a proxy chain, or a direct dial).
//!
//! The container is carried in the SOCKS5 username/password sub-negotiation
//! (RFC 1929): the username is `ctr-<id>` or a bare decimal id. Clients that
//! offer no authentication are mapped to container 0. This keeps the mapping
//! out of band of the destination address, so one listener can serve every
//! container while each still gets its own circuit.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;

use mirage_core::ContainerId;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Anything that can carry a byte stream.
pub trait AsyncStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncStream for T {}

/// A boxed, type-erased byte stream.
pub type BoxStream = Box<dyn AsyncStream>;

/// Resolves a container + destination into a connected stream.
pub trait Connector: Send + Sync + 'static {
    fn connect(
        &self,
        container: ContainerId,
        host: String,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<BoxStream, String>> + Send>>;

    /// When set, the first payload from the client is fragmented before it is
    /// forwarded (DPI bypass).
    fn splitter(&self) -> Option<crate::dpi::TlsSplitter> {
        None
    }
}

/// Forwards every request through a [`crate::tor::TorService`].
pub struct TorConnector {
    tor: Arc<crate::tor::TorService>,
}

impl TorConnector {
    #[must_use]
    pub fn new(tor: Arc<crate::tor::TorService>) -> Self {
        Self { tor }
    }
}

impl Connector for TorConnector {
    fn connect(
        &self,
        container: ContainerId,
        host: String,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<BoxStream, String>> + Send>> {
        let tor = Arc::clone(&self.tor);
        Box::pin(async move {
            let stream = tor
                .connect(container, host, port)
                .await
                .map_err(|e| e.to_string())?;
            Ok(Box::new(stream) as BoxStream)
        })
    }
}

/// SOCKS5 reply codes.
pub mod reply {
    pub const SUCCEEDED: u8 = 0x00;
    pub const GENERAL_FAILURE: u8 = 0x01;
    pub const NOT_ALLOWED: u8 = 0x02;
    pub const HOST_UNREACHABLE: u8 = 0x04;
    pub const COMMAND_NOT_SUPPORTED: u8 = 0x07;
    pub const ADDRESS_TYPE_NOT_SUPPORTED: u8 = 0x08;
}

const SOCKS_VERSION: u8 = 0x05;
const METHOD_NO_AUTH: u8 = 0x00;
const METHOD_USERPASS: u8 = 0x02;
const METHOD_NONE: u8 = 0xFF;
const CMD_CONNECT: u8 = 0x01;
const ATYP_IPV4: u8 = 0x01;
const ATYP_DOMAIN: u8 = 0x03;
const ATYP_IPV6: u8 = 0x04;

/// A parsed SOCKS5 greeting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Greeting {
    pub methods: Vec<u8>,
}

/// A parsed SOCKS5 request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub command: u8,
    pub host: String,
    pub port: u16,
}

/// Parse a client greeting (`VER NMETHODS METHODS..`).
pub fn parse_greeting(buf: &[u8]) -> Result<Greeting, String> {
    if buf.len() < 2 {
        return Err("greeting too short".into());
    }
    if buf[0] != SOCKS_VERSION {
        return Err(format!("unsupported socks version {}", buf[0]));
    }
    let n = buf[1] as usize;
    if buf.len() < 2 + n {
        return Err("greeting truncated".into());
    }
    Ok(Greeting {
        methods: buf[2..2 + n].to_vec(),
    })
}

/// Pick the authentication method to answer with.
#[must_use]
pub fn choose_method(greeting: &Greeting) -> u8 {
    if greeting.methods.contains(&METHOD_USERPASS) {
        METHOD_USERPASS
    } else if greeting.methods.contains(&METHOD_NO_AUTH) {
        METHOD_NO_AUTH
    } else {
        METHOD_NONE
    }
}

/// Parse the RFC 1929 username/password sub-negotiation.
pub fn parse_userpass(buf: &[u8]) -> Result<(String, String), String> {
    if buf.len() < 2 || buf[0] != 0x01 {
        return Err("bad userpass version".into());
    }
    let ulen = buf[1] as usize;
    if buf.len() < 2 + ulen + 1 {
        return Err("userpass truncated".into());
    }
    let user = String::from_utf8_lossy(&buf[2..2 + ulen]).into_owned();
    let plen = buf[2 + ulen] as usize;
    if buf.len() < 3 + ulen + plen {
        return Err("userpass password truncated".into());
    }
    let pass = String::from_utf8_lossy(&buf[3 + ulen..3 + ulen + plen]).into_owned();
    Ok((user, pass))
}

/// Map a SOCKS username to a container id. Accepts `ctr-7` and `7`.
#[must_use]
pub fn container_from_username(user: &str) -> Option<ContainerId> {
    let raw = user.strip_prefix("ctr-").unwrap_or(user);
    raw.parse::<u64>().ok().map(ContainerId::new)
}

/// Parse a SOCKS5 CONNECT request.
pub fn parse_request(buf: &[u8]) -> Result<Request, String> {
    if buf.len() < 4 {
        return Err("request too short".into());
    }
    if buf[0] != SOCKS_VERSION {
        return Err(format!("unsupported socks version {}", buf[0]));
    }
    let command = buf[1];
    let (host, offset) = match buf[3] {
        ATYP_IPV4 => {
            if buf.len() < 4 + 4 + 2 {
                return Err("ipv4 request truncated".into());
            }
            let ip = std::net::Ipv4Addr::new(buf[4], buf[5], buf[6], buf[7]);
            (ip.to_string(), 8)
        }
        ATYP_IPV6 => {
            if buf.len() < 4 + 16 + 2 {
                return Err("ipv6 request truncated".into());
            }
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&buf[4..20]);
            (std::net::Ipv6Addr::from(octets).to_string(), 20)
        }
        ATYP_DOMAIN => {
            if buf.len() < 5 {
                return Err("domain request truncated".into());
            }
            let len = buf[4] as usize;
            if buf.len() < 5 + len + 2 {
                return Err("domain name truncated".into());
            }
            (
                String::from_utf8_lossy(&buf[5..5 + len]).into_owned(),
                5 + len,
            )
        }
        other => return Err(format!("unsupported address type {other}")),
    };
    let port = u16::from_be_bytes([buf[offset], buf[offset + 1]]);
    Ok(Request {
        command,
        host,
        port,
    })
}

/// Encode the two-byte method selection message.
#[must_use]
pub fn encode_method(method: u8) -> [u8; 2] {
    [SOCKS_VERSION, method]
}

/// Encode a reply with a zeroed IPv4 bound address.
#[must_use]
pub fn encode_reply(code: u8) -> [u8; 10] {
    [
        SOCKS_VERSION,
        code,
        0x00,
        ATYP_IPV4,
        0,
        0,
        0,
        0, // BND.ADDR
        0,
        0, // BND.PORT
    ]
}

/// Encode a successful RFC 1929 auth response.
#[must_use]
pub fn encode_userpass_reply(ok: bool) -> [u8; 2] {
    [0x01, if ok { 0x00 } else { 0x01 }]
}

/// A running SOCKS5 listener.
pub struct SocksHandle {
    addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl SocksHandle {
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for SocksHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        self.task.abort();
    }
}

/// Bind and start serving. `bind` may be `127.0.0.1:0` to pick a free port.
pub async fn start<C: Connector>(
    connector: Arc<C>,
    bind: SocketAddr,
) -> std::io::Result<SocksHandle> {
    let listener = TcpListener::bind(bind).await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _peer)) = accepted else { continue };
                    let connector = Arc::clone(&connector);
                    tokio::spawn(async move {
                        if let Err(e) = serve(stream, connector).await {
                            tracing::debug!(error = %e, "socks5 connection ended");
                        }
                    });
                }
            }
        }
    });
    Ok(SocksHandle {
        addr,
        shutdown: Some(shutdown_tx),
        task,
    })
}

async fn serve<C: Connector>(mut client: TcpStream, connector: Arc<C>) -> std::io::Result<()> {
    let mut head = [0u8; 2];
    client.read_exact(&mut head).await?;
    let mut rest = vec![0u8; head[1] as usize];
    client.read_exact(&mut rest).await?;
    let mut greeting_bytes = vec![head[0], head[1]];
    greeting_bytes.extend_from_slice(&rest);
    let greeting = parse_greeting(&greeting_bytes).map_err(invalid_data)?;

    let method = choose_method(&greeting);
    client.write_all(&encode_method(method)).await?;
    if method == METHOD_NONE {
        return Ok(());
    }

    let container = if method == METHOD_USERPASS {
        let mut ver = [0u8; 2];
        client.read_exact(&mut ver).await?;
        let mut user = vec![0u8; ver[1] as usize];
        client.read_exact(&mut user).await?;
        let mut plen = [0u8; 1];
        client.read_exact(&mut plen).await?;
        let mut pass = vec![0u8; plen[0] as usize];
        client.read_exact(&mut pass).await?;
        let mut buf = vec![0x01u8, ver[1]];
        buf.extend_from_slice(&user);
        buf.push(plen[0]);
        buf.extend_from_slice(&pass);
        let (user, _pass) = parse_userpass(&buf).map_err(invalid_data)?;
        match container_from_username(&user) {
            Some(id) => {
                client.write_all(&encode_userpass_reply(true)).await?;
                id
            }
            None => {
                client.write_all(&encode_userpass_reply(false)).await?;
                return Ok(());
            }
        }
    } else {
        ContainerId::new(0)
    };

    let mut header = [0u8; 4];
    client.read_exact(&mut header).await?;
    let mut tail = match header[3] {
        ATYP_IPV4 => vec![0u8; 4 + 2],
        ATYP_IPV6 => vec![0u8; 16 + 2],
        ATYP_DOMAIN => {
            let mut len = [0u8; 1];
            client.read_exact(&mut len).await?;
            let mut v = vec![len[0]];
            v.extend_from_slice(&vec![0u8; len[0] as usize + 2]);
            v
        }
        _ => {
            client
                .write_all(&encode_reply(reply::ADDRESS_TYPE_NOT_SUPPORTED))
                .await?;
            return Ok(());
        }
    };
    client.read_exact(&mut tail).await?;
    let mut request_bytes = header.to_vec();
    request_bytes.extend_from_slice(&tail);
    let request = parse_request(&request_bytes).map_err(invalid_data)?;

    if request.command != CMD_CONNECT {
        client
            .write_all(&encode_reply(reply::COMMAND_NOT_SUPPORTED))
            .await?;
        return Ok(());
    }

    match connector
        .connect(container, request.host.clone(), request.port)
        .await
    {
        Ok(mut remote) => {
            client.write_all(&encode_reply(reply::SUCCEEDED)).await?;
            match connector.splitter() {
                Some(splitter) => {
                    crate::dpi::relay_split(&mut client, &mut remote, splitter).await?;
                }
                None => {
                    tokio::io::copy_bidirectional(&mut client, &mut remote).await?;
                }
            }
        }
        Err(e) => {
            tracing::debug!(host = %request.host, error = %e, "socks5 connect failed");
            client
                .write_all(&encode_reply(reply::HOST_UNREACHABLE))
                .await?;
        }
    }
    Ok(())
}

fn invalid_data(msg: String) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greeting_roundtrip() {
        let g = parse_greeting(&[0x05, 0x02, 0x00, 0x02]).unwrap();
        assert_eq!(g.methods, vec![0x00, 0x02]);
        assert_eq!(choose_method(&g), METHOD_USERPASS);
    }

    #[test]
    fn greeting_prefers_no_auth_when_userpass_absent() {
        let g = parse_greeting(&[0x05, 0x01, 0x00]).unwrap();
        assert_eq!(choose_method(&g), METHOD_NO_AUTH);
        let g = parse_greeting(&[0x05, 0x01, 0x01]).unwrap();
        assert_eq!(choose_method(&g), METHOD_NONE);
    }

    #[test]
    fn rejects_bad_version() {
        assert!(parse_greeting(&[0x04, 0x01, 0x00]).is_err());
        assert!(parse_greeting(&[0x05]).is_err());
    }

    #[test]
    fn parses_domain_request() {
        let mut buf = vec![0x05, 0x01, 0x00, 0x03, 11];
        buf.extend_from_slice(b"example.com");
        buf.extend_from_slice(&443u16.to_be_bytes());
        let req = parse_request(&buf).unwrap();
        assert_eq!(req.command, CMD_CONNECT);
        assert_eq!(req.host, "example.com");
        assert_eq!(req.port, 443);
    }

    #[test]
    fn parses_ipv4_request() {
        let mut buf = vec![0x05, 0x01, 0x00, 0x01, 127, 0, 0, 1];
        buf.extend_from_slice(&8080u16.to_be_bytes());
        let req = parse_request(&buf).unwrap();
        assert_eq!(req.host, "127.0.0.1");
        assert_eq!(req.port, 8080);
    }

    #[test]
    fn parses_ipv6_request() {
        let mut buf = vec![0x05, 0x01, 0x00, 0x04];
        buf.extend_from_slice(&[0u8; 15]);
        buf.push(1);
        buf.extend_from_slice(&53u16.to_be_bytes());
        let req = parse_request(&buf).unwrap();
        assert_eq!(req.host, "::1");
        assert_eq!(req.port, 53);
    }

    #[test]
    fn reply_encoding_is_socks5() {
        assert_eq!(
            encode_reply(reply::SUCCEEDED),
            [0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(encode_method(METHOD_USERPASS), [0x05, 0x02]);
        assert_eq!(encode_userpass_reply(true), [0x01, 0x00]);
        assert_eq!(encode_userpass_reply(false), [0x01, 0x01]);
    }

    #[test]
    fn username_maps_to_container() {
        assert_eq!(container_from_username("ctr-7"), Some(ContainerId::new(7)));
        assert_eq!(container_from_username("42"), Some(ContainerId::new(42)));
        assert_eq!(container_from_username("nope"), None);
    }

    #[test]
    fn userpass_roundtrip() {
        let mut buf = vec![0x01, 0x05];
        buf.extend_from_slice(b"ctr-9");
        buf.push(0x03);
        buf.extend_from_slice(b"pwd");
        let (u, p) = parse_userpass(&buf).unwrap();
        assert_eq!(u, "ctr-9");
        assert_eq!(p, "pwd");
    }
}
