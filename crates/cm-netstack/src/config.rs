use std::fmt;
use std::net::{Ipv4Addr, SocketAddrV4};

use zeroize::Zeroizing;

/// Settings shared by every link of one account.
#[derive(Debug, Clone)]
pub struct NetConfig {
    /// `None` until the account has a proxy: no upstream at all, so every new connection
    /// fails at once, DNS answers SERVFAIL and nothing is ever dialed.
    pub proxy: Option<ProxyConfig>,
    pub proxy_kind: ProxyKind,
    pub dns: DnsConfig,
    pub limits: Limits,
}

impl NetConfig {
    pub fn new(proxy: ProxyConfig) -> Self {
        Self::with_kind(proxy, ProxyKind::Server)
    }

    /// Through a local relay to the real proxy server; see [`ProxyKind::Relay`].
    pub fn relay(proxy: ProxyConfig) -> Self {
        Self::with_kind(proxy, ProxyKind::Relay)
    }

    pub fn with_kind(proxy: ProxyConfig, kind: ProxyKind) -> Self {
        Self {
            proxy: Some(proxy),
            proxy_kind: kind,
            dns: DnsConfig::default(),
            limits: Limits::default(),
        }
    }

    /// A gateway with no upstream until [`crate::NetStack::set_proxy`].
    pub fn without_proxy() -> Self {
        Self {
            proxy: None,
            proxy_kind: ProxyKind::Server,
            dns: DnsConfig::default(),
            limits: Limits::default(),
        }
    }
}

/// What answers the gateway's SOCKS5 requests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProxyKind {
    /// The proxy server itself: a failure after the CONNECT request is the destination's doing.
    #[default]
    Server,
    /// A local relay in front of the real proxy server, such as the proxy engine that runs
    /// protocols other than SOCKS5. It may accept a CONNECT before it has reached the server,
    /// and reports the server being down or refusing it the way it reports a failed
    /// destination. So its CONNECT successes prove nothing; what the probe target (the first
    /// resolver) does decides: an answer through the relay is health, any failure to get one
    /// is a proxy fault, and probes ask that resolver a question.
    Relay,
    /// A chained HTTP CONNECT exit. Its resolver and health probe use DNS over HTTPS.
    HttpChain,
}

impl ProxyKind {
    pub fn is_relay(self) -> bool {
        matches!(self, Self::Relay | Self::HttpChain)
    }
}

/// The SOCKS5 proxy that carries all guest traffic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyConfig {
    /// Host name or IP literal of the proxy.
    pub host: String,
    pub port: u16,
    pub auth: Option<ProxyAuth>,
}

/// RFC 1929 credentials. The password is wiped on drop and never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyAuth {
    pub username: String,
    pub password: Zeroizing<String>,
}

impl fmt::Debug for ProxyAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyAuth")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// Upstream resolvers, queried in order over TCP through the proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsConfig {
    pub resolvers: Vec<SocketAddrV4>,
}

impl Default for DnsConfig {
    fn default() -> Self {
        Self {
            resolvers: vec![
                SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 53),
                SocketAddrV4::new(Ipv4Addr::new(1, 1, 1, 1), 53),
            ],
        }
    }
}

/// Per-account resource bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Guest TCP flows across all links; SYNs beyond this are reset.
    pub max_flows: usize,
    /// CONNECTs in progress at the proxy; further flows wait their turn.
    pub max_pending_connects: usize,
    /// DNS queries being resolved; further queries get SERVFAIL.
    pub max_dns_queries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_flows: 1024,
            max_pending_connects: 256,
            max_dns_queries: 256,
        }
    }
}

/// Addressing of one guest NIC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSpec {
    /// Label used in events, flow listings and logs.
    pub name: String,
    pub gw_mac: [u8; 6],
    pub gw_ip: Ipv4Addr,
    pub prefix: u8,
    /// More addresses the gateway answers for, besides its own.
    pub extra_ips: Vec<Ipv4Addr>,
    /// IP MTU of the link.
    pub mtu: u16,
}

impl LinkSpec {
    /// The Linux VM NIC: gateway 10.98.0.1/24, guest configured statically as 10.98.0.2.
    pub fn vm(name: impl Into<String>, gw_mac: [u8; 6]) -> Self {
        Self {
            name: name.into(),
            gw_mac,
            gw_ip: Ipv4Addr::new(10, 98, 0, 1),
            prefix: 24,
            extra_ips: Vec::new(),
            mtu: 1500,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_hides_the_password() {
        let auth = ProxyAuth {
            username: "alice".into(),
            password: Zeroizing::new("hunter2".into()),
        };
        let printed = format!("{auth:?}");
        assert!(printed.contains("alice"));
        assert!(!printed.contains("hunter2"));
    }
}
