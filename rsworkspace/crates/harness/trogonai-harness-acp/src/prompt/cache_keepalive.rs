//! Keeps an idle session's prompt cache warm between turns.
//!
//! An Anthropic prompt cache entry lives five minutes from the start of the
//! last request that wrote or read it, and a read refreshes it. When the user
//! is away longer, the next turn pays to write the whole conversation again,
//! at 1.25 times the input price. A read costs a small fraction of that (0.05
//! times on Claude Opus 5.5), so re-sending the last request shortly before
//! the entry expires is cheaper than letting it lapse, for up to an hour of
//! idle time.
//!
//! The re-sent request is the turn's last one with its final reply appended,
//! which is the prefix the next turn starts with. It asks for one output
//! token, since the API refuses `max_tokens: 0` on a streamed request, and
//! the reply is dropped.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use futures_util::StreamExt;
use trogonai_harness_config::configured_provider::Protocol;
use trogonai_harness_contracts::provider::{ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_gateway::CacheTtl;
use trogonai_harness_host::Clock;
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_host::trace_log;
use trogonai_harness_types::{ProviderId, ProviderUsage};

use crate::active_session::ActiveSessionState;
use crate::prompt_seam::PromptHandles;
use crate::server::ServerHost;

/// When the re-sends happen.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Schedule {
    /// How long a cache entry lives after the request that last read it started.
    pub lifetime: Duration,
    /// How long before the entry expires a re-send starts, so it arrives in time.
    pub lead: Duration,
    /// How long after the turn ended re-sends stop.
    pub max_idle: Duration,
    /// How long one re-send may take.
    pub deadline: Duration,
}

impl Schedule {
    /// The five-minute cache, kept for up to an hour.
    pub(crate) const FIVE_MINUTE_CACHE: Self = Self {
        lifetime: Duration::from_secs(5 * 60),
        lead: Duration::from_secs(30),
        max_idle: Duration::from_secs(60 * 60),
        deadline: Duration::from_secs(25),
    };
}

/// The keep-alive a session runs between turns, if any.
#[derive(Clone, Default)]
pub struct CacheKeepAlive {
    /// Dropping the sender stops the worker.
    stop: Rc<RefCell<Option<mpsc::SyncSender<()>>>>,
    /// What the re-sends cost, until the session records it.
    usage: Arc<Mutex<Vec<ProviderUsage>>>,
}

impl std::fmt::Debug for CacheKeepAlive {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CacheKeepAlive")
            .field("running", &self.stop.borrow().is_some())
            .finish()
    }
}

impl CacheKeepAlive {
    /// Starts keeping the cache warm for `request`, sent at `sent_at` on
    /// `clock`, replacing any earlier keep-alive. Does nothing when no thread
    /// can be started, as under `wasm32`.
    pub(crate) fn start(
        &self,
        provider: Arc<dyn StreamProvider>,
        request: ProviderRequest,
        sent_at: Duration,
        schedule: Schedule,
        clock: Arc<dyn Clock>,
    ) {
        self.stop();
        // The idle limit counts from the turn's end, not from whenever the OS
        // first runs the worker thread, which a loaded host can delay past a
        // whole re-send.
        let idle_until = clock.elapsed() + schedule.max_idle;
        // Only dropping the sender is ever signaled, so nothing queues.
        let (sender, receiver) = mpsc::sync_channel(1);
        let usage = Arc::clone(&self.usage);
        let started = thread::Builder::new()
            .name("trogonai-acp-cache-keepalive".to_owned())
            .spawn(move || {
                keep_warm(
                    provider.as_ref(),
                    clock.as_ref(),
                    request,
                    sent_at,
                    idle_until,
                    schedule,
                    &receiver,
                    &usage,
                )
            });
        if started.is_ok() {
            *self.stop.borrow_mut() = Some(sender);
        }
    }

    /// Stops the keep-alive. A re-send already on its way finishes, and its
    /// cost is taken by a later [`Self::take_usage`].
    pub(crate) fn stop(&self) {
        self.stop.borrow_mut().take();
    }

    /// Whether a keep-alive was started and not stopped since.
    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.stop.borrow().is_some()
    }

    /// What the re-sends finished so far cost, each once.
    pub(crate) fn take_usage(&self) -> Vec<ProviderUsage> {
        std::mem::take(&mut *lock_usage(&self.usage))
    }
}

