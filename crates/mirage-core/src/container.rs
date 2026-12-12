//! Identity containers: the isolation unit for cookies, storage, cache,
//! fingerprint seed and network route.
//!
//! A container is the *only* thing that decides which Tor circuit / proxy chain
//! a tab uses. Two tabs in different containers must never share a cookie jar,
//! an HTTP cache partition, a fingerprint seed, or a circuit.

use crate::{ContainerId, WorkspaceId};
use serde::{Deserialize, Serialize};

/// RGBA colour used for the container chip in the glass rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl Rgba {
    pub const DEFAULT: Self = Self(0x8A, 0xB4, 0xF8, 0xFF);
    pub const WORK: Self = Self(0xF8, 0xC4, 0x6A, 0xFF);
    pub const DEV: Self = Self(0x7A, 0xE0, 0xC0, 0xFF);
    pub const STEALTH: Self = Self(0xC0, 0x8A, 0xF8, 0xFF);

    #[must_use]
    pub const fn to_css(self) -> [f32; 4] {
        [
            self.0 as f32 / 255.0,
            self.1 as f32 / 255.0,
            self.2 as f32 / 255.0,
            self.3 as f32 / 255.0,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContainerKind {
    Default,
    Work,
    Dev,
    Stealth,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TorMode {
    /// No Tor. Direct or VPN/proxy route only.
    Off,
    /// Tor with per-container isolation tokens.
    On,
    /// Tor with strict exit-node country pinning and no clearnet fallback.
    Strict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProxyKind {
    Socks5,
    Http,
    Https,
    WireGuard,
    OpenVpn,
}

/// One hop in a proxy chain. Chains are applied in order, outermost first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyHop {
    pub kind: ProxyKind,
    /// `host:port` for SOCKS/HTTP, or a profile name for VPN hops.
    pub addr: String,
    /// Reference into the encrypted vault; never a plaintext password.
    pub credential_ref: Option<String>,
}

/// The full route for a container: optional Tor plus an ordered proxy chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProxyRoute {
    pub tor: TorMode,
    pub hops: Vec<ProxyHop>,
    /// Exit country hint (ISO-3166 alpha-2) for Tor strict mode.
    pub exit_country: Option<String>,
}

impl Default for TorMode {
    fn default() -> Self {
        Self::Off
    }
}

/// Deterministic fingerprint seed inputs. The seed is hashed with the container
/// id so noise is stable per container but differs between containers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FingerprintProfile {
    pub seed: u64,
    pub canvas_noise: bool,
    pub webgl_spoof: bool,
    pub audio_noise: bool,
    pub timezone: Option<String>,
    pub locale: Option<String>,
    pub hardware_concurrency: Option<u16>,
    pub user_agent: Option<String>,
    pub screen: Option<(u32, u32)>,
}

impl Default for FingerprintProfile {
    fn default() -> Self {
        Self {
            seed: 0,
            canvas_noise: true,
            webgl_spoof: true,
            audio_noise: true,
            timezone: None,
            locale: None,
            hardware_concurrency: None,
            user_agent: None,
            screen: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Container {
    pub id: ContainerId,
    pub name: String,
    pub kind: ContainerKind,
    pub color: Rgba,
    /// RAM-only container: all state is shredded on last-tab close.
    pub ephemeral: bool,
    pub route: ProxyRoute,
    pub fingerprint: FingerprintProfile,
    /// WebRTC is blocked unless this is true (per-container allowlist).
    pub webrtc_allowed: bool,
    /// Persisted storage namespace key, e.g. `containers/ctr-3`.
    pub storage_key: String,
}

impl Container {
    #[must_use]
    pub fn new(id: ContainerId, name: impl Into<String>, kind: ContainerKind, color: Rgba) -> Self {
        let name = name.into();
        Self {
            id,
            storage_key: format!("containers/{id}"),
            name,
            kind,
            color,
            ephemeral: false,
            route: ProxyRoute::default(),
            fingerprint: FingerprintProfile::default(),
            webrtc_allowed: false,
        }
    }

    #[must_use]
    pub fn default_container(id: ContainerId) -> Self {
        Self::new(id, "Default", ContainerKind::Default, Rgba::DEFAULT)
    }
}

/// A named group of tabs that can be saved and restored as a unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub name: String,
    pub icon: Option<String>,
    pub pinned: bool,
    pub created_at_unix: u64,
}

impl Workspace {
    #[must_use]
    pub fn new(id: WorkspaceId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            icon: None,
            pinned: false,
            created_at_unix: 0,
        }
    }
}
