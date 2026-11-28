//! The provider abstraction through which the rest of TS Remote sees Tailscale.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::Mutex;

use crate::error::TailscaleError;
use crate::model::{PingOptions, PingReport, TailnetSnapshot, WhoisInfo};

/// Read-only access to the local Tailscale installation.
///
/// Implementations must never change Tailscale's configuration.
#[async_trait]
pub trait TailscaleProvider: Send + Sync + 'static {
    /// Current state of the tailnet as seen by this machine.
    async fn status(&self) -> Result<TailnetSnapshot, TailscaleError>;

    /// Security decisions must not reuse a cached peer map after revocation.
    async fn status_for_authorization(&self) -> Result<TailnetSnapshot, TailscaleError> {
        self.status().await
    }

    /// Asks Tailscale which node owns `addr`. `Ok(None)` means that the
    /// address does not belong to any node this machine knows.
    async fn whois(&self, addr: IpAddr) -> Result<Option<WhoisInfo>, TailscaleError>;

    /// Tailscale-level ping; reports the path each answer took.
    async fn ping(&self, addr: IpAddr, options: PingOptions) -> Result<PingReport, TailscaleError>;

    /// Human readable description of the back end, for diagnostics.
    fn describe(&self) -> String;
}

#[async_trait]
impl<T: TailscaleProvider + ?Sized> TailscaleProvider for Arc<T> {
    async fn status(&self) -> Result<TailnetSnapshot, TailscaleError> {
        (**self).status().await
    }

    async fn status_for_authorization(&self) -> Result<TailnetSnapshot, TailscaleError> {
        (**self).status_for_authorization().await
    }

    async fn whois(&self, addr: IpAddr) -> Result<Option<WhoisInfo>, TailscaleError> {
        (**self).whois(addr).await
    }

    async fn ping(&self, addr: IpAddr, options: PingOptions) -> Result<PingReport, TailscaleError> {
        (**self).ping(addr, options).await
    }

    fn describe(&self) -> String {
        (**self).describe()
    }
}

struct Cached {
    at: Instant,
    result: Result<TailnetSnapshot, TailscaleError>,
}

/// Reuses a status snapshot for a short time.
///
/// Several components (GUI refresh, listener bind check, path monitor) ask
/// for the status independently; without a cache each request would start a
/// `tailscale.exe` process. Only `status` is cached: `whois` is used for
/// security decisions and `ping` is a measurement, so both always run fresh.
pub struct CachingProvider<P> {
    inner: P,
    ttl: Duration,
    cache: Mutex<Option<Cached>>,
}

impl<P: TailscaleProvider> CachingProvider<P> {
    pub fn new(inner: P, ttl: Duration) -> Self {
        Self {
            inner,
            ttl,
            cache: Mutex::new(None),
        }
    }

    /// Fetches a new snapshot regardless of the cache age.
    pub async fn status_fresh(&self) -> Result<TailnetSnapshot, TailscaleError> {
        let mut guard = self.cache.lock().await;
        let result = self.inner.status().await;
        *guard = Some(Cached {
            at: Instant::now(),
            result: result.clone(),
        });
        result
    }

    /// Discards the cached snapshot.
    pub async fn invalidate(&self) {
        *self.cache.lock().await = None;
    }
}

#[async_trait]
impl<P: TailscaleProvider> TailscaleProvider for CachingProvider<P> {
    async fn status_for_authorization(&self) -> Result<TailnetSnapshot, TailscaleError> {
        self.inner.status_for_authorization().await
    }
    async fn status(&self) -> Result<TailnetSnapshot, TailscaleError> {
        // Holding the lock across the fetch makes concurrent callers share a
        // single CLI invocation instead of each starting their own.
        let mut guard = self.cache.lock().await;
        if let Some(cached) = guard.as_ref()
            && cached.at.elapsed() < self.ttl
        {
            return cached.result.clone();
        }
        let result = self.inner.status().await;
        *guard = Some(Cached {
            at: Instant::now(),
            result: result.clone(),
        });
        result
    }

