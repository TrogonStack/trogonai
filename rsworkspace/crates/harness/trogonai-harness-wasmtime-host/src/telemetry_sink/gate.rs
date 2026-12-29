//! Host-side admission, deduplication, bounded export, and panic isolation for
//! guest telemetry records.

use std::collections::{HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use trogonai_harness_telemetry::{
    ContextRuleAction, ContextRuleLoadReason, ContextRuleOmission, TelemetryRecord, TelemetrySink,
};

/// Maximum records admitted per sink within one export window, aligned with
/// `otlp_export::BUFFERED_RECORDS`.
pub(super) const DEFAULT_WINDOW_LIMIT: usize = 4096;

/// Export window duration, aligned with `otlp_export::SEND_INTERVAL`.
pub(super) const DEFAULT_WINDOW: Duration = Duration::from_secs(10);

/// Maximum distinct record identities retained for duplicate suppression.
pub(super) const DEFAULT_DEDUPE_CAPACITY: usize = 4096;

/// Upper bound on live sinks tracked concurrently in the host registry.
const MAX_TRACKED_SINKS: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ContextRuleActionKey {
    Loaded,
    Truncated,
    Omitted(ContextRuleOmission),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum DedupeKey {
    TurnStarted([u8; 16], [u8; 8]),
    TurnFinished([u8; 16], [u8; 8]),
    ModelCallSpan([u8; 16], [u8; 8]),
    ModelCallResponse {
        trace_id: [u8; 16],
        provider: Option<String>,
        response_id: String,
    },
    ToolCall([u8; 16], [u8; 8]),
    NetworkCall([u8; 16], [u8; 8]),
    ContextRule {
        trace_id: [u8; 16],
        span_id: [u8; 8],
        path: String,
        load_reason: u8,
        action: ContextRuleActionKey,
    },
}

fn dedupe_keys(record: &TelemetryRecord) -> (DedupeKey, Option<DedupeKey>) {
    match record {
        TelemetryRecord::TurnStarted(started) => (
            DedupeKey::TurnStarted(
                started.span.context.trace_id.to_bytes(),
                started.span.context.span_id.to_bytes(),
            ),
            None,
        ),
        TelemetryRecord::TurnFinished(finished) => (
            DedupeKey::TurnFinished(
                finished.span.context.trace_id.to_bytes(),
                finished.span.context.span_id.to_bytes(),
            ),
            None,
        ),
        TelemetryRecord::ModelCall(call) => {
            let trace_id = call.span.context.trace_id.to_bytes();
            let span_id = call.span.context.span_id.to_bytes();
            let response = call
                .response_id
                .as_ref()
                .map(|response_id| DedupeKey::ModelCallResponse {
                    trace_id,
                    provider: call.provider.clone(),
                    response_id: response_id.clone(),
                });
            (DedupeKey::ModelCallSpan(trace_id, span_id), response)
        }
        TelemetryRecord::ToolCall(call) => (
            DedupeKey::ToolCall(
                call.span.context.trace_id.to_bytes(),
                call.span.context.span_id.to_bytes(),
            ),
            None,
        ),
        TelemetryRecord::NetworkCall(call) => (
            DedupeKey::NetworkCall(
                call.span.context.trace_id.to_bytes(),
                call.span.context.span_id.to_bytes(),
            ),
            None,
        ),
        TelemetryRecord::ContextRule(rule) => (
            DedupeKey::ContextRule {
                trace_id: rule.within.trace_id.to_bytes(),
                span_id: rule.within.span_id.to_bytes(),
                path: rule.path.clone(),
                load_reason: match rule.load_reason {
                    ContextRuleLoadReason::TurnStart => 0,
                    ContextRuleLoadReason::ToolTarget => 1,
                },
                action: match rule.action {
                    ContextRuleAction::Loaded { .. } => ContextRuleActionKey::Loaded,
                    ContextRuleAction::Truncated { .. } => ContextRuleActionKey::Truncated,
                    ContextRuleAction::Omitted(reason) => ContextRuleActionKey::Omitted(reason),
                },
            },
            None,
        ),
    }
}

/// Per-sink gate enforcing bounded export, duplicate suppression, and failure
/// tripping.
pub(super) struct SinkGate {
    window_limit: usize,
    window: Duration,
    window_start: Instant,
    accepted_in_window: usize,
    dedupe_capacity: usize,
    seen_set: HashSet<DedupeKey>,
    seen_order: VecDeque<DedupeKey>,
    failed: bool,
}

impl SinkGate {
    pub(super) fn new(window_limit: usize, window: Duration, dedupe_capacity: usize, now: Instant) -> Self {
        Self {
            window_limit,
            window,
            window_start: now,
            accepted_in_window: 0,
            dedupe_capacity,
            seen_set: HashSet::new(),
            seen_order: VecDeque::new(),
            failed: false,
        }
    }

    pub(super) fn default_at(now: Instant) -> Self {
        Self::new(DEFAULT_WINDOW_LIMIT, DEFAULT_WINDOW, DEFAULT_DEDUPE_CAPACITY, now)
    }

    pub(super) const fn is_enabled(&self) -> bool {
        !self.failed
    }

    pub(super) const fn mark_failed(&mut self) {
        self.failed = true;
    }

    pub(super) fn admit(&mut self, record: &TelemetryRecord, now: Instant) -> bool {
        if self.failed || self.window_limit == 0 {
            return false;
        }
        if now.saturating_duration_since(self.window_start) >= self.window {
            self.window_start = now;
            self.accepted_in_window = 0;
        }
        let (primary, secondary) = dedupe_keys(record);
        if self.seen_set.contains(&primary) || secondary.as_ref().is_some_and(|key| self.seen_set.contains(key)) {
            return false;
        }
        if self.accepted_in_window >= self.window_limit {
            return false;
        }
        self.remember(primary);
        if let Some(secondary) = secondary {
            self.remember(secondary);
        }
        self.accepted_in_window += 1;
        true
    }

    fn remember(&mut self, key: DedupeKey) {
        if self.dedupe_capacity == 0 {
            return;
        }
        if self.seen_set.contains(&key) {
            return;
        }
        if self.seen_order.len() >= self.dedupe_capacity
            && let Some(oldest) = self.seen_order.pop_front()
        {
            self.seen_set.remove(&oldest);
        }
        self.seen_order.push_back(key.clone());
        self.seen_set.insert(key);
    }
}

pub(super) struct SinkRegistry {
    max_tracked_sinks: usize,
    entries: Vec<(Weak<dyn TelemetrySink>, SinkGate)>,
}

impl Default for SinkRegistry {
    fn default() -> Self {
        Self::with_capacity(MAX_TRACKED_SINKS)
    }
}

impl SinkRegistry {
    pub(super) const fn with_capacity(max_tracked_sinks: usize) -> Self {
        Self {
            max_tracked_sinks,
            entries: Vec::new(),
        }
    }

    fn prune(&mut self) {
        self.entries.retain(|(weak, _)| weak.strong_count() > 0);
    }

    fn find_mut(&mut self, sink: &Arc<dyn TelemetrySink>) -> Option<&mut SinkGate> {
        let needle = Arc::downgrade(sink);
        self.entries
            .iter_mut()
            .find(|(weak, _)| Weak::ptr_eq(weak, &needle))
            .map(|(_, gate)| gate)
    }

    pub(super) fn is_enabled(&mut self, sink: &Arc<dyn TelemetrySink>) -> bool {
        self.prune();
        match self.find_mut(sink) {
            Some(gate) => gate.is_enabled(),
            None => self.entries.len() < self.max_tracked_sinks,
        }
    }

    pub(super) fn admit(&mut self, sink: &Arc<dyn TelemetrySink>, record: &TelemetryRecord, now: Instant) -> bool {
        self.prune();
        if let Some(gate) = self.find_mut(sink) {
            return gate.admit(record, now);
        }
        if self.entries.len() >= self.max_tracked_sinks {
            return false;
        }
        let mut gate = SinkGate::default_at(now);
        let admitted = gate.admit(record, now);
        self.entries.push((Arc::downgrade(sink), gate));
        admitted
    }

    pub(super) fn mark_failed(&mut self, sink: &Arc<dyn TelemetrySink>) {
        self.prune();
        if let Some(gate) = self.find_mut(sink) {
            gate.mark_failed();
            return;
        }
        if self.entries.len() < self.max_tracked_sinks {
            let mut gate = SinkGate::default_at(Instant::now());
            gate.mark_failed();
            self.entries.push((Arc::downgrade(sink), gate));
        }
    }
}

static REGISTRY: LazyLock<Mutex<SinkRegistry>> = LazyLock::new(|| Mutex::new(SinkRegistry::default()));

/// Returns whether `sink` is still accepting records.
pub(super) fn sink_enabled(sink: &Arc<dyn TelemetrySink>) -> bool {
    REGISTRY.lock().unwrap_or_else(PoisonError::into_inner).is_enabled(sink)
}

/// Admits `record` through `sink`'s gate and isolates the guest from sink panics.
pub(super) fn submit(sink: &Arc<dyn TelemetrySink>, record: TelemetryRecord) {
    let admitted = REGISTRY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .admit(sink, &record, Instant::now());
    if !admitted {
        return;
    }
    if catch_unwind(AssertUnwindSafe(|| sink.record(record))).is_err() {
        REGISTRY
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .mark_failed(sink);
    }
}
