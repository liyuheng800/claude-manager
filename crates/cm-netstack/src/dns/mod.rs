//! DNS proxy: guest queries are answered locally, from cache, or by resolvers
//! reached over TCP through the proxy. Nothing is ever resolved on the host.

mod cache;
pub(crate) mod doh;
mod hints;
mod local;
mod message;
#[cfg(test)]
pub(crate) mod testutil;
mod upstream;

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use hickory_proto::op::ResponseCode;
use parking_lot::{Mutex, RwLock};
use tokio::sync::oneshot;
use tokio::time::{Instant, timeout};
use tracing::debug;

use self::cache::Cache;
use self::hints::HostHints;
use self::local::LocalAnswer;
use self::message::{Answer, CacheKey, Query, Rejected};
pub(crate) use self::upstream::Upstreams;
use crate::health::ProxyHealth;
use crate::stats::Stats;

/// Total time for one question across all resolvers before answering SERVFAIL.
const TOTAL_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Transport {
    /// Replies larger than `max_reply` are truncated so the guest retries over TCP.
    Udp {
        max_reply: usize,
    },
    Tcp,
}

type Waiters = Vec<oneshot::Sender<Option<Arc<Answer>>>>;

pub(crate) struct DnsProxy {
    cache: Mutex<Cache>,
    hints: Mutex<HostHints>,
    in_flight: Mutex<HashMap<CacheKey, Waiters>>,
    upstreams: RwLock<Arc<Upstreams>>,
    stats: Arc<Stats>,
}

impl DnsProxy {
    pub(crate) fn new(upstreams: Upstreams, stats: Arc<Stats>) -> Self {
        Self {
            cache: Mutex::new(Cache::new(cache::CAPACITY)),
            hints: Mutex::new(HostHints::new()),
            in_flight: Mutex::new(HashMap::new()),
            upstreams: RwLock::new(Arc::new(upstreams)),
            stats,
        }
    }

    /// Switches resolvers or proxy: old connections close and cached answers go.
    pub(crate) fn replace_upstreams(&self, upstreams: Upstreams) {
        let old = std::mem::replace(&mut *self.upstreams.write(), Arc::new(upstreams));
        old.close();
        self.cache.lock().clear();
        self.hints.lock().clear();
    }

    pub(crate) fn close(&self) {
        self.upstreams.read().close();
    }

    pub(crate) fn host_hint(&self, ip: Ipv4Addr) -> Option<Arc<str>> {
        self.hints.lock().get(ip)
    }

    /// The reply to send back to the guest, if any.
    pub(crate) async fn handle(
        &self,
        wire: &[u8],
        transport: Transport,
        health: ProxyHealth,
    ) -> Option<Vec<u8>> {
        self.stats.dns_queries.inc();
        let query = match message::parse_query(wire) {
            Ok(query) => query,
            Err(Rejected::Ignore) => return None,
            Err(Rejected::Reply(reply)) => return Some(reply),
        };
        let udp_limit = match transport {
            Transport::Udp { max_reply } => Some(query.udp_limit().min(max_reply)),
            Transport::Tcp => None,
        };
        if let Some(local) = local::answer(&query) {
            let code = match local {
                LocalAnswer::NoSuchName => ResponseCode::NXDomain,
                LocalAnswer::NoData => ResponseCode::NoError,
            };
            return Some(message::reply(&query, code));
        }
        let cached = if query.is_shareable {
            self.cache.lock().get(&query.key, Instant::now())
        } else {
            None
        };
        if let Some((answer, age)) = cached {
            self.stats.dns_hits.inc();
            return Some(answer.render(&query, age, udp_limit));
        }
        // Fail fast while the proxy is known to be unusable; cached answers still work.
        let answer = if health.accepts_new_connections() {
            self.resolve(&query).await
        } else {
            None
        };
        match answer {
            Some(answer) => Some(answer.render(&query, Duration::ZERO, udp_limit)),
            None => {
                self.stats.dns_fail.inc();
                Some(message::reply(&query, ResponseCode::ServFail))
            }
        }
    }

    /// SERVFAIL for a query that arrives while too many are being resolved.
    pub(crate) fn overloaded(&self, wire: &[u8]) -> Option<Vec<u8>> {
        self.stats.dns_queries.inc();
        let reply = match message::parse_query(wire) {
            Ok(query) => message::reply(&query, ResponseCode::ServFail),
            Err(Rejected::Reply(reply)) => reply,
            Err(Rejected::Ignore) => return None,
        };
        self.stats.dns_fail.inc();
        Some(reply)
    }

    /// Resolves upstream, sharing one exchange among identical questions in flight.
    async fn resolve(&self, query: &Query) -> Option<Arc<Answer>> {
        if !query.is_shareable {
            return self.fetch(query).await;
        }
        let waiter = match self.in_flight.lock().entry(query.key.clone()) {
            Entry::Occupied(mut leader) => {
                let (tx, rx) = oneshot::channel();
                leader.get_mut().push(tx);
                Some(rx)
            }
            Entry::Vacant(slot) => {
                slot.insert(Vec::new());
                None
            }
        };
        if let Some(waiter) = waiter {
            return waiter.await.ok().flatten();
        }
        let leader = Leader {
            proxy: self,
            key: Some(query.key.clone()),
        };
        let answer = self.fetch(query).await;
        leader.finish(answer.clone());
        answer
    }

    async fn fetch(&self, query: &Query) -> Option<Arc<Answer>> {
        let upstreams = Arc::clone(&self.upstreams.read());
        let started = Instant::now();
        let response = match timeout(TOTAL_TIMEOUT, upstreams.exchange(query.wire())).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                debug!(%error, "DNS query failed upstream");
                return None;
            }
            Err(_) => {
                debug!("DNS query timed out upstream");
                return None;
            }
        };
        self.stats.dns_latency(started.elapsed());
        self.stats.dns_bytes_up.add(query.wire().len() as u64);
        self.stats.dns_bytes_down.add(response.len() as u64);
        let answer = match message::parse_answer(response, query) {
            Ok(answer) => Arc::new(answer),
            Err(error) => {
                debug!(%error, "unusable DNS response");
                return None;
            }
        };
        let mut cache = self.cache.lock();
        // An answer fetched through a proxy or resolver set that was replaced
        // meanwhile must not refill the freshly emptied cache.
        if Arc::ptr_eq(&upstreams, &self.upstreams.read()) {
            if query.is_shareable {
                cache.insert(query.key.clone(), Arc::clone(&answer), Instant::now());
            }
            self.hints
                .lock()
                .record(&query.name_text(), &answer.addresses);
        }
        drop(cache);
        Some(answer)
    }
}

/// Owns an in-flight entry; if the leader is cancelled, followers get SERVFAIL.
struct Leader<'a> {
    proxy: &'a DnsProxy,
    key: Option<CacheKey>,
}

impl Leader<'_> {
    fn finish(mut self, answer: Option<Arc<Answer>>) {
        let Some(key) = self.key.take() else {
            return;
        };
        let waiters = self.proxy.in_flight.lock().remove(&key).unwrap_or_default();
        for waiter in waiters {
            let _ = waiter.send(answer.clone());
        }
    }
}

impl Drop for Leader<'_> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            self.proxy.in_flight.lock().remove(&key);
        }
    }
}

#[cfg(test)]
mod tests;
