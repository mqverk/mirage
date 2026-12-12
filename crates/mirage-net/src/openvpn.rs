//! OpenVPN runner.
//!
//! Parses a `.ovpn` profile, writes it to a private state directory, spawns the
//! system `openvpn` binary and monitors it. stderr is captured line by line so
//! the UI can show the real reason a tunnel failed instead of a generic error.
//! If the binary is not installed the caller gets [`NetError::Vpn`] with an
//! actionable message.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use mirage_core::NetError;
use parking_lot::Mutex;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

/// How many stderr lines to keep for diagnostics.
const STDERR_RING: usize = 200;

/// The parts of a `.ovpn` profile we need to reason about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OvpnProfile {
    pub remotes: Vec<Remote>,
    pub proto: Option<String>,
    pub cipher: Option<String>,
    pub dev: Option<String>,
    pub auth: Option<String>,
    /// Inline `<ca>`, `<cert>`, `<key>`, `<tls-auth>` blocks, keyed by tag.
    pub inline: Vec<(String, String)>,
    /// The original text, written verbatim to the generated config.
    pub raw: String,
}

/// One `remote host [port] [proto]` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub host: String,
    pub port: u16,
    pub proto: Option<String>,
}

impl OvpnProfile {
    /// Parse an OpenVPN profile.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut remotes = Vec::new();
        let mut proto = None;
        let mut cipher = None;
        let mut dev = None;
        let mut auth = None;
        let mut inline = Vec::new();
        let mut current_tag: Option<String> = None;
        let mut current_body = String::new();

        for raw_line in text.lines() {
            let line = raw_line.trim();
            if let Some(tag) = current_tag.clone() {
                if line.eq_ignore_ascii_case(&format!("</{tag}>")) {
                    inline.push((tag, std::mem::take(&mut current_body)));
                    current_tag = None;
                } else {
                    current_body.push_str(raw_line);
                    current_body.push('\n');
                }
                continue;
            }
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if line.starts_with('<') && line.ends_with('>') {
                let tag = line[1..line.len() - 1].trim().to_ascii_lowercase();
                current_tag = Some(tag);
                continue;
            }
            let mut parts = line.split_whitespace();
            let Some(key) = parts.next() else { continue };
            let key = key.to_ascii_lowercase();
            let args: Vec<&str> = parts.collect();
            match key.as_str() {
                "remote" => {
                    let host = args
                        .first()
                        .ok_or_else(|| "remote directive without host".to_string())?;
                    let port = match args.get(1) {
                        Some(p) => p
                            .parse::<u16>()
                            .map_err(|e| format!("bad remote port {p:?}: {e}"))?,
                        None => 1194,
                    };
                    remotes.push(Remote {
                        host: (*host).to_string(),
                        port,
                        proto: args.get(2).map(|s| (*s).to_string()),
                    });
                }
                "proto" => proto = args.first().map(|s| (*s).to_string()),
                "cipher" => cipher = args.first().map(|s| (*s).to_string()),
                "dev" => dev = args.first().map(|s| (*s).to_string()),
                "auth" => auth = args.first().map(|s| (*s).to_string()),
                _ => {}
            }
        }
        if current_tag.is_some() {
            return Err("unterminated inline block".into());
        }
        if remotes.is_empty() {
            return Err("profile has no remote directive".into());
        }
        Ok(Self {
            remotes,
            proto,
            cipher,
            dev,
            auth,
            inline,
            raw: text.to_string(),
        })
    }

    /// The first remote, which is what OpenVPN tries first.
    #[must_use]
    pub fn primary_remote(&self) -> &Remote {
        &self.remotes[0]
    }
}

/// Locate an executable in `PATH`.
#[must_use]
pub fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// A running (or exited) OpenVPN child process.
pub struct OpenVpnRunner {
    child: Mutex<Option<Child>>,
    stderr: Arc<Mutex<VecDeque<String>>>,
    exit: Arc<Mutex<Option<std::process::ExitStatus>>>,
    config_path: PathBuf,
    binary: PathBuf,
}

