//! Runs the proxy engine (Xray-core) for proxies the gateway cannot dial itself, and hands
//! every caller a SOCKS5 endpoint: the node itself for SOCKS5 proxies, otherwise a local
//! inbound on 127.0.0.1 with per-launch credentials that lives as long as its leases.
//!
//! One process (a core) runs per saved proxy and node, shared by everything that uses it
//! (the accounts' gateways, browsers, SSH routes, checks) and stopped a while after the last
//! lease goes. Drafts from the editor get a private core that stops with its lease. A core
//! that crashes is started again, on a new port with new credentials; holders follow it
//! through [`CoreWatch`].

mod config;
mod follow;
mod launch;
mod process;
mod program;
mod supervisor;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use cm_instance::{ProxyConfig, ProxyKind};
use cm_model::ProxyId;
use cm_proto::{ApiError, ErrorCode};
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

pub(crate) use self::follow::follow;

use self::config::Node;
use self::launch::Launcher;
use self::program::Program;
use crate::children::ChildRegistry;
use crate::proxy_upstream::Upstream;

/// How long a saved proxy's core keeps running after its last lease.
const IDLE: Duration = Duration::from_secs(30);
/// How long a caller waits for a core to answer, restarts included.
const START_LIMIT: Duration = Duration::from_secs(20);

/// Every running proxy engine process of this daemon.
pub(crate) struct ProxyCores {
    shared: Arc<Shared>,
}

/// A SOCKS5 endpoint to dial. Keep it (and its lease) for as long as connections use it.
/// Its password does not show in `Debug`.
#[derive(Debug)]
pub(crate) struct Endpoint {
    pub(crate) config: ProxyConfig,
    pub(crate) kind: ProxyKind,
    pub(crate) lease: Option<CoreLease>,
}

impl Endpoint {
    /// How the network gateway should judge failures through it.
    pub(crate) fn kind(&self) -> ProxyKind {
        self.kind
    }
}

/// Keeps a proxy engine process running; the last lease to drop stops it.
pub(crate) struct CoreLease {
    core: Arc<Core>,
}

impl std::fmt::Debug for CoreLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreLease")
            .field("core", &self.core.id)
            .finish()
    }
}

impl CoreLease {
    /// Which launch series this is: a new core (another node, or one started again after it
    /// stopped) has another id.
    pub(crate) fn core_id(&self) -> u64 {
        self.core.id
    }

    pub(crate) fn watch(&self) -> CoreWatch {
        CoreWatch {
            state: self.core.state.subscribe(),
        }
    }
}

impl Drop for CoreLease {
    fn drop(&mut self) {
        self.core
            .leases
            .send_modify(|count| *count = count.saturating_sub(1));
    }
}

/// Follows a core across restarts.
pub(crate) struct CoreWatch {
    state: watch::Receiver<CoreState>,
}

