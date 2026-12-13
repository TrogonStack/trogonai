//! Long-lived HTTP client pooling for one gateway origin.
//!
//! The underlying `ureq` agent already acquires, releases, and synchronizes connections; this wrapper owns client lifetime, launch warming, and idle staleness the agent does not express in product terms.

use std::io::Read as _;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread;
use std::time::Duration;

use trogonai_harness_host::GatewayHttpPool;

mod constants;
use constants::{DEFAULT_TTL_MS, WARM_TEARDOWN_WAIT_MS};

/// Parsed origin used for warming and staleness checks.
struct Origin {
    host: String,
    port: u16,
    tls: bool,
}

/// Whether pool memory was released or left for an in-flight warm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestroyDisposition {
    /// Pool resources released; the [`HttpPool`] itself may be dropped.
    Destroyed,
    /// A warm flight is still connecting; the pool is intentionally leaked.
    AbandonedWarmFlight,
    /// Cancelled request workers still own the pool after the teardown deadline.
    AbandonedRequests,
}

/// Process-long pooled HTTP client for gateway chat traffic.
#[derive(Debug)]
pub struct HttpPool {
    inner: Mutex<Inner>,
    requests: Mutex<Vec<Weak<crate::http_agent::RequestCancellation>>>,
    requests_done: Condvar,
    ttl_ms: AtomicI64,
    last_activity_ms: AtomicI64,
    warm_started: AtomicBool,
    warm_done: AtomicBool,
    deinitialized: AtomicBool,
    /// Connections this wrapper believes are idle in the agent after [`Self::warm`].
    free_connections: AtomicUsize,
    /// The trust every agent this pool builds uses, kept so an agent rebuilt
    /// after a drain trusts what the first one did.
    tls_config: Option<ureq::tls::TlsConfig>,
}

#[derive(Debug)]
struct Inner {
    agent: ureq::Agent,
}

impl Default for HttpPool {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpPool {
    /// Creates an empty pool backed by a fresh agent.
    #[must_use]
    pub fn new() -> Self {
        Self::with_ttl_ms(DEFAULT_TTL_MS)
    }

    /// Creates a pool whose idle connections expire after `ttl_ms`.
    #[must_use]
    pub fn with_ttl_ms(ttl_ms: i64) -> Self {
        Self::build(ttl_ms, crate::tls_roots::process_tls_config())
    }

    /// Creates a pool that trusts `roots` in addition to the bundled public
    /// roots, whatever the process installed.
    #[must_use]
    pub fn with_extra_roots(roots: &crate::tls_roots::ExtraTlsRoots) -> Self {
        Self::build(DEFAULT_TTL_MS, Some(roots.tls_config()))
    }

    fn build(ttl_ms: i64, tls_config: Option<&ureq::tls::TlsConfig>) -> Self {
        Self {
            inner: Mutex::new(Inner {
                agent: build_agent(ttl_ms, tls_config),
            }),
            requests: Mutex::new(Vec::new()),
            requests_done: Condvar::new(),
            ttl_ms: AtomicI64::new(ttl_ms),
            last_activity_ms: AtomicI64::new(0),
            warm_started: AtomicBool::new(false),
            warm_done: AtomicBool::new(false),
            deinitialized: AtomicBool::new(false),
            free_connections: AtomicUsize::new(0),
            tls_config: tls_config.cloned(),
        }
    }

    /// Aborts tracked requests and bounds the wait for their resources to be released.
    pub fn deinit(&self) -> DestroyDisposition {
        if self.deinitialized.swap(true, Ordering::AcqRel) {
            return DestroyDisposition::Destroyed;
        }
        let requests = self.requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for request in requests.iter().filter_map(Weak::upgrade) {
            request.abort();
        }
        let (requests, _) = self
            .requests_done
            .wait_timeout_while(requests, Duration::from_millis(WARM_TEARDOWN_WAIT_MS), |requests| {
                !requests.is_empty()
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let remaining_requests = !requests.is_empty();
        drop(requests);
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .agent = build_agent(self.ttl_ms.load(Ordering::Acquire), self.tls_config.as_ref());
        self.free_connections.store(0, Ordering::Release);
        if remaining_requests {
            return DestroyDisposition::AbandonedRequests;
        }
        if self.warm_started.load(Ordering::Acquire) && !self.warm_done.load(Ordering::Acquire) {
            let mut waited_ms = 0_u64;
            while !self.warm_done.load(Ordering::Acquire) && waited_ms < WARM_TEARDOWN_WAIT_MS {
                thread::sleep(Duration::from_millis(10));
                waited_ms += 10;
            }
            if !self.warm_done.load(Ordering::Acquire) {
                return DestroyDisposition::AbandonedWarmFlight;
            }
        }
        DestroyDisposition::Destroyed
    }

    pub(crate) fn track_request<'a>(
        &'a self,
        request: &Arc<crate::http_agent::RequestCancellation>,
    ) -> RequestFlight<'a> {
        let mut requests = self.requests.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.deinitialized.load(Ordering::Acquire) {
            request.abort();
        }
        let request = Arc::downgrade(request);
        requests.push(request.clone());
        RequestFlight { pool: self, request }
    }

