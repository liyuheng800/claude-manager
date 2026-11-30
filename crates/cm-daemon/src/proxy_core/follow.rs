//! Keeps a network gateway on its core across restarts.

use std::sync::Arc;

use cm_instance::NetStack;

use super::Endpoint;

/// Points `net` at `endpoint` from now on, following its core to wherever it runs after a
/// restart, and holds the lease for as long as `net` lives.
pub(crate) fn follow(net: &Arc<NetStack>, endpoint: Endpoint) {
    let Some(lease) = endpoint.lease else {
        return;
    };
    let closed = net.closed();
    let net = Arc::downgrade(net);
    let mut current = endpoint.config;
    let mut watch = lease.watch();
    tokio::spawn(async move {
        let _lease = lease;
        tokio::pin!(closed);
        loop {
            let moved = tokio::select! {
                () = &mut closed => return,
                moved = watch.moved(&current) => moved,
            };
            let (Some(config), Some(net)) = (moved, net.upgrade()) else {
                return;
            };
            net.set_upstream(config.clone(), endpoint.kind);
            current = config;
        }
    });
}
