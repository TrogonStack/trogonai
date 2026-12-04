//! Unit tests for the `entry::gateway_pool` module.

use std::sync::atomic::AtomicUsize;

use async_trait::async_trait;
use trogonai_harness_auth::credentials::CatalogAccess;
use trogonai_harness_gateway::CatalogView;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_interaction::app_provider_runtime::Runtime as ProviderRuntime;
use trogonai_harness_types::ModelId;

use super::*;

fn entry(raw: &str) -> CatalogEntry {
    CatalogEntry {
        name: None,
        premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
        id: ModelId::new(raw).expect("a model id"),
        model_type: "language".to_owned(),
        released: 0,
        has_tool_use: false,
        has_reasoning: false,
        reasoning_efforts: Vec::new(),
        supports_fast_mode: false,
        has_vision: false,
        has_file_input: false,
        has_web_search: false,
        has_explicit_caching: false,
        has_implicit_caching: false,
        context_window: 0,
        max_tokens: 0,
        web_search_price: None,
    }
}

pub fn request() -> CatalogRequest<'static> {
    CatalogRequest {
        access: CatalogAccess::HostManaged,
        endpoint: "/coding-agent/v1/models",
        view: CatalogView::default(),
    }
}

struct FakeAsyncCatalog {
    entries: Vec<CatalogEntry>,
}

#[async_trait]
impl CatalogSource for FakeAsyncCatalog {
    async fn fetch(&self, _request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        Ok(self.entries.clone())
    }
}

#[test]
fn blocking_adapter_runs_the_async_fetch_to_completion() {
    let adapter = BlockingModelCatalogSource::new(FakeAsyncCatalog {
        entries: vec![entry("gateway/gpt")],
    });
    let cancel = CancelToken::new();
    let result = adapter.fetch(&request(), &cancel).expect("a catalog");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].id, ModelId::new("gateway/gpt").unwrap());
}

#[test]
fn blocking_adapter_reports_cancellation_observed_after_the_fetch_returns() {
    let adapter = BlockingModelCatalogSource::new(FakeAsyncCatalog {
        entries: vec![entry("gateway/gpt")],
    });
    let cancel = CancelToken::new();
    cancel.cancel();
    let failure = adapter
        .fetch(&request(), &cancel)
        .expect_err("a cancelled fetch reports failure, not a stale catalog");
    assert_eq!(failure.category, FailureCategory::Cancellation);
}

struct GatedCatalog {
    entered: mpsc::Sender<()>,
    dropped: mpsc::Sender<()>,
    released: Arc<DeadlineState>,
}

struct FetchDrop(mpsc::Sender<()>);

impl Drop for FetchDrop {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

#[async_trait]
impl CatalogSource for GatedCatalog {
    async fn fetch(&self, _request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        let _held = FetchDrop(self.dropped.clone());
        futures_util::future::poll_fn(|context| {
            self.released.waker.register(context.waker());
            if self.released.expired.load(Ordering::Acquire) {
                Poll::Ready(())
            } else {
                let _ = self.entered.send(());
                Poll::Pending
            }
        })
        .await;
        Ok(vec![entry("gateway/released")])
    }
}

fn runtime_cancellation_drops_pending_fetch(shutdown: bool) {
    let (entered, entry_observed) = mpsc::channel();
    let (dropped, drop_observed) = mpsc::channel();
    let released = Arc::new(DeadlineState::default());
    let adapter = BlockingModelCatalogSource::new(GatedCatalog {
        entered,
        dropped,
        released: Arc::clone(&released),
    });
    let (act, actions) = mpsc::channel();
    let (done, completed) = mpsc::channel();
    let owner = std::thread::spawn(move || {
        let mut runtime = trogonai_harness_agent::model_cache_runtime::ModelCacheRuntime::new(
            "/models",
            Arc::new(trogonai_harness_host::memory::FixedClock::new()),
        );
        runtime.start_warmup(Arc::new(adapter), CatalogAccess::HostManaged);
        if actions.recv().is_ok() {
            if shutdown {
                drop(runtime);
            } else {
                runtime.reset();
            }
            let _ = done.send(());
        }
    });
    let entered_pending = entry_observed.recv_timeout(Duration::from_secs(5));
    let _ = act.send(());
    let returned_while_held = completed.recv_timeout(Duration::from_secs(2));
    let dropped_while_held = drop_observed.try_recv();
    // Always release and join before asserting, including on the unfixed adapter.
    released.expired.store(true, Ordering::Release);
    released.waker.wake();
    owner.join().expect("runtime owner joins");
    assert!(entered_pending.is_ok(), "fixture must poll the actual fetch pending");
    assert!(
        returned_while_held.is_ok(),
        "runtime cancellation must return before source release"
    );
    assert!(dropped_while_held.is_ok(), "held fetch must drop before source release");
}

#[test]
fn runtime_reset_drops_the_production_adapters_pending_fetch() {
    runtime_cancellation_drops_pending_fetch(false);
}

#[test]
fn runtime_shutdown_drops_the_production_adapters_pending_fetch() {
    runtime_cancellation_drops_pending_fetch(true);
}

struct HungCatalog;

#[async_trait]
impl CatalogSource for HungCatalog {
    async fn fetch(&self, _request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        std::future::pending().await
    }
}

#[test]
fn blocking_adapter_gives_up_on_a_fetch_that_outlives_its_deadline() {
    let adapter = BlockingModelCatalogSource::new(HungCatalog).with_deadline(std::time::Duration::from_millis(50));
    let started = std::time::Instant::now();

    let failure = adapter
        .fetch(&request(), &CancelToken::new())
        .expect_err("a hung endpoint cannot hold the load forever");

    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(failure.category, FailureCategory::Transport);
    assert!(failure.retryable);
}

#[test]
fn blocking_adapter_allows_a_catalog_thirty_seconds_by_default() {
    assert_eq!(CATALOG_DEADLINE, std::time::Duration::from_secs(30));
}

#[derive(Debug, Default)]
struct CountingPool {
    warm_calls: AtomicUsize,
}

impl GatewayHttpPool for CountingPool {
    fn warm_async(self: Arc<Self>, _url: &str) {
        self.warm_calls.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn ensure_and_warm_installs_the_pool_for_every_provider() {
    let pool = Arc::new(CountingPool::default());
    let mut runtime = ProviderRuntime::new();
    runtime.adopt_owned(ProviderId::Codex, "codex-model");
    ensure_and_warm_for_selection(
        &mut runtime,
        Arc::clone(&pool) as Arc<dyn GatewayHttpPool>,
        &MapEnvironment::new(),
        "https://ai-gateway.vercel.sh/v1/ai/chat",
        None,
    );
    assert!(runtime.gateway_http_pool().is_some());
    assert_eq!(pool.warm_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn ensure_and_warm_warms_only_for_gateway_routes() {
    let pool = Arc::new(CountingPool::default());
    let mut runtime = ProviderRuntime::new();
    runtime.adopt_owned(ProviderId::Gateway, "gateway/model");
    ensure_and_warm_for_selection(
        &mut runtime,
        Arc::clone(&pool) as Arc<dyn GatewayHttpPool>,
        &MapEnvironment::new(),
        "https://ai-gateway.vercel.sh/v1/ai/chat",
        None,
    );
    assert_eq!(pool.warm_calls.load(Ordering::SeqCst), 1);
}