impl OpenVpnRunner {
    /// Write the profile and spawn `openvpn`.
    pub fn start(profile: &OvpnProfile, state_dir: &Path) -> Result<Self, NetError> {
        let binary = find_in_path("openvpn").ok_or_else(|| {
            NetError::Vpn(
                "openvpn binary not found in PATH; install the openvpn package to use .ovpn profiles"
                    .into(),
            )
        })?;
        std::fs::create_dir_all(state_dir)
            .map_err(|e| NetError::Vpn(format!("create state dir: {e}")))?;
        let config_path = state_dir.join("mirage-openvpn.conf");
        write_private(&config_path, &profile.raw)
            .map_err(|e| NetError::Vpn(format!("write openvpn config: {e}")))?;

        let mut child = Command::new(&binary)
            .arg("--config")
            .arg(&config_path)
            .arg("--verb")
            .arg("3")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| NetError::Vpn(format!("spawn openvpn: {e}")))?;

        let stderr = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_RING)));
        let exit = Arc::new(Mutex::new(None));

        if let Some(err) = child.stderr.take() {
            let ring = Arc::clone(&stderr);
            tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "mirage_net::openvpn", "{line}");
                    let mut ring = ring.lock();
                    if ring.len() == STDERR_RING {
                        ring.pop_front();
                    }
                    ring.push_back(line);
                }
            });
        }
        if let Some(out) = child.stdout.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::trace!(target: "mirage_net::openvpn", "{line}");
                }
            });
        }

        let exit_slot = Arc::clone(&exit);
        let _ = exit_slot;

        Ok(Self {
            child: Mutex::new(Some(child)),
            stderr,
            exit,
            config_path,
            binary,
        })
    }

    /// Path of the generated config file.
    #[must_use]
    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    /// Path of the openvpn binary in use.
    #[must_use]
    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// Exit status if the process has terminated.
    #[must_use]
    pub fn exit_status(&self) -> Option<std::process::ExitStatus> {
        if let Some(status) = *self.exit.lock() {
            return Some(status);
        }
        let mut slot = self.child.lock();
        if let Some(child) = slot.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                tracing::info!(?status, "openvpn exited");
                *self.exit.lock() = Some(status);
                return Some(status);
            }
        }
        None
    }

    /// Recent stderr lines, oldest first.
    #[must_use]
    pub fn stderr_tail(&self) -> Vec<String> {
        self.stderr.lock().iter().cloned().collect()
    }

    /// The most recent stderr line, surfaced as a typed error.
    #[must_use]
    pub fn last_error(&self) -> Option<NetError> {
        self.stderr
            .lock()
            .back()
            .cloned()
            .map(|line| NetError::Vpn(format!("openvpn: {line}")))
    }

    /// Terminate the child and wait for it to exit.
    pub async fn stop(&self) -> Result<(), NetError> {
        let mut slot = self.child.lock().take();
        if let Some(child) = slot.as_mut() {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
        Ok(())
    }
}

fn write_private(path: &Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROFILE: &str = "\
client
dev tun
proto udp
remote vpn.example.net 1194 udp
remote backup.example.net 443 tcp
cipher AES-256-GCM
auth SHA256
<ca>
-----BEGIN CERTIFICATE-----
AAAA
-----END CERTIFICATE-----
</ca>
<key>
-----BEGIN PRIVATE KEY-----
BBBB
-----END PRIVATE KEY-----
</key>
";

    #[test]
    fn parses_profile() {
        let p = OvpnProfile::parse(PROFILE).unwrap();
        assert_eq!(p.remotes.len(), 2);
        assert_eq!(p.primary_remote().host, "vpn.example.net");
        assert_eq!(p.primary_remote().port, 1194);
        assert_eq!(p.proto.as_deref(), Some("udp"));
        assert_eq!(p.cipher.as_deref(), Some("AES-256-GCM"));
        assert_eq!(p.dev.as_deref(), Some("tun"));
        assert_eq!(p.inline.len(), 2);
        assert!(p.inline[0].1.contains("BEGIN CERTIFICATE"));
    }

    #[test]
    fn default_port_is_1194() {
        let p = OvpnProfile::parse("remote host.example\n").unwrap();
        assert_eq!(p.primary_remote().port, 1194);
    }

    #[test]
    fn rejects_profile_without_remote() {
        assert!(OvpnProfile::parse("client\ndev tun\n").is_err());
    }

    #[test]
    fn rejects_unterminated_inline_block() {
        assert!(OvpnProfile::parse("remote h\n<ca>\nAAAA\n").is_err());
    }

    #[test]
    fn missing_binary_is_detected() {
        assert!(find_in_path("mirage-definitely-not-a-real-binary").is_none());
        assert!(find_in_path("sh").is_some());
    }
}