    async fn whois(&self, addr: IpAddr) -> Result<Option<WhoisInfo>, TailscaleError> {
        self.inner.whois(addr).await
    }

    async fn ping(&self, addr: IpAddr, options: PingOptions) -> Result<PingReport, TailscaleError> {
        self.inner.ping(addr, options).await
    }

    fn describe(&self) -> String {
        format!(
            "{} (status cached for {} ms)",
            self.inner.describe(),
            self.ttl.as_millis()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::BackendState;
    use crate::testing::StaticProvider;

    #[tokio::test]
    async fn status_is_cached_within_the_ttl() {
        let inner = Arc::new(StaticProvider::running("desk", "100.64.0.1"));
        let cached = CachingProvider::new(inner.clone(), Duration::from_secs(60));
        for _ in 0..5 {
            assert_eq!(
                cached.status().await.unwrap().backend,
                BackendState::Running
            );
        }
        assert_eq!(inner.status_calls(), 1);

        cached.status_fresh().await.unwrap();
        assert_eq!(inner.status_calls(), 2);

        cached.invalidate().await;
        cached.status().await.unwrap();
        assert_eq!(inner.status_calls(), 3);
    }

    #[tokio::test]
    async fn authorization_never_reuses_the_display_cache() {
        let inner = Arc::new(StaticProvider::running("desk", "100.64.0.1"));
        inner.update(|snapshot| {
            snapshot
                .peers
                .push(crate::testing::device("peer", "nPEER", "100.64.0.2"))
        });
        let cached = CachingProvider::new(inner.clone(), Duration::from_secs(60));
        assert_eq!(cached.status().await.unwrap().peers.len(), 1);
        inner.update(|snapshot| snapshot.peers.clear());
        assert_eq!(cached.status().await.unwrap().peers.len(), 1);
        assert!(
            cached
                .status_for_authorization()
                .await
                .unwrap()
                .peers
                .is_empty()
        );
        assert_eq!(inner.status_calls(), 2);
    }

    #[tokio::test]
    async fn zero_ttl_disables_the_cache() {
        let inner = Arc::new(StaticProvider::running("desk", "100.64.0.1"));
        let cached = CachingProvider::new(inner.clone(), Duration::ZERO);
        cached.status().await.unwrap();
        cached.status().await.unwrap();
        assert_eq!(inner.status_calls(), 2);
    }

    #[tokio::test]
    async fn errors_are_cached_too() {
        let inner = Arc::new(StaticProvider::failing(TailscaleError::ServiceNotRunning(
            "x".into(),
        )));
        let cached = CachingProvider::new(inner.clone(), Duration::from_secs(60));
        assert!(cached.status().await.is_err());
        assert!(cached.status().await.is_err());
        assert_eq!(inner.status_calls(), 1);
    }

    #[tokio::test]
    async fn concurrent_callers_share_one_fetch() {
        let inner = Arc::new(StaticProvider::running("desk", "100.64.0.1"));
        let cached = Arc::new(CachingProvider::new(inner.clone(), Duration::from_secs(60)));
        let mut tasks = Vec::new();
        for _ in 0..16 {
            let cached = cached.clone();
            tasks.push(tokio::spawn(async move { cached.status().await.unwrap() }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(inner.status_calls(), 1);
    }

    #[tokio::test]
    async fn whois_is_never_cached() {
        let inner = Arc::new(StaticProvider::running("desk", "100.64.0.1"));
        let cached = CachingProvider::new(inner.clone(), Duration::from_secs(60));
        let addr: IpAddr = "100.64.0.1".parse().unwrap();
        cached.whois(addr).await.unwrap();
        cached.whois(addr).await.unwrap();
        assert_eq!(inner.whois_calls(), 2);
    }
}