    /// Records that a connection was returned to the pool.
    pub fn note_activity(&self) {
        self.last_activity_ms.store(now_ms(), Ordering::Release);
    }

    /// Free-connection count for observability and tests.
    #[must_use]
    pub fn free_connection_count(&self) -> usize {
        self.free_connections.load(Ordering::Acquire)
    }

    /// Returns a shared agent after applying the idle-staleness policy.
    #[must_use]
    pub fn agent_for(&self, url: &str) -> ureq::Agent {
        self.drain_if_stale(url);
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .agent
            .clone()
    }

    /// Spawns the warmer on a detached thread, at most once per pool.
    ///
    /// Test builds never spawn; call [`Self::warm`] synchronously instead.
    pub fn warm_async(self: &Arc<Self>, url: &str) {
        if cfg!(test) {
            return;
        }
        if self.warm_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let pool = Arc::clone(self);
        let url = url.to_owned();
        if thread::Builder::new()
            .name("trogonai-http-pool-warm".to_owned())
            .spawn(move || {
                pool.warm(&url);
                pool.warm_done.store(true, Ordering::Release);
            })
            .is_err()
        {
            self.warm_started.store(false, Ordering::Release);
        }
    }

    /// Establishes one connection to the URL's origin and parks it in the pool.
    ///
    /// Failures are ignored; they must never propagate to callers.
    pub(crate) fn warm(&self, url: &str) {
        let Some(origin) = parse_origin(url) else {
            return;
        };
        if origin.tls {
            let _ = self.ensure_tls_ready();
        }
        let started = now_ms();
        let agent = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .agent
            .clone();
        let warm_url = format!(
            "{}://{}:{}/",
            if origin.tls { "https" } else { "http" },
            origin.host,
            origin.port
        );
        let request = ureq::http::Request::builder()
            .method("HEAD")
            .uri(&warm_url)
            .body(&[] as &[u8])
            .ok();
        if let Some(request) = request
            && let Ok(response) = agent.run(request)
        {
            let mut reader = response.into_body().into_reader();
            let mut discard = Vec::new();
            let _ = reader.read_to_end(&mut discard);
            self.free_connections.store(1, Ordering::Release);
            self.note_activity();
            let _ = started;
            return;
        }
        if !origin.tls && std::net::TcpStream::connect((origin.host.as_str(), origin.port)).is_ok() {
            self.free_connections.store(1, Ordering::Release);
            self.note_activity();
        }
        let _ = started;
    }

    fn ensure_tls_ready(&self) -> Result<(), ()> {
        let _ = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .agent
            .clone();
        Ok(())
    }

    fn drain_if_stale(&self, url: &str) {
        let last = self.last_activity_ms.load(Ordering::Acquire);
        if last == 0 {
            return;
        }
        let now = now_ms();
        let idle_ms = now - last;
        let ttl_ms = self.ttl_ms.load(Ordering::Acquire);
        if idle_ms <= ttl_ms {
            return;
        }
        if parse_origin(url).is_none() {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.agent = build_agent(ttl_ms, self.tls_config.as_ref());
        self.free_connections.store(0, Ordering::Release);
        self.last_activity_ms.store(now, Ordering::Release);
    }
}

pub(crate) struct RequestFlight<'a> {
    pool: &'a HttpPool,
    request: Weak<crate::http_agent::RequestCancellation>,
}

impl Drop for RequestFlight<'_> {
    fn drop(&mut self) {
        let mut requests = self
            .pool
            .requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        requests.retain(|request| !request.ptr_eq(&self.request));
        self.pool.requests_done.notify_all();
    }
}

impl GatewayHttpPool for HttpPool {
    fn warm_async(self: Arc<Self>, url: &str) {
        HttpPool::warm_async(&self, url);
    }
}

impl Drop for HttpPool {
    fn drop(&mut self) {
        let _ = self.deinit();
    }
}

fn build_agent(ttl_ms: i64, tls_config: Option<&ureq::tls::TlsConfig>) -> ureq::Agent {
    let mut config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_idle_age(Duration::from_millis(u64::try_from(ttl_ms.max(0)).unwrap_or(0)));
    if let Some(tls_config) = tls_config {
        config = config.tls_config(tls_config.clone());
    }
    crate::http_agent::cancellable_agent(config.build())
}

fn parse_origin(url: &str) -> Option<Origin> {
    let (tls, rest) = url
        .strip_prefix("https://")
        .map(|rest| (true, rest))
        .or_else(|| url.strip_prefix("http://").map(|rest| (false, rest)))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let (host, port) = authority.rsplit_once(':')?;
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(Origin {
        host: host.to_owned(),
        port: port.parse().ok()?,
        tls,
    })
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests;
