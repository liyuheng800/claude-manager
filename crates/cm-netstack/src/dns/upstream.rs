//! Pipelined DNS over TCP (RFC 7766) to the configured resolvers, through the proxy.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::SocketAddrV4;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::net::tcp::OwnedWriteHalf;
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};
use tracing::debug;

use crate::dialer::Dialer;
use crate::socks5::ConnectError;

const ATTEMPT_TIMEOUT: Duration = Duration::from_millis(2500);
const IDLE_CLOSE: Duration = Duration::from_secs(30);
/// A request left unanswered this long means the connection has stopped working.
const STALE_REQUEST: Duration = Duration::from_secs(5);
/// In-flight requests on every connection before a second one is opened.
const SPILL_OVER: usize = 64;
const MAX_CONNECTIONS: usize = 2;
const MAX_IN_FLIGHT: usize = 256;
const QUEUE: usize = 64;
const MAX_MESSAGE_LEN: usize = u16::MAX as usize;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ExchangeError {
    #[error("could not reach the resolver through the proxy")]
    Connect(#[source] ConnectError),
    /// Queued behind a connection attempt that failed.
    #[error("resolver unreachable")]
    Unreachable,
    #[error("resolver connection closed")]
    Closed,
    #[error("resolver did not answer in time")]
    Timeout,
    #[error("no resolver configured")]
    NoResolver,
}

type Reply = oneshot::Sender<Result<Vec<u8>, ExchangeError>>;

pub(crate) struct Upstreams {
    resolvers: Vec<Resolver>,
}

impl Upstreams {
    /// No resolvers at all when there is no proxy to reach them through.
    pub(crate) fn new(addrs: &[SocketAddrV4], dialer: &Arc<Dialer>) -> Self {
        if !dialer.has_upstream() {
            return Self {
                resolvers: Vec::new(),
            };
        }
        let resolvers = addrs
            .iter()
            .map(|&addr| Resolver {
                addr,
                dialer: Arc::clone(dialer),
                connections: Mutex::new(Some(Vec::new())),
            })
            .collect();
        Self { resolvers }
    }

    /// Asks each resolver in order, giving each one attempt.
    pub(crate) async fn exchange(&self, query: &[u8]) -> Result<Vec<u8>, ExchangeError> {
        let mut last = ExchangeError::NoResolver;
        for resolver in &self.resolvers {
            match timeout(ATTEMPT_TIMEOUT, resolver.exchange(query)).await {
                Ok(Ok(response)) => return Ok(response),
                Ok(Err(error)) => {
                    debug!(resolver = %resolver.addr, %error, "DNS upstream attempt failed");
                    last = error;
                }
                Err(_) => {
                    debug!(resolver = %resolver.addr, "DNS upstream attempt timed out");
                    last = ExchangeError::Timeout;
                }
            }
        }
        Err(last)
    }

    /// Closes every resolver connection for good; nothing new is opened afterwards.
    pub(crate) fn close(&self) {
        for resolver in &self.resolvers {
            resolver.close();
        }
    }
}

impl Drop for Upstreams {
    fn drop(&mut self) {
        self.close();
    }
}

struct Resolver {
    addr: SocketAddrV4,
    dialer: Arc<Dialer>,
    /// `None` once closed, so a late retry cannot reach a replaced proxy.
    connections: Mutex<Option<Vec<Connection>>>,
}

impl Resolver {
    async fn exchange(&self, query: &[u8]) -> Result<Vec<u8>, ExchangeError> {
        if self.dialer.uses_https_dns() {
            if self.connections.lock().is_none() {
                return Err(ExchangeError::Closed);
            }
            return self
                .dialer
                .https_dns(self.addr, query)
                .await
                .map_err(|_| ExchangeError::Unreachable);
        }
        let (connection, is_new) = self.pick().ok_or(ExchangeError::Closed)?;
        match connection.exchange(query).await {
            // A pooled connection may have died while idle: retry once on a new one.
            Err(ExchangeError::Closed) if !is_new => {
                let fresh = self.open().ok_or(ExchangeError::Closed)?;
                fresh.exchange(query).await
            }
            result => result,
        }
    }

    fn pick(&self) -> Option<(Connection, bool)> {
        let mut guard = self.connections.lock();
        let connections = guard.as_mut()?;
        connections.retain(Connection::is_open);
        let least_loaded = connections.iter().min_by_key(|c| c.in_flight()).cloned();
        Some(match least_loaded {
            Some(connection)
                if connection.in_flight() < SPILL_OVER || connections.len() >= MAX_CONNECTIONS =>
            {
                (connection, false)
            }
            _ => (self.add(connections), true),
        })
    }

    fn open(&self) -> Option<Connection> {
        let mut guard = self.connections.lock();
        let connections = guard.as_mut()?;
        connections.retain(Connection::is_open);
        Some(self.add(connections))
    }

    fn add(&self, connections: &mut Vec<Connection>) -> Connection {
        let connection = Connection::spawn(self.addr, Arc::clone(&self.dialer));
        connections.push(connection.clone());
        connection
    }

    fn close(&self) {
        for connection in self.connections.lock().take().into_iter().flatten() {
            connection.task.abort();
        }
    }
}

#[derive(Clone)]
struct Connection {
    requests: mpsc::Sender<Request>,
    in_flight: Arc<AtomicUsize>,
    task: AbortHandle,
}

struct Request {
    query: Vec<u8>,
    reply: Reply,
}

impl Connection {
    fn spawn(addr: SocketAddrV4, dialer: Arc<Dialer>) -> Self {
        let (requests, receiver) = mpsc::channel(QUEUE);
        let task = tokio::spawn(run(addr, dialer, receiver)).abort_handle();
        Self {
            requests,
            in_flight: Arc::new(AtomicUsize::new(0)),
            task,
        }
    }

    fn is_open(&self) -> bool {
        !self.requests.is_closed()
    }

    fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::Relaxed)
    }

    async fn exchange(&self, query: &[u8]) -> Result<Vec<u8>, ExchangeError> {
        let _counted = InFlight::enter(&self.in_flight);
        let (reply, response) = oneshot::channel();
        let request = Request {
            query: query.to_vec(),
            reply,
        };
        self.requests
            .send(request)
            .await
            .map_err(|_| ExchangeError::Closed)?;
        response.await.map_err(|_| ExchangeError::Closed)?
    }
}

