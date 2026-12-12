//! Multi-hop proxy chaining.
//!
//! A [`Chain`] is an ordered list of hops, outermost first. Dialling opens a
//! TCP connection to hop 1 and then CONNECTs through each hop in turn until the
//! final destination is reached. SOCKS5 and HTTP CONNECT hops are supported;
//! HTTPS hops need TLS termination that this crate does not ship, and VPN hops
//! are not dialable proxies, so both are rejected with a typed error instead of
//! being silently skipped.

use std::net::SocketAddr;

use mirage_core::{ProxyHop, ProxyKind, ProxyRoute};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// One resolved hop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainHop {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub credential_ref: Option<String>,
}

impl ChainHop {
    /// Parse a [`ProxyHop`] whose `addr` is `host:port`.
    pub fn parse(hop: &ProxyHop) -> Result<Self, String> {
        let (host, port) = split_host_port(&hop.addr)
            .ok_or_else(|| format!("hop address {:?} is not host:port", hop.addr))?;
        Ok(Self {
            kind: hop.kind,
            host,
            port,
            credential_ref: hop.credential_ref.clone(),
        })
    }

    /// `host:port` for display and dialling.
    #[must_use]
    pub fn addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// Split `host:port`, including bracketed IPv6 (`[::1]:1080`).
#[must_use]
pub fn split_host_port(addr: &str) -> Option<(String, u16)> {
    let addr = addr.trim();
    if let Some(rest) = addr.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = tail.strip_prefix(':')?.parse().ok()?;
        return Some((host.to_string(), port));
    }
    let (host, port) = addr.rsplit_once(':')?;
    if host.is_empty() {
        return None;
    }
    Some((host.to_string(), port.parse().ok()?))
}

/// Encode a SOCKS5 CONNECT request for a domain name.
#[must_use]
pub fn encode_socks5_connect(host: &str, port: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(7 + host.len());
    out.extend_from_slice(&[0x05, 0x01, 0x00]);
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        out.push(0x01);
        out.extend_from_slice(&ip.octets());
    } else if let Ok(ip) = host.parse::<std::net::Ipv6Addr>() {
        out.push(0x04);
        out.extend_from_slice(&ip.octets());
    } else {
        out.push(0x03);
        out.push(host.len().min(255) as u8);
        out.extend_from_slice(&host.as_bytes()[..host.len().min(255)]);
    }
    out.extend_from_slice(&port.to_be_bytes());
    out
}

/// Encode an HTTP CONNECT request.
#[must_use]
pub fn encode_http_connect(host: &str, port: u16) -> String {
    format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\nProxy-Connection: keep-alive\r\n\r\n")
}

/// An ordered chain of hops.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chain {
    hops: Vec<ChainHop>,
}

impl Chain {
    #[must_use]
    pub fn new(hops: Vec<ChainHop>) -> Self {
        Self { hops }
    }

    /// Build from a container's [`ProxyRoute`].
    pub fn from_route(route: &ProxyRoute) -> Result<Self, String> {
        let hops = route
            .hops
            .iter()
            .map(ChainHop::parse)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { hops })
    }

    #[must_use]
    pub fn hops(&self) -> &[ChainHop] {
        &self.hops
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.hops.is_empty()
    }

    /// The order in which endpoints are dialled: every hop, then the target.
    #[must_use]
    pub fn dial_order(&self, target: &str) -> Vec<String> {
        let mut order: Vec<String> = self.hops.iter().map(ChainHop::addr).collect();
        order.push(target.to_string());
        order
    }

    /// Dial the chain and return a stream to `target_host:target_port`.
    pub async fn connect(
        &self,
        target_host: &str,
        target_port: u16,
    ) -> Result<TcpStream, String> {
        if self.hops.is_empty() {
            return TcpStream::connect((target_host, target_port))
                .await
                .map_err(|e| format!("direct connect {target_host}:{target_port}: {e}"));
        }
        for hop in &self.hops {
            match hop.kind {
                ProxyKind::Https => {
                    return Err(format!(
                        "hop {} is HTTPS: TLS termination for proxy hops is not implemented",
                        hop.addr()
                    ));
                }
                ProxyKind::WireGuard | ProxyKind::OpenVpn => {
                    return Err(format!(
                        "hop {} is a VPN profile, not a dialable proxy",
                        hop.addr()
                    ));
                }
                ProxyKind::Socks5 | ProxyKind::Http => {}
            }
        }
        let first = &self.hops[0];
        let mut stream = TcpStream::connect((first.host.as_str(), first.port))
            .await
            .map_err(|e| format!("connect hop 1 {}: {e}", first.addr()))?;
        stream.set_nodelay(true).ok();

        for (index, hop) in self.hops.iter().enumerate() {
            let (next_host, next_port) = match self.hops.get(index + 1) {
                Some(next) => (next.host.clone(), next.port),
                None => (target_host.to_string(), target_port),
            };
            match hop.kind {
                ProxyKind::Socks5 => {
                    socks5_handshake(&mut stream, &next_host, next_port).await?;
                }
                ProxyKind::Http => {
                    http_connect(&mut stream, &next_host, next_port).await?;
                }
                ProxyKind::Https => {
                    return Err(format!(
                        "hop {} is HTTPS: TLS termination for proxy hops is not implemented",
                        hop.addr()
                    ));
                }
                ProxyKind::WireGuard | ProxyKind::OpenVpn => {
                    return Err(format!(
                        "hop {} is a VPN profile, not a dialable proxy",
                        hop.addr()
                    ));
                }
            }
        }
        Ok(stream)
    }
}

