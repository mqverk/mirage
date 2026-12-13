//! Embedded Tor via `arti-client` 0.49.
//!
//! [`TorService`] owns a [`TorClient`] on a dedicated thread with its own
//! current-thread Tokio runtime. Callers talk to it over an unbounded command
//! channel and receive replies on one-shot channels, so the browser's runtime
//! never has to be the one arti is pinned to and a wedged bootstrap cannot
//! block the UI thread.
//!
//! Per-container isolation uses arti's [`IsolationToken`]: every
//! [`ContainerId`] maps to exactly one token, and every stream opened for that
//! container carries it. Rotating a container replaces its token, which makes
//! arti build a fresh circuit for the next stream instead of reusing the old
//! one.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arti_client::config::TorClientConfigBuilder;
use arti_client::{BootstrapBehavior, IsolationToken, StreamPrefs, TorClient};
use mirage_core::{ContainerId, NetError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tor_rtcompat::PreferredRuntime;

/// Host used to measure the real exit address of a circuit. Plain HTTP on port
/// 80 is allowed by Tor exits and returns the caller's address as text.
const EXIT_CHECK_HOST: &str = "ifconfig.me";
const EXIT_CHECK_PORT: u16 = 80;

/// A snapshot of one container's Tor circuit.
#[derive(Debug, Clone)]
pub struct CircuitSnapshot {
    pub id: String,
    pub created_at_unix: u64,
    pub exit_ip: Option<IpAddr>,
    pub latency_ms: Option<u32>,
}

/// Real bootstrap progress reported by arti.
#[derive(Debug, Clone, Default)]
pub struct BootstrapProgress {
    /// 0.0 ..= 1.0, from `BootstrapStatus::as_frac`.
    pub fraction: f32,
    pub ready: bool,
    /// Populated when arti reports it is stuck.
    pub blocked: Option<String>,
}

enum TorCmd {
    Bootstrap {
        reply: oneshot::Sender<Result<BootstrapProgress, String>>,
    },
    Progress {
        reply: oneshot::Sender<BootstrapProgress>,
    },
    Connect {
        container: u64,
        host: String,
        port: u16,
        reply: oneshot::Sender<Result<arti_client::DataStream, String>>,
    },
    Rotate {
        container: u64,
        reply: oneshot::Sender<Result<CircuitSnapshot, String>>,
    },
    ExitInfo {
        container: u64,
        reply: oneshot::Sender<Result<CircuitSnapshot, String>>,
    },
    Shutdown,
}

struct WorkerState {
    state_dir: PathBuf,
    client: Option<Arc<TorClient<PreferredRuntime>>>,
    tokens: HashMap<u64, IsolationToken>,
    created: HashMap<u64, u64>,
    serial: u64,
}

impl WorkerState {
    fn token_for(&mut self, container: u64) -> IsolationToken {
        if let Some(t) = self.tokens.get(&container) {
            return *t;
        }
        let token = IsolationToken::new();
        self.tokens.insert(container, token);
        self.created.insert(container, unix_now());
        token
    }

    fn rotate_token(&mut self, container: u64) -> CircuitSnapshot {
        let token = IsolationToken::new();
        self.tokens.insert(container, token);
        self.serial += 1;
        let created = unix_now();
        self.created.insert(container, created);
        CircuitSnapshot {
            id: format!("circ-{container}-{}", self.serial),
            created_at_unix: created,
            exit_ip: None,
            latency_ms: None,
        }
    }

    async fn ensure_client(&mut self) -> Result<Arc<TorClient<PreferredRuntime>>, String> {
        if let Some(client) = &self.client {
            return Ok(Arc::clone(client));
        }
        let cache_dir = self.state_dir.join("cache");
        std::fs::create_dir_all(&cache_dir).map_err(|e| format!("create tor cache dir: {e}"))?;
        let config = TorClientConfigBuilder::from_directories(&self.state_dir, &cache_dir)
            .build()
            .map_err(|e| format!("tor config: {e}"))?;
        let runtime = PreferredRuntime::current().map_err(|e| format!("tor runtime: {e}"))?;
        let client = TorClient::with_runtime(runtime)
            .config(config)
            .bootstrap_behavior(BootstrapBehavior::Manual)
            .create_unbootstrapped()
            .map_err(|e| format!("create tor client: {e}"))?;
        self.client = Some(Arc::clone(&client));
        Ok(client)
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Handle to the Tor worker thread.
pub struct TorService {
    tx: mpsc::UnboundedSender<TorCmd>,
    state_dir: PathBuf,
}

impl TorService {
    /// Spawn the Tor worker. No network traffic happens until [`bootstrap`]
    /// (or the first [`connect`]) is called.
    ///
    /// [`bootstrap`]: TorService::bootstrap
    /// [`connect`]: TorService::connect
    pub fn new(state_dir: impl Into<PathBuf>) -> Result<Self, NetError> {
        let state_dir = state_dir.into();
        std::fs::create_dir_all(&state_dir)
            .map_err(|e| NetError::TorBootstrap(format!("create state dir: {e}")))?;
        let (tx, rx) = mpsc::unbounded_channel();
        let dir = state_dir.clone();
        std::thread::Builder::new()
            .name("mirage-tor".into())
            .spawn(move || run_worker(rx, dir))
            .map_err(|e| NetError::TorBootstrap(format!("spawn tor thread: {e}")))?;
        Ok(Self { tx, state_dir })
    }

    /// Directory arti keeps its state and cache in.
    #[must_use]
    pub fn state_dir(&self) -> &std::path::Path {
        &self.state_dir
    }

    /// Bootstrap the client and return the final progress arti reports.
    pub fn bootstrap(&self) -> Result<BootstrapProgress, NetError> {
        let (reply, rx) = oneshot::channel();
        self.send(TorCmd::Bootstrap { reply })?;
        let progress = block_on(rx)
            .map_err(NetError::TorBootstrap)?
            .map_err(NetError::TorBootstrap)?;
        Ok(progress)
    }

    /// Current bootstrap progress without waiting for completion.
    #[must_use]
    pub fn progress(&self) -> BootstrapProgress {
        let (reply, rx) = oneshot::channel();
        if self.send(TorCmd::Progress { reply }).is_err() {
            return BootstrapProgress::default();
        }
        block_on(rx).unwrap_or_default()
    }

    /// Open a stream to `host:port` through the container's circuit.
    pub async fn connect(
        &self,
        container: ContainerId,
        host: impl Into<String>,
        port: u16,
    ) -> Result<arti_client::DataStream, NetError> {
        let (reply, rx) = oneshot::channel();
        self.send(TorCmd::Connect {
            container: container.raw(),
            host: host.into(),
            port,
            reply,
        })?;
        rx.await
            .map_err(|_| NetError::TorBootstrap("tor worker dropped the request".into()))?
            .map_err(NetError::TorBootstrap)
    }

    /// Replace the container's isolation token so the next stream uses a fresh
    /// circuit.
    pub fn rotate(&self, container: ContainerId) -> Result<CircuitSnapshot, NetError> {
        let (reply, rx) = oneshot::channel();
        self.send(TorCmd::Rotate {
            container: container.raw(),
            reply,
        })?;
        block_on(rx)
            .map_err(NetError::Rotation)?
            .map_err(NetError::Rotation)
    }

    /// Measure the real exit address of the container's circuit.
    pub fn exit_info(&self, container: ContainerId) -> Result<CircuitSnapshot, NetError> {
        let (reply, rx) = oneshot::channel();
        self.send(TorCmd::ExitInfo {
            container: container.raw(),
            reply,
        })?;
        block_on(rx)
            .map_err(|_| NetError::Rotation("tor worker dropped the request".into()))?
            .map_err(NetError::Rotation)
    }

    fn send(&self, cmd: TorCmd) -> Result<(), NetError> {
        self.tx
            .send(cmd)
            .map_err(|_| NetError::TorBootstrap("tor worker is not running".into()))
    }
}

impl Drop for TorService {
    fn drop(&mut self) {
        let _ = self.tx.send(TorCmd::Shutdown);
    }
}

/// Block on a one-shot reply from a synchronous caller. `oneshot::Receiver` is
/// runtime-agnostic, so this works from both sync and async contexts.
fn block_on<T>(rx: oneshot::Receiver<T>) -> Result<T, String> {
    futures::executor::block_on(rx).map_err(|_| "tor worker dropped the reply".to_string())
}

fn run_worker(mut rx: mpsc::UnboundedReceiver<TorCmd>, state_dir: PathBuf) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!(error = %e, "failed to build tor runtime");
            return;
        }
    };
    runtime.block_on(async move {
        let mut state = WorkerState {
            state_dir,
            client: None,
            tokens: HashMap::new(),
            created: HashMap::new(),
            serial: 0,
        };
        while let Some(cmd) = rx.recv().await {
            match cmd {
                TorCmd::Shutdown => break,
                TorCmd::Progress { reply } => {
                    let progress = match &state.client {
                        Some(client) => progress_of(client),
                        None => BootstrapProgress::default(),
                    };
                    let _ = reply.send(progress);
                }
                TorCmd::Bootstrap { reply } => {
                    let result = async {
                        let client = state.ensure_client().await?;
                        client.bootstrap().await.map_err(|e| e.to_string())?;
                        Ok(progress_of(&client))
                    }
                    .await;
                    let _ = reply.send(result);
                }
                TorCmd::Connect {
                    container,
                    host,
                    port,
                    reply,
                } => {
                    let result = async {
                        let client = state.ensure_client().await?;
                        let token = state.token_for(container);
                        let mut prefs = StreamPrefs::new();
                        prefs.set_isolation(token);
                        client
                            .connect_with_prefs((host.as_str(), port), &prefs)
                            .await
                            .map_err(|e| e.to_string())
                    }
                    .await;
                    let _ = reply.send(result);
                }
                TorCmd::Rotate { container, reply } => {
                    let _ = reply.send(Ok(state.rotate_token(container)));
                }
                TorCmd::ExitInfo { container, reply } => {
                    let result = async {
                        let client = state.ensure_client().await?;
                        let token = state.token_for(container);
                        let mut prefs = StreamPrefs::new();
                        prefs.set_isolation(token);
                        let started = Instant::now();
                        let mut stream = client
                            .connect_with_prefs((EXIT_CHECK_HOST, EXIT_CHECK_PORT), &prefs)
                            .await
                            .map_err(|e| e.to_string())?;
                        let request = format!(
                            "GET /ip HTTP/1.1\r\nHost: {EXIT_CHECK_HOST}\r\nConnection: close\r\nUser-Agent: mirage-net\r\n\r\n"
                        );
                        stream
                            .write_all(request.as_bytes())
                            .await
                            .map_err(|e| e.to_string())?;
                        let mut body = Vec::new();
                        stream
                            .read_to_end(&mut body)
                            .await
                            .map_err(|e| e.to_string())?;
                        let latency = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
                        let exit_ip = parse_http_body_ip(&body);
                        let created = *state.created.get(&container).unwrap_or(&unix_now());
                        Ok(CircuitSnapshot {
                            id: format!("circ-{container}-{}", state.serial),
                            created_at_unix: created,
                            exit_ip,
                            latency_ms: Some(latency),
                        })
                    }
                    .await;
                    let _ = reply.send(result);
                }
            }
        }
    });
}

