//! Userspace WireGuard via `boringtun` 0.7.
//!
//! [`WgConfig`] parses a real wg-quick INI file. [`WireGuardTunnel`] owns a
//! [`boringtun::noise::Tunn`] and a UDP socket, and pumps packets in both
//! directions: IP packets handed to [`WireGuardTunnel::send_ip_packet`] are
//! encrypted and written to the peer, and datagrams from the peer are
//! decrypted and delivered on [`WireGuardTunnel::recv_ip_packet`].
//!
//! [`TunDevice`] is a real Linux TUN interface (`/dev/net/tun` + `TUNSETIFF`)
//! used to bridge the OS network stack into the tunnel. It needs
//! `CAP_NET_ADMIN`; without it the caller gets a typed error instead of a
//! silently dead VPN.

use std::io;
use std::net::{IpAddr, SocketAddr};
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use boringtun::noise::{Tunn, TunnResult};
use boringtun::x25519::{PublicKey, StaticSecret};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

/// Largest datagram we will handle (max IPv4 packet).
const BUF_SIZE: usize = 65_536;

/// A parsed `Address = 10.0.0.2/32` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpNet {
    pub addr: IpAddr,
    pub prefix: u8,
}

impl IpNet {
    /// Parse `addr/prefix` (prefix optional, defaults to host route).
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let (addr, prefix) = match text.split_once('/') {
            Some((a, p)) => (
                a.parse::<IpAddr>()
                    .map_err(|e| format!("bad address {a:?}: {e}"))?,
                p.parse::<u8>()
                    .map_err(|e| format!("bad prefix {p:?}: {e}"))?,
            ),
            None => (
                text.parse::<IpAddr>()
                    .map_err(|e| format!("bad address {text:?}: {e}"))?,
                if text.contains(':') { 128 } else { 32 },
            ),
        };
        let max = if addr.is_ipv4() { 32 } else { 128 };
        if prefix > max {
            return Err(format!("prefix {prefix} out of range for {addr}"));
        }
        Ok(Self { addr, prefix })
    }
}

/// One `[Peer]` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WgPeer {
    pub public_key: [u8; 32],
    pub preshared_key: Option<[u8; 32]>,
    /// `host:port`; resolved when the tunnel starts.
    pub endpoint: String,
    pub allowed_ips: Vec<IpNet>,
    pub persistent_keepalive: Option<u16>,
}

/// A parsed wg-quick configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WgConfig {
    pub private_key: [u8; 32],
    pub addresses: Vec<IpNet>,
    pub dns: Vec<IpAddr>,
    pub mtu: Option<u16>,
    pub listen_port: Option<u16>,
    pub peer: WgPeer,
}

