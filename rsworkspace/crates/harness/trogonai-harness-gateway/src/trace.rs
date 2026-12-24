//! The recent network calls a session can show.

use std::num::{NonZeroU32, NonZeroU64};
use std::time::{Duration, SystemTime};

use trogonai_harness_text::Capped;
use trogonai_harness_types::TurnTokens;

use trogonai_harness_types::HttpStatus;

mod constants;
pub use constants::{
    MAX_FAILURE_BYTES, MAX_MODEL_BYTES, MAX_REQUEST_SHAPE_BYTES, MAX_SCHEMA_DIAGNOSTIC_BYTES, MAX_STOP_REASON_BYTES,
    TRACE_CAPACITY, TURN_ROLLUP_CAPACITY,
};

/// What the call was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetworkCallKind {
    /// A request to the model gateway.
    #[default]
    Gateway,
    /// A search issued on the model's behalf.
    WebSearch,
    /// A page fetched for the model to read.
    WebFetchTarget,
}

/// Why a model was asked.
///
/// Lives beside the trace rather than with the agent loop so a recorded call
/// can say what it was for: the loop is only one of several callers, and a
/// count of calls per turn means little until the side calls are told apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum ModelPurpose {
    /// The conversation itself.
    Agent,
    /// Summarising older turns.
    Compaction,
    /// Describing an image for a text-only model.
    Vision,
    /// Naming the session.
    Title,
    /// Reviewing a permission request.
    PermissionReview,
    /// Answering a web search the model asked for.
    WebSearch,
    /// Anything else a host-visible call is made for.
    Auxiliary,
}

impl ModelPurpose {
    /// Every purpose, in the order reports list them.
    pub const ALL: [Self; 7] = [
        Self::Agent,
        Self::Compaction,
        Self::Vision,
        Self::Title,
        Self::PermissionReview,
        Self::WebSearch,
        Self::Auxiliary,
    ];

    /// The stable lowercase name reports and wire extensions use.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Compaction => "compaction",
            Self::Vision => "vision",
            Self::Title => "title",
            Self::PermissionReview => "permission_review",
            Self::WebSearch => "web_search",
            Self::Auxiliary => "auxiliary",
        }
    }
}

/// How many model calls were made for each [`ModelPurpose`], and how many
/// requests they took.
///
/// A call is counted once however many times it was asked; the requests count
/// every ask. The two differ by the retries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelCallCounts {
    calls: [u64; ModelPurpose::ALL.len()],
    requests: u64,
}

impl ModelCallCounts {
    /// Counts `call` if it asked a model: a request always, and a call only
    /// when it was the first ask.
    pub fn record(&mut self, call: &TracedNetworkCall) {
        let Some(purpose) = call.purpose() else {
            return;
        };
        self.requests = self.requests.saturating_add(1);
        if !call.is_retry() {
            let slot = &mut self.calls[purpose as usize];
            *slot = slot.saturating_add(1);
        }
    }

    /// How many calls were made for `purpose`.
    #[must_use]
    pub const fn get(&self, purpose: ModelPurpose) -> u64 {
        self.calls[purpose as usize]
    }

    /// Every request those calls sent, retries included.
    #[must_use]
    pub const fn requests(&self) -> u64 {
        self.requests
    }

    /// Every call counted, whatever it was for.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.calls.iter().fold(0, |total, count| total.saturating_add(*count))
    }
}

/// Where in a session a call happened.
///
/// Every part is optional.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallOrigin {
    /// The turn the call belonged to.
    pub turn: Option<NonZeroU64>,
    /// The step within that turn.
    pub step: Option<NonZeroU64>,
    /// The subagent that made it, when it was not the main loop.
    pub subagent: Option<NonZeroU64>,
}

