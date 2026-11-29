//! Supervision of the QUIC listener.
//!
//! The listener is bound to this machine's Tailscale address and nothing
//! else. That address only exists while Tailscale is running and can change,
//! so the supervisor keeps comparing the bound address with the current one
//! and re-binds when necessary.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use tokio::sync::watch;
use tsremote_ipc::control::ListenerView;
use tsremote_network::Listener;
use tsremote_protocol::close_code;
use tsremote_tailscale::TailscaleProvider;

use crate::state::Shared;

/// Address the listener should currently be bound to, or why there is none.
async fn desired_address(shared: &Shared) -> Result<IpAddr, String> {
    if shared.loopback() {
        return Ok(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    let snapshot = shared.tailscale.status().await.map_err(|e| e.to_string())?;
    if !snapshot.backend.is_running() {
        return Err(format!(
            "Tailscale is {}. {}",
            snapshot.backend,
            snapshot.backend.hint()
        ));
    }
    snapshot
        .self_device
        .as_ref()
        .and_then(|d| d.preferred_address())
        .ok_or_else(|| "Tailscale has not assigned an address to this device yet".to_owned())
}

struct Bound {
    listener: Arc<Listener>,
    ip: IpAddr,
}

impl Bound {
    async fn close(self, reason: &str) {
        self.listener.close(close_code::SHUTDOWN, reason);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), self.listener.wait_idle())
            .await;
    }
}

pub(crate) async fn run(shared: Arc<Shared>, mut shutdown: watch::Receiver<bool>) {
    let network = shared.config.network.clone();
    let mut bound: Option<Bound> = None;
    let mut accepting = shared.accepting_incoming.subscribe();
    loop {
        if *shutdown.borrow() {
            break;
        }
        if !*accepting.borrow() {
            // The program is not running: refuse new connections instead of
            // leaving this computer reachable.
            if let Some(old) = bound.take() {
                tracing::info!(address = %old.ip, "paused by the window; closing the listener");
                old.close("paused").await;
            }
            shared.set_listener(ListenerView::Waiting {
                reason: "已暂停接收连接（退出程序时停止被控）；重新打开 TS Remote 即可恢复。"
                    .into(),
            });
            tokio::select! {
                _ = accepting.changed() => {}
                _ = shutdown.changed() => {}
            }
            continue;
        }
        let desired = desired_address(&shared).await;

        // Stop listening when the address is gone or has changed.
        let stale = match (&bound, &desired) {
            (Some(current), Ok(ip)) => current.ip != *ip,
            (Some(_), Err(_)) => true,
            (None, _) => false,
        };
        if stale && let Some(old) = bound.take() {
            tracing::warn!(address = %old.ip, "the listener address is no longer valid; closing the listener");
            old.close("address changed").await;
        }

        match (&bound, desired) {
            (Some(_), _) => {}
            (None, Ok(ip)) => {
                let addr = SocketAddr::new(ip, network.port);
                match Listener::bind(addr, &shared.identity, &network) {
                    Ok(listener) => {
                        let listener = Arc::new(listener);
                        let local = listener.local_addr();
                        tracing::info!(address = %local, "listening for TS Remote connections (QUIC/UDP)");
                        let (accepting, manager) = (listener.clone(), shared.manager.clone());
                        tokio::spawn(async move {
                            while let Some(incoming) = accepting.accept().await {
                                manager.accept(incoming);
                            }
                        });
                        shared.set_listener(ListenerView::Listening { addr: local });
                        bound = Some(Bound { listener, ip });
                    }
                    Err(e) => {
                        tracing::warn!(%addr, error = %e, "cannot listen");
                        shared.set_listener(ListenerView::Waiting {
                            reason: e.to_string(),
                        });
                    }
                }
            }
            (None, Err(reason)) => {
                if !matches!(shared.listener_view(), ListenerView::Waiting { .. }) {
                    tracing::warn!(%reason, "not listening");
                }
                shared.set_listener(ListenerView::Waiting { reason });
            }
        }

        tokio::select! {
            () = tokio::time::sleep(network.bind_retry_interval()) => {}
            _ = shutdown.changed() => {}
            _ = accepting.changed() => {}
        }
    }
    if let Some(current) = bound.take() {
        current.close("shutdown").await;
    }
}
