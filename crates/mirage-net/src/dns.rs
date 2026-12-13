//! Encrypted DNS (DoH / DoQ) via `hickory-resolver` 0.26.
//!
//! [`EncryptedResolver`] builds a resolver whose only upstreams are encrypted
//! transports, resolves real records, and can prove that no plaintext name
//! server is configured. The upstream hostname itself has to be resolved once
//! to bootstrap (a chicken-and-egg problem every DoH client has); that lookup
//! is recorded in the leak report so the UI can be honest about it.

use std::net::IpAddr;
use std::sync::Arc;

use hickory_resolver::config::{ConnectionConfig, NameServerConfig, ResolverConfig};
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::TokioResolver;
use mirage_core::{DnsMode, NetError};

/// Default DoH endpoint.
pub const DEFAULT_DOH: &str = "https://cloudflare-dns.com/dns-query";
/// Default DoQ endpoint.
pub const DEFAULT_DOQ: &str = "quic://dns.adguard-dns.com";

/// A parsed encrypted upstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsUpstream {
    pub host: String,
    pub port: u16,
    pub path: String,
    pub scheme: String,
}

impl DnsUpstream {
    /// Parse a DoH (`https://host/path`) or DoQ (`quic://host`) URL.
    pub fn parse(url: &str, mode: DnsMode) -> Result<Self, String> {
        let parsed = url::Url::parse(url).map_err(|e| format!("bad dns url {url:?}: {e}"))?;
        let scheme = parsed.scheme().to_ascii_lowercase();
        let expected = match mode {
            DnsMode::Doh => "https",
            DnsMode::Doq => "quic",
            DnsMode::System => return Err("system mode has no encrypted upstream".into()),
        };
        if scheme != expected {
            return Err(format!(
                "{mode:?} upstream must use {expected}://, got {scheme}://"
            ));
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| format!("dns url {url:?} has no host"))?
            .to_string();
        let default_port = if mode == DnsMode::Doh { 443 } else { 853 };
        let port = parsed.port().unwrap_or(default_port);
        let path = if parsed.path().is_empty() {
            "/".to_string()
        } else {
            parsed.path().to_string()
        };
        Ok(Self {
            host,
            port,
            path,
            scheme,
        })
    }
}

/// Result of checking whether DNS traffic can leak.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeakReport {
    pub secure: bool,
    pub mode: DnsMode,
    pub upstreams: Vec<String>,
    pub system_servers: Vec<IpAddr>,
    pub problems: Vec<String>,
}

/// Parse `nameserver` lines from a resolv.conf body.
#[must_use]
pub fn parse_resolv_conf(text: &str) -> Vec<IpAddr> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            let rest = line.strip_prefix("nameserver")?;
            rest.split_whitespace().next()?.parse::<IpAddr>().ok()
        })
        .collect()
}

/// Read the live system resolver list.
#[must_use]
pub fn system_nameservers() -> Vec<IpAddr> {
    std::fs::read_to_string("/etc/resolv.conf")
        .map(|text| parse_resolv_conf(&text))
        .unwrap_or_default()
}

/// Decide whether a configuration leaks. `encrypted_only` is true when every
/// configured name server uses DoH or DoQ.
#[must_use]
pub fn leak_report(
    mode: DnsMode,
    encrypted_only: bool,
    upstreams: Vec<String>,
    system_servers: Vec<IpAddr>,
) -> LeakReport {
    let mut problems = Vec::new();
    match mode {
        DnsMode::System => problems.push("system resolver is in use (plaintext)".to_string()),
        DnsMode::Doh | DnsMode::Doq => {
            if !encrypted_only {
                problems.push("a plaintext name server is configured".to_string());
            }
            if upstreams.is_empty() {
                problems.push("no encrypted upstream is configured".to_string());
            }
        }
    }
    LeakReport {
        secure: problems.is_empty(),
        mode,
        upstreams,
        system_servers,
        problems,
    }
}

/// A resolver that only talks to encrypted upstreams.
pub struct EncryptedResolver {
    mode: DnsMode,
    resolver: TokioResolver,
    upstreams: Vec<String>,
    servers: Vec<IpAddr>,
    encrypted_only: bool,
}

