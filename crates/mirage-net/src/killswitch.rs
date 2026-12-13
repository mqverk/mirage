//! A real kill switch built on nftables (preferred) or iptables.
//!
//! [`KillSwitch::engage`] installs a rule set that drops every packet owned by
//! the browser's UID except traffic leaving loopback or a tunnel interface
//! (`wg*`, `tun*`). [`KillSwitch::release`] removes it. Both are idempotent and
//! [`KillSwitch::verify`] reads the live ruleset back instead of trusting a
//! cached flag.
//!
//! Without `CAP_NET_ADMIN` the kernel refuses the rules; that is surfaced as a
//! typed permission error rather than a silent no-op.

use std::io::Write;
use std::process::{Command, Stdio};

use mirage_core::NetError;

/// nftables table name.
pub const NFT_TABLE: &str = "mirage_ks";
/// iptables chain name.
pub const IPT_CHAIN: &str = "MIRAGE_KS";

/// Which firewall backend is in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Nftables,
    Iptables,
}

/// Render the nftables ruleset for `uid`.
#[must_use]
pub fn render_nft_script(uid: u32) -> String {
    format!(
        "table inet {NFT_TABLE} {{\n\
         \x20 chain output {{\n\
         \x20   type filter hook output priority 0; policy accept;\n\
         \x20   meta skuid {uid} oifname {{ \"lo\", \"wg*\", \"tun*\" }} accept\n\
         \x20   meta skuid {uid} drop\n\
         \x20 }}\n\
         }}\n"
    )
}

/// Render the iptables commands for `uid`, in order.
#[must_use]
pub fn render_iptables_commands(uid: u32) -> Vec<Vec<String>> {
    let s = |v: &[&str]| v.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
    vec![
        s(&["-N", IPT_CHAIN]),
        s(&["-F", IPT_CHAIN]),
        s(&["-A", IPT_CHAIN, "-o", "lo", "-j", "ACCEPT"]),
        s(&["-A", IPT_CHAIN, "-o", "wg+", "-j", "ACCEPT"]),
        s(&["-A", IPT_CHAIN, "-o", "tun+", "-j", "ACCEPT"]),
        s(&[
            "-A",
            IPT_CHAIN,
            "-m",
            "owner",
            "--uid-owner",
            &uid.to_string(),
            "-j",
            "DROP",
        ]),
        s(&["-C", "OUTPUT", "-j", IPT_CHAIN]),
        s(&["-I", "OUTPUT", "1", "-j", IPT_CHAIN]),
    ]
}

/// The kill switch for one UID.
pub struct KillSwitch {
    uid: u32,
    backend: std::sync::Mutex<Option<Backend>>,
}

impl KillSwitch {
    /// Kill switch for the current effective UID.
    #[must_use]
    pub fn for_current_user() -> Self {
        #[cfg(unix)]
        let uid = unsafe { libc::geteuid() };
        #[cfg(not(unix))]
        let uid = 0u32;
        Self {
            uid,
            backend: std::sync::Mutex::new(None),
        }
    }

    /// Kill switch for an explicit UID.
    #[must_use]
    pub fn for_uid(uid: u32) -> Self {
        Self {
            uid,
            backend: std::sync::Mutex::new(None),
        }
    }

