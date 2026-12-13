//! [`NetworkService`]: the [`mirage_core::NetworkController`] implementation.
//!
//! It owns the Tokio runtime that arti, the SOCKS listener and the rotation
//! timer run on, keeps per-container routes, and enforces the Active-Stream
//! Guard: a rotation is deferred while any stream is registered as live unless
//! the caller forces it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mirage_core::{
    CircuitInfo, ContainerId, DnsMode, NetError, NetworkController, NetworkStatus, ProxyRoute,
    RotateOutcome, RotateScope, TabId, TorMode, VpnConfig, VpnKind,
};
use tokio::sync::oneshot;

use crate::chain::Chain;
use crate::dns::EncryptedResolver;
use crate::dpi::TlsSplitter;
use crate::killswitch::KillSwitch;
use crate::openvpn::{OpenVpnRunner, OvpnProfile};
use crate::socks::{self, BoxStream, Connector, SocksHandle};
use crate::tor::TorService;
use crate::wireguard::{WgConfig, WireGuardTunnel};

/// A Tokio runtime on its own thread, so dropping it never happens inside
/// another runtime's context.
pub struct NetRuntime {
    handle: tokio::runtime::Handle,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl NetRuntime {
    pub fn new() -> std::io::Result<Self> {
        let (handle_tx, handle_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = oneshot::channel();
        let thread = std::thread::Builder::new()
            .name("mirage-net-rt".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .thread_name("mirage-net-worker")
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = handle_tx.send(Err(e));
                        return;
                    }
                };
                if handle_tx.send(Ok(runtime.handle().clone())).is_err() {
                    return;
                }
                runtime.block_on(async move {
                    let _ = stop_rx.await;
                });
            })?;
        let handle = handle_rx
            .recv()
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::Other, "net runtime thread died"))?
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
        Ok(Self {
            handle,
            stop: Some(stop_tx),
            thread: Some(thread),
        })
    }

    #[must_use]
    pub fn handle(&self) -> tokio::runtime::Handle {
        self.handle.clone()
    }

    /// Run a future to completion from a synchronous caller.
    pub fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.handle.block_on(future)
    }
}

impl Drop for NetRuntime {
    fn drop(&mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Per-container route selection used by the SOCKS listener.
pub struct RouteConnector {
    tor: Arc<TorService>,
    routes: Arc<Mutex<HashMap<u64, ProxyRoute>>>,
    dpi: Arc<AtomicBool>,
}

impl RouteConnector {
    #[must_use]
    pub fn new(
        tor: Arc<TorService>,
        routes: Arc<Mutex<HashMap<u64, ProxyRoute>>>,
        dpi: Arc<AtomicBool>,
    ) -> Self {
        Self { tor, routes, dpi }
    }

    fn route_for(&self, container: ContainerId) -> ProxyRoute {
        self.routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&container.raw())
            .cloned()
            .unwrap_or_default()
    }
}

impl Connector for RouteConnector {
    fn connect(
        &self,
        container: ContainerId,
        host: String,
        port: u16,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<BoxStream, String>> + Send>>
    {
        let tor = Arc::clone(&self.tor);
        let route = self.route_for(container);
        Box::pin(async move {
            if route.tor != TorMode::Off {
                let stream = tor
                    .connect(container, host, port)
                    .await
                    .map_err(|e| e.to_string())?;
                return Ok(Box::new(stream) as BoxStream);
            }
            if !route.hops.is_empty() {
                let chain = Chain::from_route(&route)?;
                let stream = chain.connect(&host, port).await?;
                return Ok(Box::new(stream) as BoxStream);
            }
            let stream = tokio::net::TcpStream::connect((host.as_str(), port))
                .await
                .map_err(|e| format!("direct connect {host}:{port}: {e}"))?;
            Ok(Box::new(stream) as BoxStream)
        })
    }

    fn splitter(&self) -> Option<TlsSplitter> {
        if self.dpi.load(Ordering::Relaxed) {
            Some(TlsSplitter::default())
        } else {
            None
        }
    }
}

/// Mutable service state.
struct State {
    tor_enabled: bool,
    tor_bootstrapped: bool,
    vpn_active: Option<String>,
    vpn_kind: Option<VpnKind>,
    kill_switch: bool,
    dns_mode: DnsMode,
    dpi_bypass: bool,
    auto_rotate: Option<Duration>,
    last_rotate: Option<Instant>,
    circuit: Option<CircuitInfo>,
    exit_ip: Option<IpAddr>,
    latency_ms: Option<u32>,
    guarded: HashSet<u64>,
    tab_container: HashMap<TabId, ContainerId>,
    containers: BTreeSet<u64>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            tor_enabled: false,
            tor_bootstrapped: false,
            vpn_active: None,
            vpn_kind: None,
            kill_switch: false,
            dns_mode: DnsMode::System,
            dpi_bypass: false,
            auto_rotate: None,
            last_rotate: None,
            circuit: None,
            exit_ip: None,
            latency_ms: None,
            guarded: HashSet::new(),
            tab_container: HashMap::new(),
            containers: BTreeSet::new(),
        }
    }
}