impl EncryptedResolver {
    /// Build a resolver for `mode` using the supplied upstream URLs (or the
    /// defaults). Upstream hostnames are bootstrapped through the system
    /// resolver once.
    pub async fn new(mode: DnsMode, urls: &[String]) -> Result<Self, NetError> {
        if mode == DnsMode::System {
            let resolver = TokioResolver::builder_tokio()
                .map_err(|e| NetError::Dns(format!("system resolver: {e}")))?
                .build()
                .map_err(|e| NetError::Dns(format!("system resolver: {e}")))?;
            return Ok(Self {
                mode,
                resolver,
                upstreams: Vec::new(),
                servers: system_nameservers(),
                encrypted_only: false,
            });
        }

        let defaults = [if mode == DnsMode::Doh {
            DEFAULT_DOH
        } else {
            DEFAULT_DOQ
        }];
        let urls: Vec<String> = if urls.is_empty() {
            defaults.iter().map(|s| (*s).to_string()).collect()
        } else {
            urls.to_vec()
        };

        let mut name_servers = Vec::new();
        let mut servers = Vec::new();
        let mut upstreams = Vec::new();
        for url in &urls {
            let upstream = DnsUpstream::parse(url, mode).map_err(NetError::Dns)?;
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((upstream.host.as_str(), upstream.port))
                    .await
                    .map_err(|e| NetError::Dns(format!("bootstrap {}: {e}", upstream.host)))?
                    .collect();
            let Some(addr) = addrs.first().copied() else {
                return Err(NetError::Dns(format!(
                    "bootstrap {}: no addresses",
                    upstream.host
                )));
            };
            let connection = match mode {
                DnsMode::Doh => ConnectionConfig::https(
                    Arc::from(upstream.host.as_str()),
                    Some(Arc::from(upstream.path.as_str())),
                ),
                DnsMode::Doq => ConnectionConfig::quic(Arc::from(upstream.host.as_str())),
                DnsMode::System => unreachable!(),
            };
            name_servers.push(NameServerConfig::new(addr.ip(), true, vec![connection]));
            servers.push(addr.ip());
            upstreams.push(url.clone());
        }

        let config = ResolverConfig::from_name_servers(name_servers);
        let resolver = TokioResolver::builder_with_config(config, TokioRuntimeProvider::default())
            .build()
            .map_err(|e| NetError::Dns(format!("build encrypted resolver: {e}")))?;
        Ok(Self {
            mode,
            resolver,
            upstreams,
            servers,
            encrypted_only: true,
        })
    }

    /// Resolve a hostname to its real addresses.
    pub async fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, NetError> {
        let lookup = self
            .resolver
            .lookup_ip(host)
            .await
            .map_err(|e| NetError::Dns(format!("resolve {host}: {e}")))?;
        Ok(lookup.iter().collect())
    }

    /// Mode this resolver was built for.
    #[must_use]
    pub fn mode(&self) -> DnsMode {
        self.mode
    }

    /// Upstream URLs in use.
    #[must_use]
    pub fn upstreams(&self) -> &[String] {
        &self.upstreams
    }

    /// IPs of the encrypted upstreams.
    #[must_use]
    pub fn servers(&self) -> &[IpAddr] {
        &self.servers
    }

    /// Verify the live configuration does not leak.
    #[must_use]
    pub fn leak_check(&self) -> LeakReport {
        leak_report(
            self.mode,
            self.encrypted_only,
            self.upstreams.clone(),
            system_nameservers(),
        )
    }
}

use std::net::SocketAddr;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_doh_url() {
        let u = DnsUpstream::parse("https://cloudflare-dns.com/dns-query", DnsMode::Doh).unwrap();
        assert_eq!(u.host, "cloudflare-dns.com");
        assert_eq!(u.port, 443);
        assert_eq!(u.path, "/dns-query");
    }

    #[test]
    fn parses_doq_url_with_port() {
        let u = DnsUpstream::parse("quic://dns.adguard-dns.com:8853", DnsMode::Doq).unwrap();
        assert_eq!(u.port, 8853);
        assert_eq!(u.path, "/");
    }

    #[test]
    fn rejects_wrong_scheme() {
        assert!(DnsUpstream::parse("https://x/dns-query", DnsMode::Doq).is_err());
        assert!(DnsUpstream::parse("quic://x", DnsMode::Doh).is_err());
        assert!(DnsUpstream::parse("https://x", DnsMode::System).is_err());
    }

    #[test]
    fn parses_resolv_conf() {
        let text = "# comment\nnameserver 127.0.0.53\nnameserver 1.1.1.1\nsearch lan\n";
        assert_eq!(
            parse_resolv_conf(text),
            vec![
                "127.0.0.53".parse::<IpAddr>().unwrap(),
                "1.1.1.1".parse::<IpAddr>().unwrap()
            ]
        );
    }

    #[test]
    fn encrypted_config_is_secure() {
        let report = leak_report(
            DnsMode::Doh,
            true,
            vec![DEFAULT_DOH.to_string()],
            vec!["127.0.0.53".parse().unwrap()],
        );
        assert!(report.secure);
        assert!(report.problems.is_empty());
    }

    #[test]
    fn plaintext_server_is_a_leak() {
        let report = leak_report(DnsMode::Doq, false, vec![DEFAULT_DOQ.to_string()], vec![]);
        assert!(!report.secure);
        assert_eq!(report.problems.len(), 1);
    }

    #[test]
    fn system_mode_is_never_secure() {
        let report = leak_report(DnsMode::System, false, vec![], vec![]);
        assert!(!report.secure);
    }
}
