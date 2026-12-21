//! Gateway HTTP pool installation for CLI entry and ask startup.

mod constants;

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::future::{Either, select};
use futures_util::task::AtomicWaker;

use crate::http_capture::ObservedHttpTransport as NativeHttpTransport;
use constants::{CATALOG_DEADLINE, RELEASE_CHANNEL_CAPACITY};
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_agent::model_cache_runtime::ModelCatalogSource;
use trogonai_harness_gateway::provider::GatewayProvider;
use trogonai_harness_gateway::{
    CatalogEntry, CatalogFailureError, CatalogRequest, CatalogSource, FailureCategory, resolve_chat_url_for_warmup,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::GatewayHttpPool;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host_native::HttpPool;
use trogonai_harness_interaction::app_provider_runtime::Runtime as ProviderRuntime;
use trogonai_harness_types::ProviderId;

/// Keeps a process-long gateway pool alive alongside its provider.
pub struct GatewayPoolHandle {
    pool: Arc<HttpPool>,
    provider: GatewayProvider<NativeHttpTransport>,
}

impl GatewayPoolHandle {
    /// Installs a pooled transport. Warmup runs only when `warm` is true and
    /// `TROGONAI_AGENT_BENCH` is unset.
    #[must_use]
    pub fn install(
        environment: &dyn Environment,
        chat_url: &str,
        credential: ResolvedCredential,
        chat_url_override: Option<&str>,
        warm: bool,
    ) -> Self {
        let pool = Arc::new(HttpPool::new());
        if warm {
            warm_gateway_pool(
                environment,
                Arc::clone(&pool) as Arc<dyn GatewayHttpPool>,
                chat_url,
                chat_url_override,
            );
        }
        let transport = NativeHttpTransport::with_pool(Arc::clone(&pool));
        let provider =
            GatewayProvider::new(transport, credential).at(trogonai_harness_gateway::GatewayEndpoint::resolve(
                environment.var(trogonai_harness_gateway::BASE_URL_ENV).as_deref(),
            ));
        Self { pool, provider }
    }

    /// The gateway provider whose transport shares this pool.
    #[must_use]
    pub fn provider(&self) -> &GatewayProvider<NativeHttpTransport> {
        &self.provider
    }

    /// A shared handle to the connection pool the provider sends through.
    #[must_use]
    pub fn pool(&self) -> Arc<HttpPool> {
        Arc::clone(&self.pool)
    }
}

/// Bridges an async gateway [`CatalogSource`] onto the synchronous
/// [`ModelCatalogSource`] seam the model-cache warmup thread runs on.
///
/// The gateway catalog has no cancellation argument of its own, so the adapter races the entire fetch against cancellation and reports it as [`FailureCategory::Cancellation`] instead of the fetched catalog, matching the cancellation guarantee documented on [`ModelCatalogSource`].
pub struct BlockingModelCatalogSource<T> {
    source: T,
    deadline: Duration,
}

impl<T> BlockingModelCatalogSource<T> {
    /// Wraps `source` with the default catalog fetch deadline.
    pub const fn new(source: T) -> Self {
        Self {
            source,
            deadline: CATALOG_DEADLINE,
        }
    }

    #[cfg(test)]
    const fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }
}

/// Resolves once its duration has passed; dropping it releases the timer thread.
struct Deadline {
    state: Arc<DeadlineState>,
    _release: mpsc::SyncSender<()>,
}

#[derive(Default)]
struct DeadlineState {
    expired: AtomicBool,
    waker: AtomicWaker,
}

impl Deadline {
    fn after(duration: Duration) -> Self {
        let state = Arc::new(DeadlineState::default());
        let (release, released) = mpsc::sync_channel::<()>(RELEASE_CHANNEL_CAPACITY);
        let timer = Arc::clone(&state);
        let spawned = std::thread::Builder::new()
            .name("trogonai-catalog-deadline".to_owned())
            .spawn(move || {
                if released.recv_timeout(duration) == Err(mpsc::RecvTimeoutError::Timeout) {
                    timer.expired.store(true, Ordering::Release);
                    timer.waker.wake();
                }
            });
        if spawned.is_err() {
            state.expired.store(true, Ordering::Release);
        }
        Self {
            state,
            _release: release,
        }
    }
}

impl Future for Deadline {
    type Output = ();

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        self.state.waker.register(context.waker());
        if self.state.expired.load(Ordering::Acquire) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

impl<T: CatalogSource> ModelCatalogSource for BlockingModelCatalogSource<T> {
    fn fetch(
        &self,
        request: &CatalogRequest<'_>,
        cancel: &CancelToken,
    ) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        let result = futures_executor::block_on(async {
            let fetch = std::pin::pin!(self.source.fetch(request));
            let bounded_fetch = std::pin::pin!(select(fetch, Deadline::after(self.deadline)));
            let cancelled = std::pin::pin!(cancel.cancelled());
            match select(bounded_fetch, cancelled).await {
                Either::Right(((), _)) => Err(CatalogFailureError::new(FailureCategory::Cancellation)),
                Either::Left((outcome, _)) => match outcome {
                    Either::Left((result, _)) => result,
                    Either::Right(((), _)) => Err(CatalogFailureError {
                        category: FailureCategory::Transport,
                        http_status: None,
                        retryable: true,
                    }),
                },
            }
        });
        if cancel.is_cancelled() {
            return Err(CatalogFailureError::new(FailureCategory::Cancellation));
        }
        result
    }

    fn refresh_interval(&self) -> Option<std::time::Duration> {
        self.source.refresh_interval()
    }
}

/// Ensures the application owns a gateway pool, then warms it only for gateway routes.
pub fn ensure_and_warm_for_selection(
    provider_selection: &mut ProviderRuntime,
    pool: Arc<dyn GatewayHttpPool>,
    environment: &dyn Environment,
    chat_url: &str,
    chat_url_override: Option<&str>,
) {
    provider_selection.ensure_gateway_http_pool(|| Some(Arc::clone(&pool)));
    if provider_selection.selection().provider == ProviderId::Gateway {
        warm_gateway_pool(environment, pool, chat_url, chat_url_override);
    }
}

fn warm_gateway_pool(
    environment: &dyn Environment,
    pool: Arc<dyn GatewayHttpPool>,
    chat_url: &str,
    chat_url_override: Option<&str>,
) {
    if environment.var("TROGONAI_AGENT_BENCH").is_none() {
        let warm_url = resolve_chat_url_for_warmup(chat_url, chat_url_override);
        pool.warm_async(warm_url.as_str());
    }
}

#[cfg(test)]
mod tests;