/// Starts keeping the session's cache warm after a turn that ended, when the
/// `prompt_cache_keepalive` setting asks for it and the session's provider
/// speaks the Anthropic protocol with the five-minute cache.
pub(crate) fn maybe_start<Transport: HttpTransport + Clone + 'static>(handles: &PromptHandles<Transport>) {
    if !handles.connection.borrow().prompt_cache_keepalive {
        return;
    }
    let session = &handles.session;
    let provider = session.settings().provider;
    if !keeps_a_five_minute_cache(&handles.connection.borrow().configured_providers, provider) {
        return;
    }
    let Some(sent_at) = session.last_turn_request.sent_at() else {
        return;
    };
    let mut last_turn = Vec::new();
    if let Some(turn) = session.runtime.borrow().shared_history().last() {
        trogonai_harness_session::history_messages::append_history_messages(&mut last_turn, std::slice::from_ref(turn));
    }
    let Some(request) = session.last_turn_request.prefix_for(&last_turn) else {
        return;
    };
    if !request.options.provider.prompt_caching {
        return;
    }
    let provider = trogonai_harness_agent::journaled_provider::JournaledProvider::new(
        crate::server::stream_provider_for(
            &handles.cfg,
            provider,
            &handles.connection.borrow(),
            &handles.host,
            session.cancel_token.clone(),
            Some(&session.session_id),
        ),
        Arc::clone(&session.diagnostics) as Arc<dyn trogonai_harness_agent::gateway_step::NetworkJournal>,
        Arc::clone(&handles.host.clock),
        trogonai_harness_gateway::ModelPurpose::Auxiliary,
    );
    session.cache_keepalive.start(
        Arc::new(provider),
        request,
        sent_at,
        Schedule::FIVE_MINUTE_CACHE,
        Arc::clone(&handles.host.clock),
    );
}

/// Whether `provider` is a configured Anthropic provider on the five-minute
/// cache. The hour-long cache outlasts the idle limit, and other protocols
/// cache on their own terms.
fn keeps_a_five_minute_cache(
    registry: &trogonai_harness_config::configured_provider::Registry,
    provider: ProviderId,
) -> bool {
    matches!(provider, ProviderId::Configured(_))
        && matches!(
            registry.get(provider.label()).map(|definition| &definition.protocol),
            Some(Protocol::AnthropicMessages {
                cache_ttl: CacheTtl::FiveMinutes,
                ..
            })
        )
}

/// Stops the session's keep-alive and records what its re-sends cost.
pub(crate) async fn settle(session: &ActiveSessionState, host: &ServerHost) {
    session.cache_keepalive.stop();
    let replies = session.cache_keepalive.take_usage();
    if let Err(error) = session.persist_provider_usage(host, replies).await {
        trace_log!(
            host.tracer,
            "acp",
            "prompt cache keep-alive usage not recorded: {error}"
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn keep_warm(
    provider: &dyn StreamProvider,
    clock: &dyn Clock,
    mut request: ProviderRequest,
    mut warmed_at: Duration,
    idle_until: Duration,
    schedule: Schedule,
    stop: &mpsc::Receiver<()>,
    usage: &Mutex<Vec<ProviderUsage>>,
) {
    request.options.max_output_tokens = Some(1);
    request.options.deadline = Some(schedule.deadline);
    loop {
        let due = warmed_at + schedule.lifetime.saturating_sub(schedule.lead);
        if due >= idle_until {
            return;
        }
        let wait = due.saturating_sub(clock.elapsed());
        if !matches!(stop.recv_timeout(wait), Err(RecvTimeoutError::Timeout)) {
            return;
        }
        let started = clock.elapsed();
        let Some(spent) = futures_executor::block_on(resend(provider, request.clone())) else {
            return;
        };
        let read = spent.cache_read_tokens.is_some_and(|tokens| tokens > 0);
        lock_usage(usage).push(spent);
        // A miss wrote the entry again at full price. Its prefix no longer
        // matches, or it expired anyway, and later re-sends would keep paying.
        if !read {
            return;
        }
        warmed_at = started;
    }
}

/// Sends `request` and returns what it cost, or `None` when it failed.
async fn resend(provider: &dyn StreamProvider, request: ProviderRequest) -> Option<ProviderUsage> {
    let mut stream = provider.stream(request).await.ok()?;
    let mut spent = None;
    while let Some(event) = stream.next().await {
        if let StreamEvent::Finished(completion) = event.ok()? {
            spent = Some(completion.usage);
        }
    }
    spent
}

/// Takes the costs of finished re-sends.
#[expect(
    clippy::expect_used,
    reason = "a poisoned lock means another thread already panicked mid-update"
)]
fn lock_usage(usage: &Mutex<Vec<ProviderUsage>>) -> MutexGuard<'_, Vec<ProviderUsage>> {
    usage.lock().expect("keep-alive usage lock")
}

#[cfg(test)]
mod tests;