fn decode_key(value: &str, what: &str) -> Result<[u8; 32], String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value.trim())
        .map_err(|e| format!("{what} is not valid base64: {e}"))?;
    if bytes.len() != 32 {
        return Err(format!("{what} must be 32 bytes, got {}", bytes.len()));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

impl WgConfig {
    /// Parse a wg-quick style INI document.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut section = String::new();
        let mut private_key = None;
        let mut addresses = Vec::new();
        let mut dns = Vec::new();
        let mut mtu = None;
        let mut listen_port = None;
        let mut peer_public = None;
        let mut peer_psk = None;
        let mut endpoint = None;
        let mut allowed_ips = Vec::new();
        let mut keepalive = None;

        for (lineno, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].trim().to_ascii_lowercase();
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(format!("line {}: expected key = value", lineno + 1));
            };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            match (section.as_str(), key.as_str()) {
                ("interface", "privatekey") => private_key = Some(decode_key(value, "PrivateKey")?),
                ("interface", "address") => {
                    for part in value.split(',') {
                        addresses.push(IpNet::parse(part)?);
                    }
                }
                ("interface", "dns") => {
                    for part in value.split(',') {
                        dns.push(
                            part.trim()
                                .parse::<IpAddr>()
                                .map_err(|e| format!("bad DNS {part:?}: {e}"))?,
                        );
                    }
                }
                ("interface", "mtu") => {
                    mtu = Some(value.parse().map_err(|e| format!("bad MTU: {e}"))?)
                }
                ("interface", "listenport") => {
                    listen_port = Some(value.parse().map_err(|e| format!("bad ListenPort: {e}"))?)
                }
                ("peer", "publickey") => peer_public = Some(decode_key(value, "Peer PublicKey")?),
                ("peer", "presharedkey") => peer_psk = Some(decode_key(value, "PresharedKey")?),
                ("peer", "endpoint") => endpoint = Some(value.to_string()),
                ("peer", "allowedips") => {
                    for part in value.split(',') {
                        allowed_ips.push(IpNet::parse(part)?);
                    }
                }
                ("peer", "persistentkeepalive") => {
                    keepalive = Some(
                        value
                            .parse()
                            .map_err(|e| format!("bad PersistentKeepalive: {e}"))?,
                    )
                }
                _ => {}
            }
        }

        let private_key = private_key.ok_or("missing [Interface] PrivateKey")?;
        let public_key = peer_public.ok_or("missing [Peer] PublicKey")?;
        let endpoint = endpoint.ok_or("missing [Peer] Endpoint")?;
        if allowed_ips.is_empty() {
            return Err("missing [Peer] AllowedIPs".into());
        }
        Ok(Self {
            private_key,
            addresses,
            dns,
            mtu,
            listen_port,
            peer: WgPeer {
                public_key,
                preshared_key: peer_psk,
                endpoint,
                allowed_ips,
                persistent_keepalive: keepalive,
            },
        })
    }

    /// Resolve the peer endpoint to a socket address.
    pub async fn resolve_endpoint(&self) -> Result<SocketAddr, String> {
        let mut addrs = tokio::net::lookup_host(&self.peer.endpoint)
            .await
            .map_err(|e| format!("resolve {}: {e}", self.peer.endpoint))?;
        addrs
            .next()
            .ok_or_else(|| format!("{} resolved to no addresses", self.peer.endpoint))
    }
}

/// A running WireGuard tunnel.
pub struct WireGuardTunnel {
    outbound: mpsc::Sender<Vec<u8>>,
    inbound: parking_lot::Mutex<mpsc::Receiver<Vec<u8>>>,
    task: tokio::task::JoinHandle<()>,
    endpoint: SocketAddr,
}

