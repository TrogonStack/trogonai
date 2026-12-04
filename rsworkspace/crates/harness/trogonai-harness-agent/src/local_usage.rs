//! The runtime's own record of what a sign-in spends when its provider reports no
//! usage: each model answer a turn or a subagent child receives is added to
//! it, so `/usage` has something to show.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::{ModelId, ProviderId};
use trogonai_harness_usage::local::{Completion, Ledger, LocalSignIn};

use crate::runtime_deps::{ReportedUsage, UsageTally};

/// Adds the answers one model gives to its sign-in's local record.
pub struct LocalUsage {
    ledger: Arc<dyn Ledger>,
    sign_in: LocalSignIn,
    model: ModelId,
    tracer: Arc<Tracer>,
    cancel: CancelToken,
}

impl LocalUsage {
    /// What records `model`'s answers for `source` on `provider`, or `None`
    /// when there is no ledger, no sign-in, the provider reports usage of its
    /// own, or the model has no usable id.
    #[must_use]
    pub fn of(
        ledger: Option<&Arc<dyn Ledger>>,
        source: Option<CredentialSource>,
        provider: ProviderId,
        model: &str,
        tracer: &Arc<Tracer>,
        cancel: &CancelToken,
    ) -> Option<Self> {
        Some(Self {
            ledger: Arc::clone(ledger?),
            sign_in: LocalSignIn::of(source?, provider)?,
            model: ModelId::new(model).ok()?,
            tracer: Arc::clone(tracer),
            cancel: cancel.clone(),
        })
    }

    /// Adds one answer; a failure is traced and otherwise ignored, because
    /// the turn it belongs to has already succeeded.
    pub async fn record(&self, usage: ReportedUsage, reasoning: Option<u64>) {
        self.record_charged(usage, reasoning, None).await;
    }

    /// Adds one answer the provider reported in full, with what it charged
    /// when it said.
    pub async fn record_provider(&self, usage: trogonai_harness_types::ProviderUsage) {
        self.record_charged(
            ReportedUsage {
                input: usage.input_tokens,
                output: usage.output_tokens,
            },
            usage.reasoning_tokens,
            usage.charged_micros,
        )
        .await;
    }

    async fn record_charged(&self, usage: ReportedUsage, reasoning: Option<u64>, charged_micros: Option<u64>) {
        let Some(completion) = Completion::new(self.model.clone(), usage.input, usage.output, reasoning)
            .map(|completion| completion.charged(charged_micros))
        else {
            return;
        };
        if let Err(failure) = self.ledger.record(&self.sign_in, &completion, &self.cancel).await {
            self.tracer.event(
                "usage_local",
                "record_failed",
                TraceContext::new(),
                Some(&format!("reason={:?}", failure.reason())),
            );
        }
    }
}

#[async_trait(?Send)]
impl UsageTally for LocalUsage {
    async fn report_provider_usage(&self, usage: trogonai_harness_types::ProviderUsage) {
        self.record_provider(usage).await;
    }

    async fn report_usage(&self, usage: ReportedUsage) {
        self.record(usage, None).await;
    }

    async fn report_reasoning_usage(&self, usage: ReportedUsage, reasoning: Option<u64>) {
        self.record(usage, reasoning).await;
    }
}

#[cfg(test)]
mod tests;
