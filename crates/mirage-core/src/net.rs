//! Networking contracts: Tor, VPN, DNS, rotation, kill switch, DPI bypass.

use crate::{ContainerId, TabId};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DnsMode {
    System,
    Doh,
    Doq,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HopRole {
    Entry,
    Middle,
    Exit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CircuitHop {
    pub role: HopRole,
    pub fingerprint: String,
    pub nickname: String,
    pub country: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CircuitInfo {
    pub id: String,
    pub hops: Vec<CircuitHop>,
    pub exit_ip: Option<IpAddr>,
    pub exit_country: Option<String>,
    pub latency_ms: Option<u32>,
    pub created_at_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkStatus {
    pub tor_enabled: bool,
    pub tor_bootstrapped: bool,
    pub vpn_active: Option<String>,
    pub exit_ip: Option<IpAddr>,
    pub exit_country: Option<String>,
    pub latency_ms: Option<u32>,
    pub kill_switch: bool,
    pub dns: DnsMode,
    pub dpi_bypass: bool,
    pub circuit: Option<CircuitInfo>,
    pub auto_rotate: Option<Duration>,
}

impl Default for NetworkStatus {
    fn default() -> Self {
        Self {
            tor_enabled: false,
            tor_bootstrapped: false,
            vpn_active: None,
            exit_ip: None,
            exit_country: None,
            latency_ms: None,
            kill_switch: false,
            dns: DnsMode::System,
            dpi_bypass: false,
            circuit: None,
            auto_rotate: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RotateScope {
    All,
    Container(ContainerId),
    Tab(TabId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VpnKind {
    WireGuard,
    OpenVpn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitMode {
    Global,
    PerContainer,
    PerWorkspace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitRouting {
    pub mode: SplitMode,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

impl Default for SplitRouting {
    fn default() -> Self {
        Self {
            mode: SplitMode::Global,
            include: Vec::new(),
            exclude: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VpnConfig {
    pub kind: VpnKind,
    pub name: String,
    /// Raw config text: wg-quick INI or .ovpn profile.
    pub config: String,
    pub split: SplitRouting,
}

/// Result of a rotation request, including whether the Active-Stream Guard
/// deferred it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RotateOutcome {
    pub circuit: CircuitInfo,
    /// True when live streams/downloads caused the rotation to be deferred.
    pub deferred: bool,
    pub protected_streams: u32,
}

pub trait NetworkController: Send + Sync {
    fn status(&self) -> NetworkStatus;
    fn rotate(&self, scope: RotateScope, force: bool) -> Result<RotateOutcome, crate::NetError>;
    fn set_auto_rotate(&self, interval: Option<Duration>) -> Result<(), crate::NetError>;
    fn connect_vpn(&self, config: VpnConfig) -> Result<(), crate::NetError>;
    fn disconnect_vpn(&self) -> Result<(), crate::NetError>;
    fn set_kill_switch(&self, enabled: bool) -> Result<(), crate::NetError>;
    fn set_dns_mode(&self, mode: DnsMode) -> Result<(), crate::NetError>;
    fn set_dpi_bypass(&self, enabled: bool) -> Result<(), crate::NetError>;
    /// Local SOCKS5 endpoint the engine should point at, if any.
    fn socks_addr(&self) -> Option<SocketAddr>;
    /// Register a live stream so the Active-Stream Guard can protect it.
    fn guard_stream(&self, stream_id: u64);
    fn release_stream(&self, stream_id: u64);
    fn guarded_streams(&self) -> u32;
}
