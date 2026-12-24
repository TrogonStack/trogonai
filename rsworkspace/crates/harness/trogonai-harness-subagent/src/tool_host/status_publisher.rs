//! Subagent status publishing while managed work runs.

use trogonai_harness_types::SubagentStatus;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::time::UnixMillis;

use crate::live_metrics::Snapshot;
use crate::tool_host::managed::ManagedExecutionResult;
use crate::tool_host::options::Defaults;

mod constants;

use constants::STATUS_MIN_PUBLISH_INTERVAL_MS;

/// Where a running managed child publishes live status updates.
///
/// Not `Send`: a sink is built, published through and dropped inside one
/// subagent call on the dispatch thread that owns the turn.
pub trait ProgressSink {
    /// Publishes one status sample.
    fn publish(&self, status: &SubagentStatus);
}

/// Tracks child facts and throttles live status publishes.
pub struct StatusPublisher {
    sink: Option<Box<dyn ProgressSink>>,
    model: String,
    effort: ReasoningEffort,
    context_window: Option<u32>,
    last_publish_ms: Option<i64>,
    last_metrics: Option<Snapshot>,
}

impl StatusPublisher {
    /// Starts publishing with fallback defaults when session preferences are unavailable.
    #[must_use]
    pub fn with_fallback(fallback: &Defaults) -> Self {
        Self {
            sink: None,
            model: fallback.model.as_str().to_owned(),
            effort: fallback.effort.clone(),
            context_window: None,
            last_publish_ms: None,
            last_metrics: None,
        }
    }

    /// Attaches a sink and child facts resolved for one run.
    #[must_use]
    pub fn with_sink(
        mut self,
        sink: Box<dyn ProgressSink>,
        model: String,
        effort: ReasoningEffort,
        context_window: Option<u32>,
    ) -> Self {
        self.sink = Some(sink);
        self.model = model;
        self.effort = effort;
        self.context_window = context_window;
        self
    }

    /// Whether anything will be published.
    #[must_use]
    pub const fn has_sink(&self) -> bool {
        self.sink.is_some()
    }

    /// Builds the status for the current metrics sample.
    #[must_use]
    pub fn current(&self, metrics: Snapshot) -> SubagentStatus {
        SubagentStatus {
            session_title: None,
            model: self.model.clone(),
            effort: self.effort.clone(),
            input_tokens: metrics.input_tokens,
            context_window: self.context_window,
        }
    }

    /// Publishes when metrics changed and the throttle window elapsed.
    pub fn tick(&mut self, metrics: Snapshot, now_ms: UnixMillis) {
        let changed = self.last_metrics.is_none_or(|last| last != metrics);
        if !should_publish(self.last_publish_ms, now_ms.as_millis(), changed) {
            return;
        }
        if let Some(sink) = self.sink.as_ref() {
            sink.publish(&self.current(metrics));
        }
        self.last_publish_ms = Some(now_ms.as_millis());
        self.last_metrics = Some(metrics);
    }
}

/// Attaches a terminal status snapshot to a managed execution result.
pub fn attach_status_presentation(result: &mut ManagedExecutionResult, status: SubagentStatus) {
    result.final_status = Some(status);
}

fn should_publish(last_publish_ms: Option<i64>, now_ms: i64, changed: bool) -> bool {
    let Some(last) = last_publish_ms else {
        return true;
    };
    if now_ms < last {
        return false;
    }
    changed && now_ms - last >= STATUS_MIN_PUBLISH_INTERVAL_MS
}

#[cfg(test)]
mod tests;