/// What a gateway said about a request it would not accept.
///
/// The shape is always known, because the runtime derives it from the bytes it sent. The
/// schema complaint often is not: most refusals are not about a field, and the
/// reference spells that absence as an empty string sitting where a complaint
/// would be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayDiagnostics {
    /// The schema complaint, held to [`MAX_SCHEMA_DIAGNOSTIC_BYTES`].
    pub schema: Option<Capped>,
    /// The shape of the request the runtime sent, held to [`MAX_REQUEST_SHAPE_BYTES`].
    pub request_shape: Capped,
}

/// One network call, as a trace remembers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TracedNetworkCall {
    kind: NetworkCallKind,
    started_at: SystemTime,
    duration: Duration,
    status: Option<HttpStatus>,
    response_bytes: u64,
    tokens: TurnTokens,
    web_search_requests: Option<u32>,
    origin: CallOrigin,
    purpose: Option<ModelPurpose>,
    attempt: NonZeroU32,
    model: Capped,
    failure: Option<Capped>,
    stop_reason: Option<Capped>,
    diagnostics: Option<GatewayDiagnostics>,
}

impl TracedNetworkCall {
    /// A call that took this long, starting then.
    #[must_use]
    pub fn new(kind: NetworkCallKind, started_at: SystemTime, duration: Duration) -> Self {
        Self {
            kind,
            started_at,
            duration,
            status: None,
            response_bytes: 0,
            tokens: TurnTokens::default(),
            web_search_requests: None,
            origin: CallOrigin::default(),
            purpose: None,
            attempt: NonZeroU32::MIN,
            model: Capped::empty(),
            failure: None,
            stop_reason: None,
            diagnostics: None,
        }
    }

    /// The same record, with the status the host answered.
    #[must_use]
    pub fn answered(mut self, status: HttpStatus, response_bytes: u64) -> Self {
        self.status = Some(status);
        self.response_bytes = response_bytes;
        self
    }

    /// The same record, naming the model asked for.
    #[must_use]
    pub fn asking(mut self, model: &str) -> Self {
        self.model = Capped::new(model, MAX_MODEL_BYTES);
        self
    }

    /// The same record, with what the provider said it spent.
    #[must_use]
    pub fn spending(mut self, tokens: TurnTokens) -> Self {
        self.tokens = tokens;
        self
    }

    /// The same record, naming why the call failed.
    #[must_use]
    pub fn failing(mut self, failure: &str) -> Self {
        self.failure = Some(Capped::new(failure, MAX_FAILURE_BYTES));
        self
    }

    /// The same record, naming why the model stopped generating.
    #[must_use]
    pub fn stopping(mut self, reason: &str) -> Self {
        self.stop_reason = Some(Capped::new(reason, MAX_STOP_REASON_BYTES));
        self
    }

    /// The same record, noting that the provider searched the web for it.
    ///
    /// Here the count exists only when the flag would have been set, and a call that searched
    /// zero times is `Some(0)`.
    #[must_use]
    pub fn searching(mut self, requests: u32) -> Self {
        self.web_search_requests = Some(requests);
        self
    }

    /// The same record, with what the gateway said about the request.
    #[must_use]
    pub fn diagnosed(mut self, schema: Option<&str>, request_shape: &str) -> Self {
        self.diagnostics = Some(GatewayDiagnostics {
            schema: schema.map(|text| Capped::new(text, MAX_SCHEMA_DIAGNOSTIC_BYTES)),
            request_shape: Capped::new(request_shape, MAX_REQUEST_SHAPE_BYTES),
        });
        self
    }

    /// The same record, placed in the session's work.
    #[must_use]
    pub const fn from(mut self, origin: CallOrigin) -> Self {
        self.origin = origin;
        self
    }

    /// The same record, naming why the model was asked.
    #[must_use]
    pub const fn serving(mut self, purpose: ModelPurpose) -> Self {
        self.purpose = Some(purpose);
        self
    }

    /// Why the model was asked, when this was a model call that said.
    #[must_use]
    pub const fn purpose(&self) -> Option<ModelPurpose> {
        self.purpose
    }

