//! A provider that writes every request it serves into a session's call journal.
//!
//! The agent loop journals its own attempts, numbered within their step. Side
//! calls such as a permission review or a session title go straight to a
//! provider instead, so without this they never reach `/trace` and a count of a
//! session's model calls quietly leaves them out. Wrapping the provider those
//! callers are handed records each `stream` as one model call with its purpose,
//! once, when it settles, fails, or is dropped unfinished.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures_util::Stream;
use trogonai_harness_contracts::provider::{
    EventStream, HostProviderBinding, ProviderError, ProviderRequest, StreamEvent, StreamProvider,
};
use trogonai_harness_gateway::{CallOrigin, ModelPurpose};
use trogonai_harness_host::Clock;
use trogonai_harness_types::ModelId;
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::service_tier::PremiumLatencyCapability;

use crate::gateway_step::{ModelCallFacts, NetworkJournal, model_call_metric};

/// Serves through `inner`, journaling each request as a model call made for `purpose`.
pub struct JournaledProvider {
    inner: Arc<dyn StreamProvider>,
    journal: Arc<dyn NetworkJournal>,
    clock: Arc<dyn Clock>,
    purpose: ModelPurpose,
    origin: CallOrigin,
}

impl JournaledProvider {
    /// Journals every request `inner` serves as a call made for `purpose`.
    #[must_use]
    pub fn new(
        inner: Arc<dyn StreamProvider>,
        journal: Arc<dyn NetworkJournal>,
        clock: Arc<dyn Clock>,
        purpose: ModelPurpose,
    ) -> Self {
        Self {
            inner,
            journal,
            clock,
            purpose,
            origin: CallOrigin::default(),
        }
    }

    /// The same provider, placing its calls at `origin` in the session.
    #[must_use]
    pub const fn within(mut self, origin: CallOrigin) -> Self {
        self.origin = origin;
        self
    }
}

#[async_trait]
impl StreamProvider for JournaledProvider {
    fn host_binding(&self) -> Option<HostProviderBinding> {
        self.inner.host_binding()
    }

    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let mut pending = PendingCall {
            journal: Arc::clone(&self.journal),
            clock: Arc::clone(&self.clock),
            model: request.model.as_str().to_owned(),
            origin: self.origin,
            purpose: self.purpose,
            started_at: self.clock.now(),
            recorded: false,
        };
        match self.inner.stream(request).await {
            Ok(stream) => Ok(Box::pin(JournaledStream { inner: stream, pending })),
            Err(error) => {
                pending.record(Err(&error));
                Err(error)
            }
        }
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.inner.models().await
    }

    async fn premium_latency_capability(
        &self,
        model: &ModelId,
        routing: &trogonai_harness_types::ProviderRouting,
    ) -> Result<PremiumLatencyCapability, ProviderError> {
        self.inner.premium_latency_capability(model, routing).await
    }
}

/// A request that has gone out and is not yet written down.
struct PendingCall {
    journal: Arc<dyn NetworkJournal>,
    clock: Arc<dyn Clock>,
    model: String,
    origin: CallOrigin,
    purpose: ModelPurpose,
    started_at: std::time::SystemTime,
    recorded: bool,
}

impl PendingCall {
    /// Writes the call down the first time it is asked to, and never again.
    fn record(&mut self, ended: Result<&ProviderCompletion, &ProviderError>) {
        if std::mem::replace(&mut self.recorded, true) {
            return;
        }
        self.journal.record(model_call_metric(
            self.clock.as_ref(),
            ModelCallFacts {
                model: &self.model,
                origin: self.origin,
                purpose: self.purpose,
                started_at: self.started_at,
            },
            ended,
        ));
    }
}

impl Drop for PendingCall {
    // A caller that stops reading before the turn finishes has still sent the
    // request; it is a call that was cancelled, not one that never happened.
    fn drop(&mut self) {
        self.record(Err(&ProviderError::Cancelled));
    }
}

/// The provider's events, unchanged, with the call written down when they end.
struct JournaledStream {
    inner: EventStream,
    pending: PendingCall,
}

impl Stream for JournaledStream {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let polled = this.inner.as_mut().poll_next(context);
        if let Poll::Ready(item) = &polled {
            match item {
                Some(Ok(StreamEvent::Finished(completion))) => this.pending.record(Ok(completion)),
                Some(Err(error)) => this.pending.record(Err(error)),
                None => this.pending.record(Err(&ProviderError::Malformed(
                    "stream ended before the turn completed".into(),
                ))),
                Some(Ok(_)) => {}
            }
        }
        polled
    }
}

#[cfg(test)]
mod tests;