impl WireGuardTunnel {
    /// Start the UDP pump. The handshake begins on the first packet (or the
    /// first keepalive tick).
    pub async fn start(config: &WgConfig) -> Result<Self, String> {
        let endpoint = config.resolve_endpoint().await?;
        let bind: SocketAddr = match endpoint {
            SocketAddr::V4(_) => (
                std::net::Ipv4Addr::UNSPECIFIED,
                config.listen_port.unwrap_or(0),
            )
                .into(),
            SocketAddr::V6(_) => (
                std::net::Ipv6Addr::UNSPECIFIED,
                config.listen_port.unwrap_or(0),
            )
                .into(),
        };
        let udp = Arc::new(
            UdpSocket::bind(bind)
                .await
                .map_err(|e| format!("bind wireguard udp: {e}"))?,
        );
        let local = udp.local_addr().map_err(|e| e.to_string())?;
        tracing::debug!(%local, %endpoint, "wireguard udp socket bound");

        let mut tunn = Tunn::new(
            StaticSecret::from(config.private_key),
            PublicKey::from(config.peer.public_key),
            config.peer.preshared_key,
            config.peer.persistent_keepalive,
            rand::random::<u32>(),
            None,
        );

        let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(256);
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>(256);
        let sock = Arc::clone(&udp);
        let task = tokio::spawn(async move {
            let mut recv_buf = vec![0u8; BUF_SIZE];
            let mut out_buf = vec![0u8; BUF_SIZE];
            let mut ticker = tokio::time::interval(Duration::from_millis(250));
            let mut peer = endpoint;
            loop {
                tokio::select! {
                    received = sock.recv_from(&mut recv_buf) => {
                        let Ok((n, from)) = received else { continue };
                        peer = from;
                        let mut offset = 0usize;
                        loop {
                            let result = tunn.decapsulate(Some(from.ip()), &recv_buf[offset..n], &mut out_buf);
                            match result {
                                TunnResult::Done => break,
                                TunnResult::Err(e) => {
                                    tracing::debug!(error = ?e, "wireguard decapsulate error");
                                    break;
                                }
                                TunnResult::WriteToNetwork(packet) => {
                                    let owned = packet.to_vec();
                                    let _ = sock.send_to(&owned, peer).await;
                                    // A repeated call with an empty datagram drains queued packets.
                                    offset = n;
                                    let again = tunn.decapsulate(Some(from.ip()), &[], &mut out_buf);
                                    match again {
                                        TunnResult::WriteToNetwork(p) => {
                                            let owned = p.to_vec();
                                            let _ = sock.send_to(&owned, peer).await;
                                        }
                                        _ => break,
                                    }
                                }
                                TunnResult::WriteToTunnelV4(packet, _) | TunnResult::WriteToTunnelV6(packet, _) => {
                                    if in_tx.send(packet.to_vec()).await.is_err() {
                                        return;
                                    }
                                    break;
                                }
                            }
                        }
                    }
                    packet = out_rx.recv() => {
                        let Some(packet) = packet else { break };
                        match tunn.encapsulate(&packet, &mut out_buf) {
                            TunnResult::WriteToNetwork(p) => {
                                let owned = p.to_vec();
                                let _ = sock.send_to(&owned, peer).await;
                            }
                            TunnResult::Err(e) => tracing::debug!(error = ?e, "wireguard encapsulate error"),
                            _ => {}
                        }
                    }
                    _ = ticker.tick() => {
                        loop {
                            match tunn.update_timers(&mut out_buf) {
                                TunnResult::WriteToNetwork(p) => {
                                    let owned = p.to_vec();
                                    let _ = sock.send_to(&owned, peer).await;
                                }
                                _ => break,
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            outbound: out_tx,
            inbound: parking_lot::Mutex::new(in_rx),
            task,
            endpoint,
        })
    }

    /// Peer endpoint the tunnel is talking to.
    #[must_use]
    pub fn endpoint(&self) -> SocketAddr {
        self.endpoint
    }

    /// Queue an IP packet for encryption and transmission.
    pub async fn send_ip_packet(&self, packet: Vec<u8>) -> Result<(), String> {
        self.outbound
            .send(packet)
            .await
            .map_err(|_| "wireguard pump stopped".to_string())
    }

    /// Receive the next decrypted IP packet, if any.
    pub async fn recv_ip_packet(&self) -> Option<Vec<u8>> {
        self.inbound.lock().recv().await
    }
}

impl Drop for WireGuardTunnel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(target_os = "linux")]
const TUNSETIFF: libc::c_ulong = 0x4004_54ca;
#[cfg(target_os = "linux")]
const IFF_TUN: libc::c_short = 0x0001;
#[cfg(target_os = "linux")]
const IFF_NO_PI: libc::c_short = 0x1000;

/// A Linux TUN interface.
#[cfg(target_os = "linux")]
pub struct TunDevice {
    fd: tokio::io::unix::AsyncFd<OwnedFd>,
    name: String,
}

#[cfg(target_os = "linux")]
impl TunDevice {
    /// Open (and create if needed) a TUN interface. Requires `CAP_NET_ADMIN`.
    pub fn open(name: &str) -> io::Result<Self> {
        if name.len() >= libc::IFNAMSIZ {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "interface name too long",
            ));
        }
        let path = std::ffi::CString::new("/dev/net/tun").unwrap();
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };

        // struct ifreq is 40 bytes on Linux; name lives at 0..16, flags at 16..18.
        let mut ifreq = [0u8; 40];
        let bytes = name.as_bytes();
        ifreq[..bytes.len()].copy_from_slice(bytes);
        let flags = (IFF_TUN | IFF_NO_PI).to_ne_bytes();
        ifreq[16..18].copy_from_slice(&flags);

        let rc = unsafe { libc::ioctl(owned.as_raw_fd(), TUNSETIFF, ifreq.as_mut_ptr()) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        let rc = unsafe { libc::fcntl(owned.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = unsafe { tokio::io::unix::AsyncFd::register(owned) }?;
        Ok(Self {
            fd,
            name: name.to_string(),
        })
    }

    /// Interface name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Read one IP packet from the interface.
    pub async fn read_packet(&self) -> io::Result<Vec<u8>> {
        loop {
            let mut guard = self.fd.readable().await?;
            let mut buf = vec![0u8; BUF_SIZE];
            match guard.try_io(|inner| {
                let n =
                    unsafe { libc::read(inner.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                if n < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    buf.truncate(n as usize);
                    Ok(())
                }
            }) {
                Ok(Ok(())) => return Ok(buf),
                Ok(Err(e)) => return Err(e),
                Err(_would_block) => continue,
            }
        }
    }

    /// Write one IP packet to the interface.
    pub async fn write_packet(&self, packet: &[u8]) -> io::Result<()> {
        loop {
            let mut guard = self.fd.writable().await?;
            match guard.try_io(|inner| {
                let n =
                    unsafe { libc::write(inner.as_raw_fd(), packet.as_ptr().cast(), packet.len()) };
                if n < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            }) {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(e)) => return Err(e),
                Err(_would_block) => continue,
            }
        }
    }
}

/// Non-Linux stub: TUN interfaces are only implemented for Linux.
#[cfg(not(target_os = "linux"))]
pub struct TunDevice {
    name: String,
}

#[cfg(not(target_os = "linux"))]
impl TunDevice {
    /// Always fails on non-Linux platforms.
    pub fn open(_name: &str) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "TUN devices are only supported on Linux",
        ))
    }

    /// Interface name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Always fails on non-Linux platforms.
    pub async fn read_packet(&self) -> io::Result<Vec<u8>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "TUN devices are only supported on Linux",
        ))
    }

    /// Always fails on non-Linux platforms.
    pub async fn write_packet(&self, _packet: &[u8]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "TUN devices are only supported on Linux",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_A: &str = "yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=";
    const KEY_B: &str = "xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=";

    fn sample() -> String {
        format!(
            "[Interface]\nPrivateKey = {KEY_A}\nAddress = 10.7.0.2/32, fd00::2/128\nDNS = 1.1.1.1, 9.9.9.9\nMTU = 1420\nListenPort = 51820\n\n[Peer]\nPublicKey = {KEY_B}\nEndpoint = engage.cloudflareclient.com:2408\nAllowedIPs = 0.0.0.0/0, ::/0\nPersistentKeepalive = 25\n"
        )
    }

    #[test]
    fn parses_wg_quick_config() {
        let cfg = WgConfig::parse(&sample()).unwrap();
        assert_eq!(cfg.addresses.len(), 2);
        assert_eq!(cfg.addresses[0], IpNet::parse("10.7.0.2/32").unwrap());
        assert_eq!(cfg.dns.len(), 2);
        assert_eq!(cfg.mtu, Some(1420));
        assert_eq!(cfg.listen_port, Some(51820));
        assert_eq!(cfg.peer.allowed_ips.len(), 2);
        assert_eq!(cfg.peer.persistent_keepalive, Some(25));
        assert_eq!(cfg.peer.endpoint, "engage.cloudflareclient.com:2408");
    }

    #[test]
    fn rejects_missing_peer_key() {
        let text = format!("[Interface]\nPrivateKey = {KEY_A}\n");
        assert!(WgConfig::parse(&text).is_err());
    }

    #[test]
    fn rejects_bad_key_length() {
        let text = "[Interface]\nPrivateKey = AAAA\n[Peer]\nPublicKey = AAAA\nEndpoint = 1.2.3.4:1\nAllowedIPs = 0.0.0.0/0\n";
        assert!(WgConfig::parse(text).is_err());
    }

    #[test]
    fn ipnet_parsing() {
        assert_eq!(
            IpNet::parse("192.0.2.1").unwrap(),
            IpNet {
                addr: "192.0.2.1".parse().unwrap(),
                prefix: 32
            }
        );
        assert!(IpNet::parse("10.0.0.0/33").is_err());
        assert!(IpNet::parse("nope").is_err());
    }

    #[test]
    fn keys_decode_to_32_bytes() {
        assert_eq!(decode_key(KEY_A, "k").unwrap().len(), 32);
    }
}