struct Inner {
    tor: Arc<TorService>,
    runtime: NetRuntime,
    state: Mutex<State>,
    routes: Arc<Mutex<HashMap<u64, ProxyRoute>>>,
    dpi_flag: Arc<AtomicBool>,
    kill: KillSwitch,
    socks: Mutex<Option<SocksHandle>>,
    socks_addr: SocketAddr,
    vpn_wg: Mutex<Option<WireGuardTunnel>>,
    vpn_ovpn: Mutex<Option<OpenVpnRunner>>,
    dns: Mutex<Option<EncryptedResolver>>,
    auto_gen: AtomicU64,
    state_dir: PathBuf,
}

/// The network controller handed to the engine.
#[derive(Clone)]
pub struct NetworkService {
    inner: Arc<Inner>,
}

/// Whether a rotation must be deferred.
#[must_use]
pub fn should_defer(guarded_streams: usize, force: bool) -> bool {
    guarded_streams > 0 && !force
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl NetworkService {
    /// Build the service: spawn the Tor worker, start the local SOCKS5
    /// listener, and prepare the kill switch. No network traffic happens until
    /// [`bootstrap_tor`] or a connection is attempted.
    pub fn new(state_dir: impl AsRef<Path>) -> Result<Self, NetError> {
        let state_dir = state_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&state_dir)
            .map_err(|e| NetError::Io(std::io::Error::new(e.kind(), format!("state dir: {e}"))))?;
        let tor = Arc::new(TorService::new(state_dir.join("tor"))?);
        let runtime = NetRuntime::new().map_err(|e| {
            NetError::Io(std::io::Error::new(e.kind(), format!("net runtime: {e}")))
        })?;
        let routes = Arc::new(Mutex::new(HashMap::new()));
        let dpi_flag = Arc::new(AtomicBool::new(false));
        let connector = Arc::new(RouteConnector::new(
            Arc::clone(&tor),
            Arc::clone(&routes),
            Arc::clone(&dpi_flag),
        ));
        let bind: SocketAddr = "127.0.0.1:0".parse().expect("valid loopback literal");
        let socks = runtime
            .block_on(socks::start(connector, bind))
            .map_err(|e| {
                NetError::Io(std::io::Error::new(
                    e.kind(),
                    format!("socks listener: {e}"),
                ))
            })?;
        let socks_addr = socks.addr();
        Ok(Self {
            inner: Arc::new(Inner {
                tor,
                runtime,
                state: Mutex::new(State::default()),
                routes,
                dpi_flag,
                kill: KillSwitch::for_current_user(),
                socks: Mutex::new(Some(socks)),
                socks_addr,
                vpn_wg: Mutex::new(None),
                vpn_ovpn: Mutex::new(None),
                dns: Mutex::new(None),
                auto_gen: AtomicU64::new(0),
                state_dir,
            }),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Bootstrap Tor and wait for it to be ready.
    pub fn bootstrap_tor(&self) -> Result<(), NetError> {
        let progress = self.inner.tor.bootstrap()?;
        let mut state = self.state();
        state.tor_enabled = true;
        state.tor_bootstrapped = progress.ready;
        if !progress.ready {
            return Err(NetError::TorBootstrap(format!(
                "bootstrap stopped at {:.0}%{}",
                progress.fraction * 100.0,
                progress
                    .blocked
                    .map(|b| format!(": {b}"))
                    .unwrap_or_default()
            )));
        }
        Ok(())
    }

    /// Set the route for a container.
    pub fn set_route(&self, container: ContainerId, route: ProxyRoute) {
        self.inner
            .routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(container.raw(), route);
        self.state().containers.insert(container.raw());
    }

    /// Register a container so `RotateScope::All` covers it.
    pub fn register_container(&self, container: ContainerId) {
        self.state().containers.insert(container.raw());
    }

    /// Associate a tab with a container so `RotateScope::Tab` can resolve it.
    pub fn set_tab_container(&self, tab: TabId, container: ContainerId) {
        self.state().tab_container.insert(tab, container);
    }

    /// Resolve a hostname through the configured DNS mode.
    pub fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, NetError> {
        let guard = self.inner.dns.lock().unwrap_or_else(|e| e.into_inner());
        let Some(resolver) = guard.as_ref() else {
            return Err(NetError::Dns(
                "no resolver configured; call set_dns_mode first".into(),
            ));
        };
        self.inner.runtime.block_on(resolver.resolve(host))
    }

    fn targets(&self, scope: RotateScope) -> Result<Vec<ContainerId>, NetError> {
        let state = self.state();
        match scope {
            RotateScope::All => {
                let mut targets: Vec<ContainerId> = state
                    .containers
                    .iter()
                    .map(|raw| ContainerId::new(*raw))
                    .collect();
                if targets.is_empty() {
                    targets.push(ContainerId::new(0));
                }
                Ok(targets)
            }
            RotateScope::Container(id) => Ok(vec![id]),
            RotateScope::Tab(tab) => state
                .tab_container
                .get(&tab)
                .copied()
                .map(|c| vec![c])
                .ok_or_else(|| NetError::Rotation(format!("tab {tab} has no container"))),
        }
    }
}

impl NetworkController for NetworkService {
    fn status(&self) -> NetworkStatus {
        let progress = self.inner.tor.progress();
        let state = self.state();
        NetworkStatus {
            tor_enabled: state.tor_enabled,
            tor_bootstrapped: state.tor_bootstrapped || progress.ready,
            vpn_active: state.vpn_active.clone(),
            exit_ip: state.exit_ip,
            exit_country: state.circuit.as_ref().and_then(|c| c.exit_country.clone()),
            latency_ms: state.latency_ms,
            kill_switch: state.kill_switch,
            dns: state.dns_mode,
            dpi_bypass: state.dpi_bypass,
            circuit: state.circuit.clone(),
            auto_rotate: state.auto_rotate,
        }
    }

    fn rotate(&self, scope: RotateScope, force: bool) -> Result<RotateOutcome, NetError> {
        let targets = self.targets(scope)?;
        let guarded = self.state().guarded.len();
        if should_defer(guarded, force) {
            let circuit = self.state().circuit.clone().unwrap_or_else(|| CircuitInfo {
                id: "circ-deferred".into(),
                hops: Vec::new(),
                exit_ip: None,
                exit_country: None,
                latency_ms: None,
                created_at_unix: unix_now(),
            });
            return Ok(RotateOutcome {
                circuit,
                deferred: true,
                protected_streams: guarded.min(u32::MAX as usize) as u32,
            });
        }

        let mut last: Option<CircuitInfo> = None;
        for container in &targets {
            let snapshot = self.inner.tor.rotate(*container)?;
            // Measure the real exit address of the fresh circuit. A failure
            // here does not invalidate the rotation itself.
            let measured = match self.inner.tor.exit_info(*container) {
                Ok(info) => Some(info),
                Err(e) => {
                    tracing::warn!(container = %container, error = %e, "exit probe failed");
                    None
                }
            };
            let circuit = CircuitInfo {
                id: snapshot.id,
                // arti 0.49's stable API does not expose circuit hop identities;
                // they are left empty rather than invented.
                hops: Vec::new(),
                exit_ip: measured.as_ref().and_then(|m| m.exit_ip),
                exit_country: None,
                latency_ms: measured.as_ref().and_then(|m| m.latency_ms),
                created_at_unix: snapshot.created_at_unix,
            };
            last = Some(circuit);
        }

        let circuit = last.ok_or_else(|| NetError::Rotation("no containers to rotate".into()))?;
        {
            let mut state = self.state();
            state.exit_ip = circuit.exit_ip;
            state.latency_ms = circuit.latency_ms;
            state.circuit = Some(circuit.clone());
            state.last_rotate = Some(Instant::now());
            state.tor_enabled = true;
        }
        Ok(RotateOutcome {
            circuit,
            deferred: false,
            protected_streams: 0,
        })
    }

    fn set_auto_rotate(&self, interval: Option<Duration>) -> Result<(), NetError> {
        if let Some(d) = interval {
            if d.is_zero() {
                return Err(NetError::Rotation(
                    "auto-rotate interval must be greater than zero".into(),
                ));
            }
        }
        self.state().auto_rotate = interval;
        let generation = self.inner.auto_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let Some(interval) = interval else {
            return Ok(());
        };
        let inner = Arc::clone(&self.inner);
        self.inner.runtime.handle().spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                if inner.auto_gen.load(Ordering::SeqCst) != generation {
                    break;
                }
                let service = NetworkService {
                    inner: Arc::clone(&inner),
                };
                match service.rotate(RotateScope::All, false) {
                    Ok(outcome) if outcome.deferred => {
                        tracing::info!(
                            streams = outcome.protected_streams,
                            "auto-rotation deferred by active streams"
                        );
                    }
                    Ok(_) => tracing::info!("auto-rotation completed"),
                    Err(e) => tracing::warn!(error = %e, "auto-rotation failed"),
                }
            }
        });
        Ok(())
    }

    fn connect_vpn(&self, config: VpnConfig) -> Result<(), NetError> {
        if self.state().vpn_active.is_some() {
            return Err(NetError::Vpn(
                "a VPN is already connected; disconnect it first".into(),
            ));
        }
        match config.kind {
            VpnKind::WireGuard => {
                let parsed = WgConfig::parse(&config.config).map_err(NetError::Vpn)?;
                let tunnel = self
                    .inner
                    .runtime
                    .block_on(WireGuardTunnel::start(&parsed))
                    .map_err(NetError::Vpn)?;
                *self.inner.vpn_wg.lock().unwrap_or_else(|e| e.into_inner()) = Some(tunnel);
            }
            VpnKind::OpenVpn => {
                let profile = OvpnProfile::parse(&config.config).map_err(NetError::Vpn)?;
                let runner = OpenVpnRunner::start(&profile, &self.inner.state_dir.join("openvpn"))?;
                *self
                    .inner
                    .vpn_ovpn
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(runner);
            }
        }
        let mut state = self.state();
        state.vpn_active = Some(config.name);
        state.vpn_kind = Some(config.kind);
        Ok(())
    }

    fn disconnect_vpn(&self) -> Result<(), NetError> {
        let wg = self
            .inner
            .vpn_wg
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        drop(wg);
        let ovpn = self
            .inner
            .vpn_ovpn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(runner) = ovpn {
            self.inner.runtime.block_on(runner.stop())?;
        }
        let mut state = self.state();
        state.vpn_active = None;
        state.vpn_kind = None;
        Ok(())
    }

    fn set_kill_switch(&self, enabled: bool) -> Result<(), NetError> {
        if enabled {
            self.inner.kill.engage()?;
        } else {
            self.inner.kill.release()?;
        }
        let live = self.inner.kill.verify()?;
        self.state().kill_switch = live;
        if live != enabled {
            return Err(NetError::KillSwitch);
        }
        Ok(())
    }

    fn set_dns_mode(&self, mode: DnsMode) -> Result<(), NetError> {
        let resolver = self
            .inner
            .runtime
            .block_on(EncryptedResolver::new(mode, &[]))?;
        let report = resolver.leak_check();
        if mode != DnsMode::System && !report.secure {
            return Err(NetError::Dns(format!(
                "refusing insecure DNS configuration: {}",
                report.problems.join("; ")
            )));
        }
        *self.inner.dns.lock().unwrap_or_else(|e| e.into_inner()) = Some(resolver);
        self.state().dns_mode = mode;
        Ok(())
    }

    fn set_dpi_bypass(&self, enabled: bool) -> Result<(), NetError> {
        self.inner.dpi_flag.store(enabled, Ordering::SeqCst);
        self.state().dpi_bypass = enabled;
        Ok(())
    }

    fn socks_addr(&self) -> Option<SocketAddr> {
        Some(self.inner.socks_addr)
    }

    fn guard_stream(&self, stream_id: u64) {
        self.state().guarded.insert(stream_id);
    }

    fn release_stream(&self, stream_id: u64) {
        self.state().guarded.remove(&stream_id);
    }

    fn guarded_streams(&self) -> u32 {
        self.state().guarded.len().min(u32::MAX as usize) as u32
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(runner) = self
            .vpn_ovpn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = self.runtime.block_on(runner.stop());
        }
        if let Some(socks) = self.socks.lock().unwrap_or_else(|e| e.into_inner()).take() {
            drop(socks);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_defers_only_with_live_streams() {
        assert!(!should_defer(0, false));
        assert!(should_defer(1, false));
        assert!(!should_defer(1, true));
        assert!(!should_defer(0, true));
    }

    #[test]
    fn default_state_is_direct() {
        let state = State::default();
        assert!(!state.tor_enabled);
        assert_eq!(state.dns_mode, DnsMode::System);
        assert!(state.circuit.is_none());
        assert!(state.guarded.is_empty());
    }

    #[test]
    fn route_connector_defaults_to_direct() {
        let tor =
            Arc::new(TorService::new(std::env::temp_dir().join("mirage-net-test-tor")).unwrap());
        let routes = Arc::new(Mutex::new(HashMap::new()));
        let connector = RouteConnector::new(tor, routes, Arc::new(AtomicBool::new(false)));
        let route = connector.route_for(ContainerId::new(3));
        assert_eq!(route.tor, TorMode::Off);
        assert!(route.hops.is_empty());
        assert!(connector.splitter().is_none());
    }
}
