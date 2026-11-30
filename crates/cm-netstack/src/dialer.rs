use std::io;
use std::net::SocketAddrV4;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Instant;

use crate::config::{ProxyConfig, ProxyKind};
use crate::health::{Health, Outcome};
use crate::socks5::{ConnectError, Socks5, Stage};

/// How long a relay's probe waits for the resolver to answer its question.
const PROBE_ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

/// The current proxy client; every attempt through it feeds proxy health. Without a proxy
/// there is no client at all, and every attempt fails before anything is dialed.
pub(crate) struct Dialer {
    client: Option<Socks5>,
    doh: Option<reqwest::Client>,
    kind: ProxyKind,
    /// Where a relay's failures count against the proxy: the first resolver.
    probe_target: SocketAddrV4,
    epoch: u64,
    health: Arc<Health>,
}

impl Dialer {
    pub(crate) fn new(
        upstream: Option<(ProxyConfig, ProxyKind)>,
        probe_target: SocketAddrV4,
        epoch: u64,
        health: Arc<Health>,
    ) -> Self {
        let (client, kind) = match upstream {
            Some((config, kind)) => (Some(Socks5::new(config)), kind),
            None => (None, ProxyKind::Server),
        };
        let doh = client
            .as_ref()
            .filter(|_| kind == ProxyKind::HttpChain)
            .and_then(|socks| crate::dns::doh::client(socks.config()));
        Self {
            doh,
            client,
            kind,
            probe_target,
            epoch,
            health,
        }
    }

    /// The same upstream judged against another probe target.
    pub(crate) fn retarget(&self, probe_target: SocketAddrV4) -> Self {
        Self::new(
            self.client
                .as_ref()
                .map(|client| (client.config().clone(), self.kind)),
            probe_target,
            self.epoch,
            Arc::clone(&self.health),
        )
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn uses_https_dns(&self) -> bool {
        self.kind == ProxyKind::HttpChain
    }

    pub(crate) async fn https_dns(&self, dst: SocketAddrV4, wire: &[u8]) -> io::Result<Vec<u8>> {
        let result = crate::dns::doh::exchange(self.doh.as_ref(), dst, wire).await;
        if result.is_ok() {
            self.answered(dst);
        } else {
            self.unanswered(dst);
        }
        result
    }

    pub(crate) fn has_upstream(&self) -> bool {
        self.client.is_some()
    }

    pub(crate) fn probe_target(&self) -> SocketAddrV4 {
        self.probe_target
    }

    pub(crate) async fn connect(&self, dst: SocketAddrV4) -> Result<TcpStream, ConnectError> {
        let Some(client) = &self.client else {
            return Err(no_upstream());
        };
        let result = client.connect(dst).await;
        self.health.record(self.epoch, self.outcome(dst, &result));
        result
    }

    /// One CONNECT whose only purpose is to learn whether the proxy works. Through a relay
    /// the resolver also has to answer a question, since the relay may accept the CONNECT
    /// before the server behind it has said anything.
    pub(crate) async fn probe(&self, dst: SocketAddrV4) -> Result<Duration, ConnectError> {
        let Some(client) = &self.client else {
            return Err(no_upstream());
        };
        let started = Instant::now();
        if self.uses_https_dns() {
            // A fresh DNS answer verifies the exit beyond Xray's local SOCKS handshake.
            let [hi, lo] = probe_id().to_be_bytes();
            let query = [hi, lo, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 1];
            let result = self.https_dns(dst, &query).await;
            self.health.record_probe(
                self.epoch,
                if result.is_ok() {
                    Outcome::Success
                } else {
                    Outcome::ProxyFault
                },
            );
            return result
                .map(|_| started.elapsed())
                .map_err(|source| ConnectError::ProxyIo {
                    stage: Stage::ConnectReply,
                    source,
                });
        }
        let mut result = client.connect(dst).await;
        if self.kind == ProxyKind::Relay
            && let Ok(stream) = &mut result
            && let Err(source) = ask_resolver(stream).await
        {
            result = Err(ConnectError::ProxyIo {
                stage: Stage::ConnectReply,
                source,
            });
        }
        let outcome = match Outcome::of(&result) {
            Outcome::Neutral if self.kind == ProxyKind::Relay => Outcome::ProxyFault,
            outcome => outcome,
        };
        self.health.record_probe(self.epoch, outcome);
        result.map(|_stream| started.elapsed())
    }

    /// The resolver at `dst` answered through this upstream: through a relay, the first
    /// proof that the server behind it works.
    pub(crate) fn answered(&self, dst: SocketAddrV4) {
        if self.judges(dst) {
            self.health.record(self.epoch, Outcome::Success);
        }
    }

    /// A connection to the resolver at `dst` ended before it answered anything: through a
    /// relay, the server behind it is unusable.
    pub(crate) fn unanswered(&self, dst: SocketAddrV4) {
        if self.judges(dst) {
            self.health.record(self.epoch, Outcome::ProxyFault);
        }
    }

    fn judges(&self, dst: SocketAddrV4) -> bool {
        self.kind.is_relay() && dst == self.probe_target
    }

    /// A relay may accept a CONNECT before it has reached the server behind it, so its
    /// success says nothing; and it answers a CONNECT it could not make with an ordinary
    /// failure, whatever went wrong behind it, which for the probe target can only mean the
    /// server is unusable.
    fn outcome<T>(&self, dst: SocketAddrV4, result: &Result<T, ConnectError>) -> Outcome {
        match (self.kind, Outcome::of(result)) {
            (ProxyKind::Relay | ProxyKind::HttpChain, Outcome::Success) => Outcome::Neutral,
            (ProxyKind::Relay | ProxyKind::HttpChain, Outcome::Neutral)
                if dst == self.probe_target =>
            {
                Outcome::ProxyFault
            }
            (_, outcome) => outcome,
        }
    }
}

/// Asks the root's name servers over DNS-over-TCP and waits for any answer to it.
async fn ask_resolver(stream: &mut TcpStream) -> io::Result<()> {
    let id = probe_id();
    let [high, low] = id.to_be_bytes();
    // Length, then: ID, RD, one question for `.` NS IN.
    let query = [
        0, 17, high, low, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 1,
    ];
    let exchange = async {
        stream.write_all(&query).await?;
        let mut head = [0u8; 6];
        stream.read_exact(&mut head).await?;
        let length = u16::from_be_bytes([head[0], head[1]]);
        let is_answer = length >= 12 && head[2..4] == [high, low] && head[4] & 0x80 != 0;
        if is_answer {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the resolver's answer does not match the probe",
            ))
        }
    };
    tokio::time::timeout(PROBE_ANSWER_TIMEOUT, exchange)
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "the resolver did not answer through the proxy",
            )
        })?
}

fn probe_id() -> u16 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.subsec_nanos());
    (nanos ^ (nanos >> 16)) as u16
}

/// What an attempt without a proxy reports. It leaves health alone: there is no proxy to
/// judge.
fn no_upstream() -> ConnectError {
    ConnectError::ProxyIo {
        stage: Stage::ProxyTcp,
        source: io::Error::new(io::ErrorKind::NotConnected, "no proxy is set"),
    }
}