struct InFlight<'a>(&'a AtomicUsize);

impl<'a> InFlight<'a> {
    fn enter(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// One proxied TCP connection, opened when the first request arrives.
async fn run(addr: SocketAddrV4, dialer: Arc<Dialer>, mut requests: mpsc::Receiver<Request>) {
    let Some(first) = requests.recv().await else {
        return;
    };
    let stream = match dialer.connect(addr).await {
        Ok(stream) => stream,
        Err(error) => {
            requests.close();
            let _ = first.reply.send(Err(ExchangeError::Connect(error)));
            // Retrying these would only repeat the same failed connect.
            while let Ok(queued) = requests.try_recv() {
                let _ = queued.reply.send(Err(ExchangeError::Unreachable));
            }
            return;
        }
    };
    let (read, write) = stream.into_split();
    let codec = || {
        LengthDelimitedCodec::builder()
            .length_field_length(2)
            .max_frame_length(MAX_MESSAGE_LEN)
            .new_codec()
    };
    let mut reader = FramedRead::new(read, codec());
    let mut writer = FramedWrite::new(write, codec());
    let mut pipeline = Pipeline::default();
    let mut next = Some(first);
    let mut is_answered = false;
    loop {
        if let Some(request) = next.take()
            && let Err(error) = pipeline.send(&mut writer, request).await
        {
            debug!(resolver = %addr, %error, "DNS upstream write failed");
            break;
        }
        let stale_at = pipeline.oldest().map(|sent| sent + STALE_REQUEST);
        tokio::select! {
            request = requests.recv(), if pipeline.len() < MAX_IN_FLIGHT => match request {
                Some(request) => next = Some(request),
                None => break,
            },
            frame = reader.next() => match frame {
                Some(Ok(frame)) => {
                    if pipeline.complete(&frame) && !is_answered {
                        is_answered = true;
                        dialer.answered(addr);
                    }
                }
                Some(Err(error)) => {
                    debug!(resolver = %addr, %error, "DNS upstream read failed");
                    break;
                }
                None => break,
            },
            () = sleep(IDLE_CLOSE), if pipeline.len() == 0 => break,
            () = sleep_until(stale_at.unwrap_or_else(Instant::now)), if stale_at.is_some() => {
                debug!(resolver = %addr, "DNS upstream stopped answering");
                break;
            }
        }
    }
    if !is_answered && pipeline.len() > 0 {
        dialer.unanswered(addr);
    }
    // Close the queue before the waiters are dropped, so retries never pick this
    // connection again; the waiters then observe `Closed`.
    requests.close();
}

/// Requests sent on one connection, matched to answers by our own message IDs.
#[derive(Default)]
struct Pipeline {
    waiting: HashMap<u16, (u64, Reply)>,
    order: VecDeque<(Instant, u16, u64)>,
    next_id: u16,
    sequence: u64,
}

type Writer = FramedWrite<OwnedWriteHalf, LengthDelimitedCodec>;

impl Pipeline {
    fn len(&self) -> usize {
        self.waiting.len()
    }

    async fn send(&mut self, writer: &mut Writer, request: Request) -> io::Result<()> {
        let mut query = request.query;
        if request.reply.is_closed() || query.len() < 2 {
            return Ok(());
        }
        let id = self.free_id();
        query[..2].copy_from_slice(&id.to_be_bytes());
        writer.send(Bytes::from(query)).await?;
        self.sequence += 1;
        self.waiting.insert(id, (self.sequence, request.reply));
        self.order.push_back((Instant::now(), id, self.sequence));
        Ok(())
    }

    /// Hands `response` to the request it answers; false when it answers none.
    fn complete(&mut self, response: &[u8]) -> bool {
        let Some(id) = response
            .get(..2)
            .map(|id| u16::from_be_bytes([id[0], id[1]]))
        else {
            return false;
        };
        let Some((_, reply)) = self.waiting.remove(&id) else {
            return false;
        };
        let _ = reply.send(Ok(response.to_vec()));
        true
    }

    /// When the oldest unanswered request was sent.
    fn oldest(&mut self) -> Option<Instant> {
        while let Some(&(sent, id, sequence)) = self.order.front() {
            if self
                .waiting
                .get(&id)
                .is_some_and(|(seq, _)| *seq == sequence)
            {
                return Some(sent);
            }
            self.order.pop_front();
        }
        None
    }

    fn free_id(&mut self) -> u16 {
        // Terminates: at most MAX_IN_FLIGHT of the 65536 IDs are in use.
        loop {
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1);
            if !self.waiting.contains_key(&id) {
                return id;
            }
        }
    }
}