fn progress_of(client: &TorClient<PreferredRuntime>) -> BootstrapProgress {
    let status = client.bootstrap_status();
    BootstrapProgress {
        fraction: status.as_frac(),
        ready: status.ready_for_traffic(),
        blocked: status.blocked().map(|b| b.to_string()),
    }
}

/// Extract the first IP address in an HTTP response body.
fn parse_http_body_ip(response: &[u8]) -> Option<IpAddr> {
    let text = String::from_utf8_lossy(response);
    let body = text.split("\r\n\r\n").nth(1).unwrap_or(&text);
    body.split_whitespace()
        .find_map(|token| token.trim().parse::<IpAddr>().ok())
}

/// Timeout used by the SOCKS listener when a circuit takes too long.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ip_from_http_response() {
        let resp = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\n203.0.113.9\n";
        assert_eq!(
            parse_http_body_ip(resp),
            Some("203.0.113.9".parse().unwrap())
        );
    }

    #[test]
    fn parses_ip_from_bare_body() {
        assert_eq!(
            parse_http_body_ip(b"198.51.100.4"),
            Some("198.51.100.4".parse().unwrap())
        );
    }

    #[test]
    fn rejects_body_without_ip() {
        assert_eq!(
            parse_http_body_ip(b"HTTP/1.1 200 OK\r\n\r\nnot-an-ip"),
            None
        );
    }

    #[test]
    fn tokens_are_stable_until_rotation() {
        let mut state = WorkerState {
            state_dir: PathBuf::from("/tmp"),
            client: None,
            tokens: HashMap::new(),
            created: HashMap::new(),
            serial: 0,
        };
        let first = state.token_for(7);
        assert_eq!(first, state.token_for(7));
        assert_ne!(first, state.token_for(8));
        let snapshot = state.rotate_token(7);
        assert_ne!(first, state.token_for(7));
        assert_eq!(snapshot.id, "circ-7-1");
    }
}
