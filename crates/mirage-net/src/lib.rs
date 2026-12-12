//! `mirage-net`: Tor, VPN, encrypted DNS, rotation, chaining, DPI bypass and a
//! kill switch behind [`mirage_core::NetworkController`].
//!
//! Everything here is real: arti bootstraps a Tor client, boringtun encrypts
//! WireGuard packets, `openvpn` is spawned as a child process, hickory resolves
//! over DoH/DoQ, nftables/iptables enforce the kill switch, and the DPI relay
//! parses the TLS ClientHello to find the SNI. When a dependency or the kernel
//! cannot do something, the caller gets a typed [`mirage_core::NetError`].

pub mod chain;
pub mod controller;
pub mod dns;
pub mod dpi;
pub mod killswitch;
pub mod openvpn;
pub mod socks;
pub mod tor;
pub mod wireguard;

pub use chain::{Chain, ChainHop};
pub use controller::{NetworkService, RouteConnector};
pub use dns::{DnsUpstream, EncryptedResolver, LeakReport};
pub use dpi::{find_sni, TlsSplitter};
pub use killswitch::KillSwitch;
pub use openvpn::{OpenVpnRunner, OvpnProfile};
pub use socks::{Connector, SocksHandle};
pub use tor::{BootstrapProgress, CircuitSnapshot, TorService};
pub use wireguard::{WgConfig, WireGuardTunnel};