    fn backend(&self) -> Option<Backend> {
        *self.backend.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_backend(&self, backend: Option<Backend>) {
        *self.backend.lock().unwrap_or_else(|e| e.into_inner()) = backend;
    }

    /// UID whose traffic is blocked.
    #[must_use]
    pub fn uid(&self) -> u32 {
        self.uid
    }

    /// Install the rules. Safe to call repeatedly.
    pub fn engage(&self) -> Result<(), NetError> {
        if self.verify()? {
            return Ok(());
        }
        if which("nft").is_some() {
            let script = render_nft_script(self.uid);
            run_with_stdin("nft", &["-f", "-"], &script)?;
            self.set_backend(Some(Backend::Nftables));
            if !self.verify()? {
                return Err(NetError::Io(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "nftables accepted the ruleset but it is not present in the live ruleset",
                )));
            }
            return Ok(());
        }
        if which("iptables").is_some() {
            for args in render_iptables_commands(self.uid) {
                let argv: Vec<&str> = args.iter().map(String::as_str).collect();
                // -N and -C fail when the chain/rule already exists; that is fine.
                let _ = run("iptables", &argv);
            }
            self.set_backend(Some(Backend::Iptables));
            if !self.verify()? {
                return Err(NetError::Io(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "iptables rules were not installed",
                )));
            }
            return Ok(());
        }
        Err(NetError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "neither nft nor iptables is installed; cannot enforce a kill switch",
        )))
    }

    /// Remove the rules. Safe to call repeatedly.
    pub fn release(&self) -> Result<(), NetError> {
        let backend = self.backend();
        let mut errors = Vec::new();
        if matches!(backend, None | Some(Backend::Nftables)) && which("nft").is_some() {
            if let Err(e) = run("nft", &["delete", "table", "inet", NFT_TABLE]) {
                let msg = e.to_string();
                // Deleting a missing table is success for our purposes.
                if !msg.contains("No such file") && !msg.contains("does not exist") {
                    errors.push(msg);
                }
            }
        }
        if matches!(backend, None | Some(Backend::Iptables)) && which("iptables").is_some() {
            let _ = run("iptables", &["-D", "OUTPUT", "-j", IPT_CHAIN]);
            let _ = run("iptables", &["-F", IPT_CHAIN]);
            let _ = run("iptables", &["-X", IPT_CHAIN]);
        }
        self.set_backend(None);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(NetError::Io(std::io::Error::new(
                std::io::ErrorKind::Other,
                errors.join("; "),
            )))
        }
    }

    /// Read the live ruleset and report whether the switch is installed.
    pub fn verify(&self) -> Result<bool, NetError> {
        if which("nft").is_some() {
            match run("nft", &["list", "table", "inet", NFT_TABLE]) {
                Ok(out) => {
                    let installed = out.contains(NFT_TABLE)
                        && out.contains(&format!("skuid {}", self.uid))
                        && out.contains("drop");
                    if installed {
                        return Ok(true);
                    }
                }
                Err(e) => {
                    let msg = e.to_string();
                    if !msg.contains("No such file") && !msg.contains("does not exist") {
                        return Err(permission_or_io(msg));
                    }
                }
            }
        }
        if which("iptables").is_some() {
            match run("iptables", &["-S", IPT_CHAIN]) {
                Ok(out) => {
                    return Ok(
                        out.contains(&format!("--uid-owner {}", self.uid)) && out.contains("DROP")
                    );
                }
                Err(e) => {
                    let msg = e.to_string();
                    if !msg.contains("No chain") && !msg.contains("does not exist") {
                        return Err(permission_or_io(msg));
                    }
                }
            }
        }
        Ok(false)
    }
}

fn permission_or_io(msg: String) -> NetError {
    if msg.contains("Operation not permitted") || msg.contains("Permission denied") {
        NetError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("kill switch requires CAP_NET_ADMIN: {msg}"),
        ))
    } else {
        NetError::Io(std::io::Error::new(std::io::ErrorKind::Other, msg))
    }
}

fn which(binary: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(binary))
        .find(|p| p.is_file())
}

fn run(binary: &str, args: &[&str]) -> Result<String, NetError> {
    let output = Command::new(binary)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| NetError::Io(std::io::Error::new(e.kind(), format!("{binary}: {e}"))))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(permission_or_io(format!(
            "{binary} {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

fn run_with_stdin(binary: &str, args: &[&str], input: &str) -> Result<(), NetError> {
    let mut child = Command::new(binary)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| NetError::Io(std::io::Error::new(e.kind(), format!("{binary}: {e}"))))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input.as_bytes()).map_err(|e| {
            NetError::Io(std::io::Error::new(
                e.kind(),
                format!("{binary} stdin: {e}"),
            ))
        })?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| NetError::Io(std::io::Error::new(e.kind(), format!("{binary}: {e}"))))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(permission_or_io(format!(
            "{binary} {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nft_script_blocks_uid_but_allows_tunnels() {
        let script = render_nft_script(1000);
        assert!(script.contains("table inet mirage_ks"));
        assert!(script.contains("meta skuid 1000 oifname { \"lo\", \"wg*\", \"tun*\" } accept"));
        assert!(script.contains("meta skuid 1000 drop"));
        assert!(script.contains("hook output"));
    }

    #[test]
    fn iptables_commands_are_ordered() {
        let cmds = render_iptables_commands(1000);
        assert_eq!(cmds[0], vec!["-N", "MIRAGE_KS"]);
        assert_eq!(cmds[1], vec!["-F", "MIRAGE_KS"]);
        assert!(cmds.iter().any(|c| c.contains(&"1000".to_string())));
        let last = cmds.last().unwrap();
        assert_eq!(last, &vec!["-I", "OUTPUT", "1", "-j", "MIRAGE_KS"]);
    }

    #[test]
    fn permission_errors_are_typed() {
        match permission_or_io("nft: Operation not permitted".into()) {
            NetError::Io(e) => assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied),
            other => panic!("unexpected {other:?}"),
        }
    }
}