impl CoreWatch {
    /// The core's endpoint once it runs somewhere other than `current` (after a restart);
    /// `None` once it has stopped for good.
    pub(crate) async fn moved(&mut self, current: &ProxyConfig) -> Option<ProxyConfig> {
        loop {
            match &*self.state.borrow_and_update() {
                CoreState::Running(config) if config != current => return Some(config.clone()),
                CoreState::Failed(_) | CoreState::Stopped => return None,
                _ => {}
            }
            self.state.changed().await.ok()?;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Owner {
    Proxy(ProxyId),
    Draft(u64),
}

impl Owner {
    fn is_draft(self) -> bool {
        matches!(self, Self::Draft(_))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CoreKey {
    owner: Owner,
    node: [u8; 32],
}

#[derive(Debug, Clone)]
enum CoreState {
    Starting,
    Running(ProxyConfig),
    /// Crashed; starting again after a pause.
    Restarting,
    /// The first launch failed; nothing is retried.
    Failed(ApiError),
    Stopped,
}

impl CoreState {
    fn is_settled(&self) -> bool {
        !matches!(self, Self::Starting | Self::Restarting)
    }

    fn is_over(&self) -> bool {
        matches!(self, Self::Failed(_) | Self::Stopped)
    }
}

struct Core {
    id: u64,
    key: CoreKey,
    leases: watch::Sender<usize>,
    state: watch::Sender<CoreState>,
    /// Someone new asked: a pause before a restart ends early.
    retry: Notify,
}

struct Shared {
    launcher: Launcher,
    idle: Duration,
    cores: Mutex<HashMap<CoreKey, Arc<Core>>>,
    next_id: AtomicU64,
    closing: CancellationToken,
}

impl ProxyCores {
    /// Cores of the bundled proxy engine, run in `work_dir`; `children` records them for the next
    /// daemon. They all stop on [`ProxyCores::stop_all`] or when this is dropped.
    pub(crate) fn new(children: ChildRegistry, work_dir: PathBuf) -> Self {
        Self::with(
            Launcher {
                program: Program::Bundled,
                children: Some(children),
                work_dir,
            },
            IDLE,
            CancellationToken::new(),
        )
    }

    /// Stops every core for good: the daemon is closing.
    pub(crate) fn stop_all(&self) {
        self.shared.closing.cancel();
    }

    /// No program at all: every core fails with `proxy_core_failed`. For parts of the daemon
    /// built without one, such as tests.
    pub(crate) fn unavailable() -> Self {
        Self::with(
            Launcher {
                program: Program::At(PathBuf::new()),
                children: None,
                work_dir: std::env::temp_dir(),
            },
            IDLE,
            CancellationToken::new(),
        )
    }

    fn with(launcher: Launcher, idle: Duration, closing: CancellationToken) -> Self {
        Self {
            shared: Arc::new(Shared {
                launcher,
                idle,
                cores: Mutex::default(),
                next_id: AtomicU64::new(1),
                closing,
            }),
        }
    }

    /// The endpoint for `upstream` from the editor, which is not saved: a node gets a private
    /// core that stops when the lease goes.
    pub(crate) async fn endpoint(&self, upstream: Upstream) -> Result<Endpoint, ApiError> {
        let draft = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        self.acquire(Owner::Draft(draft), upstream).await
    }

    /// The endpoint for saved proxy `id`, starting its core when it needs one. Everything
    /// that uses the same proxy and node shares that core.
    pub(crate) async fn proxy_endpoint(
        &self,
        id: ProxyId,
        upstream: Upstream,
    ) -> Result<Endpoint, ApiError> {
        self.acquire(Owner::Proxy(id), upstream).await
    }

    /// Whether the bundled proxy engine can be found.
    pub(crate) fn is_installed(&self) -> bool {
        self.shared.launcher.program.find().is_some()
    }

    async fn acquire(&self, owner: Owner, upstream: Upstream) -> Result<Endpoint, ApiError> {
        let core = match upstream {
            Upstream::Socks(config) => {
                return Ok(Endpoint {
                    config,
                    kind: ProxyKind::Server,
                    lease: None,
                });
            }
            Upstream::Core(core) => core,
        };
        let key = CoreKey {
            owner,
            node: core.key,
        };
        let node = Node::of(&core.spec);
        let http_chain = core.spec.summary().protocol == cm_model::ProxyProtocol::Http
            && core.spec.value()["outbounds"]
                .as_array()
                .is_some_and(|list| list.len() > 1);
        drop(core);
        let mut endpoint = self.acquire_node(key, node).await?;
        if http_chain {
            endpoint.kind = ProxyKind::HttpChain;
        }
        Ok(endpoint)
    }

    async fn acquire_node(&self, key: CoreKey, node: Node) -> Result<Endpoint, ApiError> {
        let lease = self.shared.lease(key, node);
        let mut state = lease.core.state.subscribe();
        let settled =
            tokio::time::timeout(START_LIMIT, state.wait_for(CoreState::is_settled)).await;
        let result = match settled {
            Ok(Ok(state)) => match &*state {
                CoreState::Running(config) => Ok(config.clone()),
                CoreState::Failed(error) => Err(error.clone()),
                _ => Err(core_failed("the proxy engine stopped")),
            },
            Ok(Err(_)) => Err(core_failed("the proxy engine stopped")),
            Err(_) => Err(core_failed("the proxy engine did not answer in time")),
        };
        result.map(|config| Endpoint {
            config,
            kind: ProxyKind::Relay,
            lease: Some(lease),
        })
    }
}

impl Drop for ProxyCores {
    fn drop(&mut self) {
        self.shared.closing.cancel();
    }
}

impl Shared {
    /// A lease on the core for `key`, starting one when none runs.
    fn lease(self: &Arc<Self>, key: CoreKey, node: Node) -> CoreLease {
        let mut cores = self.cores.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(core) = cores
            .get(&key)
            .filter(|core| !core.state.borrow().is_over())
        {
            core.leases.send_modify(|count| *count += 1);
            core.retry.notify_one();
            return CoreLease {
                core: Arc::clone(core),
            };
        }
        let core = Arc::new(Core {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            key,
            leases: watch::Sender::new(1),
            state: watch::Sender::new(CoreState::Starting),
            retry: Notify::new(),
        });
        cores.insert(key, Arc::clone(&core));
        tracing::debug!(
            core = core.id,
            draft = key.owner.is_draft(),
            "starting a proxy engine"
        );
        tokio::spawn(supervisor::run(Arc::clone(self), Arc::clone(&core), node));
        CoreLease { core }
    }

    /// Takes an unused core out of the registry; false when someone holds a lease again.
    fn retire(&self, core: &Arc<Core>) -> bool {
        let mut cores = self.cores.lock().unwrap_or_else(PoisonError::into_inner);
        if *core.leases.borrow() > 0 {
            return false;
        }
        if cores
            .get(&core.key)
            .is_some_and(|found| Arc::ptr_eq(found, core))
        {
            cores.remove(&core.key);
        }
        true
    }

    /// The core is over: out of the registry, and its holders told.
    fn finish(&self, core: &Arc<Core>, state: CoreState) {
        {
            let mut cores = self.cores.lock().unwrap_or_else(PoisonError::into_inner);
            if cores
                .get(&core.key)
                .is_some_and(|found| Arc::ptr_eq(found, core))
            {
                cores.remove(&core.key);
            }
        }
        core.state.send_replace(state);
    }

    #[cfg(all(test, unix))]
    fn running(&self) -> usize {
        self.cores
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

pub(crate) fn core_failed(message: &str) -> ApiError {
    ApiError::new(ErrorCode::ProxyCoreFailed, message)
}

#[cfg(test)]
mod lifecycle_tests;
#[cfg(test)]
mod real_tests;