async fn socks5_handshake(
    stream: &mut TcpStream,
    host: &str,
    port: u16,
) -> Result<(), String> {
    stream
        .write_all(&[0x05, 0x01, 0x00])
        .await
        .map_err(|e| format!("socks5 greeting: {e}"))?;
    let mut method = [0u8; 2];
    stream
        .read_exact(&mut method)
        .await
        .map_err(|e| format!("socks5 method reply: {e}"))?;
    if method[0] != 0x05 || method[1] != 0x00 {
        return Err(format!(
            "socks5 proxy requires unsupported auth method {:#04x}",
            method[1]
        ));
    }
    stream
        .write_all(&encode_socks5_connect(host, port))
        .await
        .map_err(|e| format!("socks5 connect request: {e}"))?;
    let mut head = [0u8; 4];
    stream
        .read_exact(&mut head)
        .await
        .map_err(|e| format!("socks5 connect reply: {e}"))?;
    if head[0] != 0x05 {
        return Err(format!("socks5 proxy replied with version {}", head[0]));
    }
    if head[1] != 0x00 {
        return Err(format!("socks5 proxy refused CONNECT: code {:#04x}", head[1]));
    }
    let addr_len = match head[3] {
        0x01 => 4,
        0x04 => 16,
        0x03 => {
            let mut len = [0u8; 1];
            stream
                .read_exact(&mut len)
                .await
                .map_err(|e| format!("socks5 bound addr: {e}"))?;
            len[0] as usize
        }
        other => return Err(format!("socks5 proxy sent address type {other}")),
    };
    let mut skip = vec![0u8; addr_len + 2];
    stream
        .read_exact(&mut skip)
        .await
        .map_err(|e| format!("socks5 bound addr: {e}"))?;
    Ok(())
}

async fn http_connect(stream: &mut TcpStream, host: &str, port: u16) -> Result<(), String> {
    stream
        .write_all(encode_http_connect(host, port).as_bytes())
        .await
        .map_err(|e| format!("http connect request: {e}"))?;
    let mut response = Vec::new();
    let mut byte = [0u8; 1];
    while !response.ends_with(b"\r\n\r\n") {
        if response.len() > 16 * 1024 {
            return Err("http proxy response headers too large".into());
        }
        stream
            .read_exact(&mut byte)
            .await
            .map_err(|e| format!("http connect reply: {e}"))?;
        response.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&response);
    let status = text.lines().next().unwrap_or_default();
    if status.contains(" 200") {
        Ok(())
    } else {
        Err(format!("http proxy refused CONNECT: {status}"))
    }
}

/// Resolve a `host:port` string to a socket address.
pub async fn resolve_addr(addr: &str) -> Result<SocketAddr, String> {
    let mut addrs = tokio::net::lookup_host(addr)
        .await
        .map_err(|e| format!("resolve {addr}: {e}"))?;
    addrs.next().ok_or_else(|| format!("{addr} resolved to nothing"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hop(kind: ProxyKind, addr: &str) -> ProxyHop {
        ProxyHop {
            kind,
            addr: addr.to_string(),
            credential_ref: None,
        }
    }

    #[test]
    fn splits_host_port() {
        assert_eq!(
            split_host_port("127.0.0.1:1080"),
            Some(("127.0.0.1".into(), 1080))
        );
        assert_eq!(
            split_host_port("[::1]:9050"),
            Some(("::1".into(), 9050))
        );
        assert_eq!(split_host_port("nope"), None);
        assert_eq!(split_host_port(":80"), None);
    }

    #[test]
    fn chain_preserves_order() {
        let route = ProxyRoute {
            tor: mirage_core::TorMode::Off,
            hops: vec![
                hop(ProxyKind::Socks5, "10.0.0.1:1080"),
                hop(ProxyKind::Http, "10.0.0.2:8080"),
            ],
            exit_country: None,
        };
        let chain = Chain::from_route(&route).unwrap();
        assert_eq!(
            chain.dial_order("example.com:443"),
            vec![
                "10.0.0.1:1080".to_string(),
                "10.0.0.2:8080".to_string(),
                "example.com:443".to_string()
            ]
        );
    }

    #[test]
    fn socks5_request_encodes_domain() {
        let bytes = encode_socks5_connect("example.com", 443);
        assert_eq!(&bytes[..5], &[0x05, 0x01, 0x00, 0x03, 11]);
        assert_eq!(&bytes[5..16], b"example.com");
        assert_eq!(&bytes[16..], &[0x01, 0xBB]);
    }

    #[test]
    fn socks5_request_encodes_ipv4() {
        let bytes = encode_socks5_connect("192.0.2.7", 80);
        assert_eq!(&bytes[..4], &[0x05, 0x01, 0x00, 0x01]);
        assert_eq!(&bytes[4..8], &[192, 0, 2, 7]);
    }

    #[test]
    fn http_connect_request_is_well_formed() {
        let req = encode_http_connect("example.com", 443);
        assert!(req.starts_with("CONNECT example.com:443 HTTP/1.1\r\n"));
        assert!(req.ends_with("\r\n\r\n"));
    }

    #[test]
    fn rejects_non_dialable_hops() {
        let route = ProxyRoute {
            tor: mirage_core::TorMode::Off,
            hops: vec![hop(ProxyKind::Https, "10.0.0.1:443")],
            exit_country: None,
        };
        let chain = Chain::from_route(&route).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt.block_on(chain.connect("example.com", 443)).unwrap_err();
        assert!(err.contains("HTTPS"));
    }
}
