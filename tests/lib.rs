//! Shared helpers for the workspace-level integration tests.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use tsremote_core::config::BindMode;
use tsremote_core::{AppPaths, Config, DataScope};
use tsremote_ipc::ControlClient;
use tsremote_ipc::client::ClientError;
use tsremote_ipc::control::{Request, Response};
use tsremote_service::{Daemon, DaemonOptions, RunMode};
use tsremote_tailscale::TailscaleProvider;

pub const TIMEOUT: Duration = Duration::from_secs(20);

/// A name that is unique across test processes and within this one.
pub fn unique(tag: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        "{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )
}

/// A UDP port that was free a moment ago on `ip`.
pub fn free_udp_port(ip: &str) -> u16 {
    std::net::UdpSocket::bind((ip, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Configuration with short timers, suitable for tests.
pub fn test_config(port: u16) -> Config {
    let mut config = Config::default();
    config.network.port = port;
    config.network.connect_timeout_ms = 2_000;
    config.network.auth_timeout_ms = 3_000;
    config.network.bind_retry_interval_ms = 500;
    config.session.heartbeat_interval_ms = 100;
    config.session.heartbeat_timeout_ms = 800;
    config.session.reconnect_initial_delay_ms = 100;
    config.session.reconnect_max_delay_ms = 400;
    config.tailscale.status_cache_ms = 0;
    config.agent.auto_start = false;
    config
}

/// A daemon running inside the test process, with its own data directory.
pub struct TestDaemon {
    pub daemon: Option<Daemon>,
    pub instance: String,
    pub dir: PathBuf,
    pub config: Config,
}

impl TestDaemon {
    /// Loopback (development) mode daemon.
    pub async fn loopback(tag: &str) -> Self {
        let mut config = test_config(free_udp_port("127.0.0.1"));
        config.network.bind = BindMode::Loopback;
        Self::start(&unique(tag), config, None).await
    }

    pub async fn start(
        instance: &str,
        config: Config,
        tailscale: Option<Arc<dyn TailscaleProvider>>,
    ) -> Self {
        let dir = std::env::temp_dir().join(format!("tsremote-it-{instance}"));
        let daemon = Self::try_start(instance, &dir, config.clone(), tailscale)
            .await
            .unwrap();
        Self {
            daemon: Some(daemon),
            instance: instance.to_owned(),
            dir,
            config,
        }
    }

    pub async fn try_start(
        instance: &str,
        dir: &std::path::Path,
        config: Config,
        tailscale: Option<Arc<dyn TailscaleProvider>>,
    ) -> Result<Daemon, tsremote_service::DaemonError> {
        let paths = AppPaths::with_data_dir(DataScope::User, dir, Some(instance)).unwrap();
        let mut options = DaemonOptions::new(RunMode::Console, paths, config);
        options.tailscale = tailscale;
        Daemon::start(options).await
    }

    pub fn daemon(&self) -> &Daemon {
        self.daemon.as_ref().expect("daemon is running")
    }

    pub async fn client(&self) -> ControlClient {
        ControlClient::connect(&self.daemon().control_pipe_name(), Duration::from_secs(5))
            .await
            .unwrap()
    }

    /// Address of the QUIC listener, waiting until it is up.
    pub async fn listener_addr(&self) -> std::net::SocketAddr {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(addr) = self.daemon().listener_addr() {
                return addr;
            }
            assert!(Instant::now() < deadline, "the listener did not start");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    pub async fn stop(&mut self) {
        if let Some(daemon) = self.daemon.take() {
            daemon.shutdown().await;
        }
    }

    /// Stops the daemon and removes its data.
    pub async fn cleanup(mut self) {
        self.stop().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub async fn call(client: &ControlClient, request: Request) -> Result<Response, ClientError> {
    client.call(request, TIMEOUT).await
}

/// Error kind of a failed request (`not_paired`, ...).
pub fn kind(result: Result<Response, ClientError>) -> String {
    match result {
        Err(e) => e
            .service_kind()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("client: {e}")),
        Ok(response) => format!("unexpectedly ok: {response:?}"),
    }
}

/// Polls an async condition until it holds.
pub async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + TIMEOUT;
    while !check().await {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}