    /// The same record, as the `attempt`th request for one model call.
    #[must_use]
    pub const fn nth_attempt(mut self, attempt: NonZeroU32) -> Self {
        self.attempt = attempt;
        self
    }

    /// Which request for its model call this was, counting from one.
    #[must_use]
    pub const fn attempt(&self) -> u32 {
        self.attempt.get()
    }

    /// Whether this request asked again for a model call already asked for.
    #[must_use]
    pub const fn is_retry(&self) -> bool {
        self.attempt.get() > 1
    }

    /// What the call was for.
    #[must_use]
    pub const fn kind(&self) -> NetworkCallKind {
        self.kind
    }

    /// When it began.
    #[must_use]
    pub const fn started_at(&self) -> SystemTime {
        self.started_at
    }

    /// How long it took.
    #[must_use]
    pub const fn duration(&self) -> Duration {
        self.duration
    }

    /// The status the host answered, when it answered at all.
    #[must_use]
    pub const fn status(&self) -> Option<HttpStatus> {
        self.status
    }

    /// How large the response body was.
    #[must_use]
    pub const fn response_bytes(&self) -> u64 {
        self.response_bytes
    }

    /// What the provider said it spent.
    #[must_use]
    pub const fn tokens(&self) -> TurnTokens {
        self.tokens
    }

    /// How many searches the provider ran, when it ran any.
    #[must_use]
    pub const fn web_search_requests(&self) -> Option<u32> {
        self.web_search_requests
    }

    /// Where in the session the call happened.
    #[must_use]
    pub const fn origin(&self) -> CallOrigin {
        self.origin
    }

    /// The model asked for.
    #[must_use]
    pub const fn model(&self) -> &Capped {
        &self.model
    }

    /// Why the call failed, when it failed.
    #[must_use]
    pub const fn failure(&self) -> Option<&Capped> {
        self.failure.as_ref()
    }

    /// Why the model stopped generating, when it said.
    #[must_use]
    pub const fn stop_reason(&self) -> Option<&Capped> {
        self.stop_reason.as_ref()
    }

    /// What the gateway said about the request, when it said anything.
    #[must_use]
    pub const fn diagnostics(&self) -> Option<&GatewayDiagnostics> {
        self.diagnostics.as_ref()
    }

    /// Whether this call contributes to the trace's error totals.
    #[must_use]
    pub fn is_error(&self) -> bool {
        self.failure.is_some() || self.status.is_some_and(|status| status.code() >= 400)
    }
}

/// Session-wide network totals that do not evict with the recent-call window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NetworkLifetimeStats {
    /// Every network call recorded during the session.
    pub total_calls: u64,
    /// Recorded calls that did not fail.
    pub ok_calls: u64,
    /// Recorded calls that failed or returned an error status.
    pub error_calls: u64,
    /// Time spent across every recorded call.
    pub total_duration: Duration,
    /// Older turn summaries discarded from the bounded rollup table.
    pub evicted_turns: u64,
    /// Every model call, by what it was made for, and the requests they took.
    /// Includes calls made outside any turn.
    pub model_calls: ModelCallCounts,
}

/// Session-wide network totals for one attributed turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkTurnRollup {
    /// The turn these calls belonged to.
    pub turn: NonZeroU64,
    /// Calls attributed to the turn.
    pub calls: u64,
    /// Failed calls attributed to the turn.
    pub error_calls: u64,
    /// Calls made by subagents during the turn.
    pub subagent_calls: u64,
    /// The turn's model calls, by what each was made for, and the requests
    /// they took. Failed calls are included.
    pub model_calls: ModelCallCounts,
    /// Time spent across the turn's calls.
    pub total_duration: Duration,
    /// Earliest start time observed for the turn.
    pub first_started_at: SystemTime,
}

/// The last [`TRACE_CAPACITY`] network calls, oldest first.
///
/// Owned rather than process-wide, for the reason given on
/// `trogonai_harness_tooling::ToolCallTrace`.
#[derive(Debug, Default)]
pub struct NetworkTrace {
    calls: Vec<TracedNetworkCall>,
    lifetime: NetworkLifetimeStats,
    turn_rollups: Vec<NetworkTurnRollup>,
}

impl NetworkTrace {
    /// An empty trace.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a call, dropping the oldest once the ring is full.
    pub fn record(&mut self, call: TracedNetworkCall) {
        self.record_lifetime(&call);
        if self.calls.len() >= TRACE_CAPACITY {
            self.calls.remove(0);
        }
        self.calls.push(call);
    }

    fn record_lifetime(&mut self, call: &TracedNetworkCall) {
        self.lifetime.total_calls = self.lifetime.total_calls.saturating_add(1);
        if call.is_error() {
            self.lifetime.error_calls = self.lifetime.error_calls.saturating_add(1);
        } else {
            self.lifetime.ok_calls = self.lifetime.ok_calls.saturating_add(1);
        }
        self.lifetime.total_duration = self.lifetime.total_duration.saturating_add(call.duration());
        self.lifetime.model_calls.record(call);

        let Some(turn) = call.origin().turn else {
            return;
        };
        let index = self
            .turn_rollups
            .iter()
            .position(|rollup| rollup.turn == turn)
            .unwrap_or_else(|| {
                if self.turn_rollups.len() < TURN_ROLLUP_CAPACITY {
                    self.turn_rollups.push(NetworkTurnRollup {
                        turn,
                        calls: 0,
                        error_calls: 0,
                        subagent_calls: 0,
                        model_calls: ModelCallCounts::default(),
                        total_duration: Duration::ZERO,
                        first_started_at: call.started_at(),
                    });
                    self.turn_rollups.len() - 1
                } else {
                    let oldest = self
                        .turn_rollups
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, rollup)| rollup.turn)
                        .map_or(0, |(index, _)| index);
                    self.lifetime.evicted_turns = self.lifetime.evicted_turns.saturating_add(1);
                    self.turn_rollups[oldest] = NetworkTurnRollup {
                        turn,
                        calls: 0,
                        error_calls: 0,
                        subagent_calls: 0,
                        model_calls: ModelCallCounts::default(),
                        total_duration: Duration::ZERO,
                        first_started_at: call.started_at(),
                    };
                    oldest
                }
            });
        let rollup = &mut self.turn_rollups[index];
        rollup.calls = rollup.calls.saturating_add(1);
        if call.is_error() {
            rollup.error_calls = rollup.error_calls.saturating_add(1);
        }
        if call.origin().subagent.is_some() {
            rollup.subagent_calls = rollup.subagent_calls.saturating_add(1);
        }
        rollup.model_calls.record(call);
        rollup.total_duration = rollup.total_duration.saturating_add(call.duration());
        rollup.first_started_at = rollup.first_started_at.min(call.started_at());
    }

    /// Every call held, oldest first.
    #[must_use]
    pub fn calls(&self) -> &[TracedNetworkCall] {
        &self.calls
    }

    /// The most recent `count` calls, oldest first.
    #[must_use]
    pub fn latest(&self, count: usize) -> &[TracedNetworkCall] {
        &self.calls[self.calls.len().saturating_sub(count)..]
    }

    /// How many calls are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.calls.len()
    }

    /// Whether nothing has been recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }

    /// Session-wide totals, including calls evicted from the recent window.
    #[must_use]
    pub const fn lifetime_stats(&self) -> NetworkLifetimeStats {
        self.lifetime
    }

    /// Retained turn summaries in ascending turn order.
    #[must_use]
    pub fn turn_rollups(&self) -> Vec<NetworkTurnRollup> {
        let mut rollups = self.turn_rollups.clone();
        rollups.sort_unstable_by_key(|rollup| rollup.turn);
        rollups
    }

    /// Forgets every call.
    pub fn clear(&mut self) {
        self.calls.clear();
        self.lifetime = NetworkLifetimeStats::default();
        self.turn_rollups.clear();
    }
}

#[cfg(test)]
mod tests;
