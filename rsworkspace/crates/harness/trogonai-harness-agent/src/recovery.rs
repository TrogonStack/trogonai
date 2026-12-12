//! What to do when a model turn does not finish.
//!
//! The policy exists because a failed turn is not one situation. A request that
//! provably never left the machine can be sent again with nothing lost. A
//! response that was cut off after a tool call may have already run that tool,
//! and sending the request again would run it twice. Those two need different
//! answers, and the evidence that tells them apart is what [`Evidence`] carries.

use std::num::NonZeroU32;
use std::time::Duration;

use trogonai_harness_types::FinishReason;
use trogonai_harness_types::completion::{ProviderCompletion, ProviderFailureCause};

pub use crate::constants::{
    BILLABLE_RETRY_WINDOW, MAX_MALFORMED_RETRIES, MAX_PROVIDER_ATTEMPTS, MAX_RATE_LIMIT_WAIT, MAX_RETRY_AFTER,
    PAUSE_RETRY_AFTER, THROTTLED_RETRY_DELAY,
};

/// Why the turn did not finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureCause {
    /// The network path is provably down; nothing was or can be sent.
    ConnectivityLost,
    /// The connection died before the response was complete.
    TransportInterrupted,
    /// The response arrived but stopped mid-way through.
    ResponseInterrupted,
    /// The whole response arrived, and what the model wrote cannot be used.
    ResponseMalformed,
    /// The gateway held the stream open and sent nothing, so the runtime ended it.
    ProviderStreamTimeout,
    /// The provider answered that it cannot serve the request right now.
    ProviderUnavailable,
    /// The provider refused for volume and may have said when to come back.
    RateLimited,
    /// The machine was asleep across the request.
    SystemResumed,
    /// The credential was refused.
    Authentication,
    /// The account has no requests left.
    RequestLimitReached,
    /// The provider refused the content of the request itself.
    ContentFilter,
    /// Compaction source was checkpointed before the summary finished.
    CompactionPrepared,
}

impl FailureCause {
    /// What a turn recovering from an answer the provider failed is recovering from.
    #[must_use]
    pub fn of_provider_failure(answer: &ProviderCompletion) -> Self {
        if answer.finish_reason == Some(FinishReason::ContentFilter) {
            return Self::ContentFilter;
        }
        match answer.provider_failure_cause {
            Some(ProviderFailureCause::MalformedAnswer) => Self::ResponseMalformed,
            _ => Self::ProviderUnavailable,
        }
    }

    /// Whether recovering from it spends the provider attempt budget, which
    /// then bounds the recovery instead of a stall verdict.
    ///
    /// A rate limit is bounded by [`MAX_RATE_LIMIT_WAIT`] instead.
    #[must_use]
    pub const fn spends_provider_attempts(self) -> bool {
        !matches!(
            self,
            Self::ConnectivityLost | Self::ProviderStreamTimeout | Self::RateLimited
        )
    }

    /// How many times in a row a call may be asked again for it, when that is
    /// fewer than the turn's requests allow.
    ///
    /// Every malformed answer was paid for whole, so the next one is worth far
    /// fewer requests than a connection that keeps dropping.
    #[must_use]
    pub const fn consecutive_retry_limit(self) -> Option<u32> {
        match self {
            Self::ResponseMalformed => Some(MAX_MALFORMED_RETRIES),
            _ => None,
        }
    }

    /// The name a trace line calls this by.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ConnectivityLost => "connectivity_lost",
            Self::TransportInterrupted => "transport_interrupted",
            Self::ResponseInterrupted => "response_interrupted",
            Self::ResponseMalformed => "response_malformed",
            Self::ProviderStreamTimeout => "provider_stream_timeout",
            Self::ProviderUnavailable => "provider_unavailable",
            Self::RateLimited => "rate_limited",
            Self::SystemResumed => "system_resumed",
            Self::Authentication => "authentication",
            Self::RequestLimitReached => "request_limit_reached",
            Self::ContentFilter => "content_filter",
            Self::CompactionPrepared => "compaction_prepared",
        }
    }
}

/// Whether the request reached the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Delivery {
    /// It provably did not, so sending it again costs nothing.
    #[default]
    DefinitelyUnsent,
    /// It may have, so sending it again may repeat whatever it already did.
    PossiblySent,
}

/// How much of the assistant's answer already arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputEvidence {
    /// Nothing usable.
    #[default]
    None,
    /// A prefix worth continuing from rather than discarding.
    Partial,
}

/// Whether attempts keep making forward progress.
///
/// A stall (the same failure at the same progress point, repeatedly) is a
/// broken response, not a network problem; retrying it forever is the failure
/// mode budgets used to mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Progress {
    /// Nothing is known about whether the exchange moved.
    #[default]
    Unknown,
    /// Each failure arrived at a different point in the stream.
    Advancing,
    /// The same failure repeated at the same byte offset.
    Stalled,
}

/// How long recovery may go without new streamed output before it gives up.
///
/// Measured from the last failure that arrived at a new progress point, so an
/// outage that clears within the window is ridden out however many probes it
/// took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StallWindow(Duration);

impl StallWindow {
    /// Long enough to outlast a dropped connection or a provider restart.
    pub const DEFAULT: Self = Self(Duration::from_secs(60));

    /// How long the window is.
    #[must_use]
    pub const fn duration(self) -> Duration {
        self.0
    }

    /// Whether `quiet` time without progress has used the window up.
    #[must_use]
    pub fn has_passed(self, quiet: Duration) -> bool {
        quiet >= self.0
    }
}

/// How many failures at one progress point a stall needs, however long they took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StallFailureFloor(NonZeroU32);

impl StallFailureFloor {
    /// Three, so one slow failure followed by a retry is never a stall.
    pub const DEFAULT: Self = Self(NonZeroU32::new(3).unwrap());

    /// Whether `failures` in a row reach the floor.
    #[must_use]
    pub const fn is_reached_by(self, failures: u32) -> bool {
        failures >= self.0.get()
    }
}

/// When repeated failures without new output count as a stall.
///
/// Both have to hold: the window has passed since the exchange last moved,
/// and enough failures arrived at that point to rule out one slow attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StallPolicy {
    window: StallWindow,
    floor: StallFailureFloor,
}

impl StallPolicy {
    /// The policy every turn runs under unless it is given another.
    pub const DEFAULT: Self = Self {
        window: StallWindow::DEFAULT,
        floor: StallFailureFloor::DEFAULT,
    };

    /// Whether `failures` at one progress point over `quiet` time are a stall.
    #[must_use]
    pub fn judge(self, quiet: Duration, failures: u32) -> Progress {
        if self.floor.is_reached_by(failures) && self.window.has_passed(quiet) {
            Progress::Stalled
        } else {
            Progress::Unknown
        }
    }
}

impl Default for StallPolicy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// What is known about the tool call the turn was cut off around.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolEvidence {
    /// No tool was in flight.
    #[default]
    None,
    /// A tool was requested and provably never ran.
    ProvenUnexecuted,
    /// A tool ran and its result is known.
    Confirmed,
    /// A tool may have run, and nothing here can say whether it did.
    Uncertain,
}

/// The request budget one prompt is allowed to spend.
///
/// Durable: it survives a restart, because the point of a budget is that a
/// prompt cannot spend it twice by being resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttemptState {
    /// Requests already spent.
    pub consumed: u32,
    /// Requests this prompt may spend in total.
    pub limit: u32,
}

impl AttemptState {
    /// A budget with the default ceiling and the given spend.
    #[must_use]
    pub const fn new(consumed: u32) -> Self {
        Self {
            consumed,
            limit: MAX_PROVIDER_ATTEMPTS,
        }
    }

    /// The same budget under a different ceiling.
    #[must_use]
    pub const fn with_limit(self, limit: u32) -> Self {
        Self { limit, ..self }
    }

    /// Requests left, which is zero rather than negative once it is overspent.
    #[must_use]
    pub const fn remaining(self) -> u32 {
        self.limit.saturating_sub(self.consumed)
    }
}

impl Default for AttemptState {
    fn default() -> Self {
        Self::new(0)
    }
}

/// How long the runtime has been backing off, and from what.
///
/// Ephemeral, unlike [`AttemptState`]: it paces requests inside one stretch of
/// failures and starts over when the cause changes or an issuer names its own
/// deadline. It is deliberately not the budget, so a slow provider cannot
/// exhaust a prompt by making the runtime wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RetryPacing {
    /// Nothing is being backed off from.
    #[default]
    Idle,
    /// Consecutive failures of one cause, and how many.
    Implicit {
        /// The cause the run of failures shares.
        cause: FailureCause,
        /// How many consecutive failures, counting from one.
        attempt: u32,
        /// The waits decided so far in this run, before this failure's own.
        waited: Duration,
    },
}

impl RetryPacing {
    /// The pacing after one more failure that named no deadline of its own.
    ///
    /// A different cause starts the count over.
    const fn escalated(self, cause: FailureCause) -> Self {
        match self {
            Self::Implicit {
                cause: previous,
                attempt,
                waited,
            } if matches_cause(previous, cause) => Self::Implicit {
                cause,
                attempt: attempt.saturating_add(1),
                waited,
            },
            _ => Self::Implicit {
                cause,
                attempt: 1,
                waited: Duration::ZERO,
            },
        }
    }

    /// The same pacing once `delay` has been waited too.
    const fn having_waited(self, delay: Duration) -> Self {
        match self {
            Self::Idle => Self::Idle,
            Self::Implicit { cause, attempt, waited } => Self::Implicit {
                cause,
                attempt,
                waited: waited.saturating_add(delay),
            },
        }
    }

    /// How long this run of failures has been waited out.
    const fn waited(self) -> Duration {
        match self {
            Self::Idle => Duration::ZERO,
            Self::Implicit { waited, .. } => waited,
        }
    }

    /// The pacing after one more failure, honoring a positive server hint.
    ///
    /// A zero or missing server hint carries no useful information; a failing
    /// endpoint saying "retry instantly" must not disable backoff. A rate limit
    /// keeps its run whatever it hints, because the run's total wait is what
    /// bounds it.
    const fn after_failure(self, cause: FailureCause, retry_after: Option<Duration>) -> Self {
        if let Some(wait) = retry_after
            && !wait.is_zero()
            && !matches!(cause, FailureCause::RateLimited)
        {
            return Self::Idle;
        }
        self.escalated(cause)
    }

    /// The attempt number this pacing represents.
    const fn attempt_number(self) -> u32 {
        match self {
            Self::Idle => 1,
            Self::Implicit { attempt, .. } => attempt,
        }
    }

    /// The wait this pacing asks for.
    ///
    /// An idle pacing asks for none. Answering zero rather than trapping keeps a wrong caller
    /// from taking the process down over a wait it did not need.
    #[must_use]
    pub const fn delay(self) -> Duration {
        match self {
            Self::Idle => Duration::ZERO,
            Self::Implicit { attempt, .. } => retry_delay(attempt),
        }
    }
}

/// `PartialEq` is not usable in a `const fn`, and the comparison is two tags.
const fn matches_cause(left: FailureCause, right: FailureCause) -> bool {
    left as u8 == right as u8
}

/// What the runtime does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// Send the same request again.
    RetryRequest,
    /// Ask the provider to continue the answer it already started.
    ContinueResponse,
    /// Ask for the tool call again, because the one before it never ran.
    RegenerateTool,
    /// Carry on from a tool call whose result is known.
    ContinueAfterConfirmedTool,
    /// Find out what the tool actually did before going any further.
    ReconcileTool,
    /// Park the turn and probe connectivity until the path returns.
    WaitForConnectivity,
    /// Probe the liveness channel; never retry on silence alone.
    ProbeLiveness,
    /// Stop for now, and leave the turn resumable.
    Pause,
    /// Stop, and do not resume.
    Stop,
}

impl Strategy {
    /// The name a trace line calls this by.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::RetryRequest => "retry_request",
            Self::ContinueResponse => "continue_response",
            Self::RegenerateTool => "regenerate_tool",
            Self::ContinueAfterConfirmedTool => "continue_after_confirmed_tool",
            Self::ReconcileTool => "reconcile_tool",
            Self::WaitForConnectivity => "wait_for_connectivity",
            Self::ProbeLiveness => "probe_liveness",
            Self::Pause => "pause",
            Self::Stop => "stop",
        }
    }
}

/// What the person has to do before the turn can go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RequiredAction {
    /// Nothing.
    #[default]
    None,
    /// Come back to it; the runtime has nothing left to spend right now.
    ContinueLater,
    /// Look at what a tool call did, because the runtime cannot tell.
    InspectUncertainTool,
    /// Ask for something else; this request will not be served.
    ChangeRequest,
    /// The same failure repeated at the same progress point.
    SurfaceStall,
}

/// Everything the policy is allowed to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Evidence {
    /// Why the turn did not finish.
    pub cause: FailureCause,
    /// Whether the request reached the provider.
    pub delivery: Delivery,
    /// The request budget.
    pub attempts: AttemptState,
    /// How much of the answer arrived.
    pub output: OutputEvidence,
    /// What is known about a tool call in flight.
    pub tool: ToolEvidence,
    /// The backoff this failure continues.
    pub pacing: RetryPacing,
    /// A wait the provider asked for by name.
    pub retry_after: Option<Duration>,
    /// Whether the person asked the runtime to stop.
    pub cancelled: bool,
    /// Whether the exchange is advancing, stalled, or unknown.
    pub progress: Progress,
    /// Total wall-clock time spent recovering this turn, when known.
    pub recovery_elapsed: Option<Duration>,
}

impl Evidence {
    /// The three things every failure has.
    #[must_use]
    pub const fn new(cause: FailureCause, delivery: Delivery, attempts: AttemptState) -> Self {
        Self {
            cause,
            delivery,
            attempts,
            output: OutputEvidence::None,
            tool: ToolEvidence::None,
            pacing: RetryPacing::Idle,
            retry_after: None,
            cancelled: false,
            progress: Progress::Unknown,
            recovery_elapsed: None,
        }
    }

    /// Records how much of the answer arrived.
    #[must_use]
    pub const fn with_output(self, output: OutputEvidence) -> Self {
        Self { output, ..self }
    }

    /// Records what is known about a tool call in flight.
    #[must_use]
    pub const fn with_tool(self, tool: ToolEvidence) -> Self {
        Self { tool, ..self }
    }

    /// Continues an existing backoff.
    #[must_use]
    pub const fn with_pacing(self, pacing: RetryPacing) -> Self {
        Self { pacing, ..self }
    }

    /// Records a wait the provider asked for.
    #[must_use]
    pub const fn with_retry_after(self, retry_after: Duration) -> Self {
        Self {
            retry_after: Some(retry_after),
            ..self
        }
    }

    /// Records that the person asked the runtime to stop.
    #[must_use]
    pub const fn cancelled(self) -> Self {
        Self {
            cancelled: true,
            ..self
        }
    }

    /// Records whether the exchange is advancing or stalled.
    #[must_use]
    pub const fn with_progress(self, progress: Progress) -> Self {
        Self { progress, ..self }
    }

    /// Records how long recovery has been running.
    #[must_use]
    pub const fn with_recovery_elapsed(self, elapsed: Duration) -> Self {
        Self {
            recovery_elapsed: Some(elapsed),
            ..self
        }
    }
}

/// What the runtime should do, and what it costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    /// The move.
    pub strategy: Strategy,
    /// How long to wait first.
    pub delay: Duration,
    /// The pacing to carry into the next failure.
    pub next_pacing: RetryPacing,
    /// Whether this move spends one of the prompt's requests.
    pub reserve_provider_attempt: bool,
    /// What the person has to do.
    pub required_action: RequiredAction,
    /// True once recovery runs longer than the billable window.
    pub throttled: bool,
}

impl Decision {
    /// A decision that spends nothing and waits for nothing.
    const fn halting(strategy: Strategy, required_action: RequiredAction) -> Self {
        Self {
            strategy,
            delay: Duration::ZERO,
            next_pacing: RetryPacing::Idle,
            reserve_provider_attempt: false,
            required_action,
            throttled: false,
        }
    }

    /// Whether the turn keeps working without asking anyone.
    ///
    /// Everything but a pause or a stop does, whether or not it spends a
    /// request from the attempt budget.
    #[must_use]
    pub const fn auto_recovers(self) -> bool {
        !matches!(self.strategy, Strategy::Pause | Strategy::Stop)
    }

    /// The move for a failure nothing is known about beyond that it happened.
    ///
    /// The policy weighs a delivery certainty only the transport can supply, so
    /// a failure the transport did not diagnose is not put to it at all.
    #[must_use]
    pub const fn stopping() -> Self {
        Self::halting(Strategy::Stop, RequiredAction::None)
    }

    /// The move for a turn nobody may take further until a person looks.
    #[must_use]
    pub const fn inspect_uncertain_tool() -> Self {
        Self::halting(Strategy::Pause, RequiredAction::InspectUncertainTool)
    }
}

/// The next move after a turn that did not finish.
///
/// Deterministic in its argument, which is the property the runtime depends on:
/// the same failure decided twice, once live and once while replaying a
/// persisted checkpoint, has to reach the same answer or a resumed prompt
/// diverges from the one that was interrupted.
#[must_use]
pub fn decide(evidence: Evidence) -> Decision {
    if evidence.cancelled {
        return Decision::halting(Strategy::Stop, RequiredAction::None);
    }

    let next_pacing = evidence.pacing.after_failure(evidence.cause, evidence.retry_after);
    let delay = backoff_delay(&evidence, next_pacing);

    match evidence.cause {
        FailureCause::ContentFilter => {
            return Decision::halting(Strategy::Stop, RequiredAction::ChangeRequest);
        }
        FailureCause::RequestLimitReached => {
            return Decision::halting(Strategy::Stop, RequiredAction::ContinueLater);
        }
        FailureCause::RateLimited
            if evidence
                .retry_after
                .is_some_and(|asked_for| asked_for > PAUSE_RETRY_AFTER)
                || next_pacing.waited().saturating_add(delay) > MAX_RATE_LIMIT_WAIT =>
        {
            return Decision::halting(Strategy::Pause, RequiredAction::ContinueLater);
        }
        _ => {}
    }

    if evidence.progress == Progress::Stalled && !evidence.cause.spends_provider_attempts() {
        if evidence.tool == ToolEvidence::Uncertain {
            return Decision::inspect_uncertain_tool();
        }
        return Decision::halting(Strategy::Stop, RequiredAction::SurfaceStall);
    }

    if evidence.cause == FailureCause::ConnectivityLost {
        let probe_attempt = next_pacing.attempt_number();
        return Decision {
            strategy: Strategy::WaitForConnectivity,
            delay: connectivity_probe_delay(probe_attempt),
            next_pacing,
            reserve_provider_attempt: false,
            required_action: RequiredAction::None,
            throttled: false,
        };
    }

    if evidence.cause == FailureCause::ProviderStreamTimeout {
        let probe_attempt = next_pacing.attempt_number();
        let required_action = if evidence.tool == ToolEvidence::Uncertain {
            RequiredAction::InspectUncertainTool
        } else {
            RequiredAction::None
        };
        return Decision {
            strategy: Strategy::ProbeLiveness,
            delay: retry_delay(probe_attempt),
            next_pacing,
            reserve_provider_attempt: false,
            required_action,
            throttled: false,
        };
    }

    let strategy = if evidence.delivery == Delivery::DefinitelyUnsent {
        Strategy::RetryRequest
    } else {
        match evidence.tool {
            ToolEvidence::ProvenUnexecuted => Strategy::RegenerateTool,
            ToolEvidence::Confirmed => Strategy::ContinueAfterConfirmedTool,
            ToolEvidence::Uncertain => Strategy::ReconcileTool,
            ToolEvidence::None => match evidence.output {
                OutputEvidence::Partial => Strategy::ContinueResponse,
                OutputEvidence::None => Strategy::RetryRequest,
            },
        }
    };

    if evidence
        .cause
        .consecutive_retry_limit()
        .is_some_and(|limit| next_pacing.attempt_number() > limit)
    {
        return Decision::stopping();
    }

    Decision {
        strategy,
        delay,
        next_pacing: next_pacing.having_waited(delay),
        reserve_provider_attempt: evidence.cause.spends_provider_attempts(),
        required_action: RequiredAction::None,
        throttled: is_throttled(&evidence),
    }
}

/// Whether recovery has run long enough that billable retries slow down.
fn is_throttled(evidence: &Evidence) -> bool {
    evidence
        .recovery_elapsed
        .is_some_and(|elapsed| elapsed > BILLABLE_RETRY_WINDOW)
}

/// The wait before the request `next_pacing` counts goes out again.
fn backoff_delay(evidence: &Evidence, next_pacing: RetryPacing) -> Duration {
    let throttled = is_throttled(evidence);
    match evidence.retry_after {
        Some(asked_for) if asked_for.is_zero() => retry_delay(next_pacing.attempt_number()),
        Some(asked_for) => {
            // A hint on a failure that spends the prompt's requests is capped.
            // A rate limit has no request budget behind it: its hint is believed
            // up to the pause threshold checked above, and a short one cannot
            // undercut the backoff.
            let hinted = if evidence.cause.spends_provider_attempts() {
                asked_for.min(MAX_RETRY_AFTER)
            } else {
                asked_for
                    .min(PAUSE_RETRY_AFTER)
                    .max(retry_delay(next_pacing.attempt_number()))
            };
            if throttled {
                hinted.max(THROTTLED_RETRY_DELAY)
            } else {
                hinted
            }
        }
        None if throttled => THROTTLED_RETRY_DELAY,
        None => retry_delay(next_pacing.attempt_number()),
    }
}

/// Connectivity probe cadence after consecutive connectivity failures.
#[must_use]
pub const fn connectivity_probe_delay(attempt: u32) -> Duration {
    match attempt {
        1 => Duration::from_secs(1),
        2 => Duration::from_secs(2),
        _ => Duration::from_secs(5),
    }
}

/// The wait after `attempt` consecutive failures of one cause.
///
/// 250 ms, then one second doubling to the [`MAX_RETRY_AFTER`] ceiling. The
/// first wait is short because the common interruption is a connection that
/// dropped and comes straight back; the ceiling is there because past it a
/// person is waiting on a provider that is not coming back within the turn.
#[must_use]
pub const fn retry_delay(attempt: u32) -> Duration {
    match attempt {
        0 => Duration::ZERO,
        1 => Duration::from_millis(250),
        _ => {
            let doublings = attempt - 2;
            let seconds = match 1_u64.checked_shl(doublings) {
                Some(seconds) => seconds,
                None => u64::MAX,
            };
            let capped = if seconds < MAX_RETRY_AFTER.as_secs() {
                seconds
            } else {
                MAX_RETRY_AFTER.as_secs()
            };
            Duration::from_secs(capped)
        }
    }
}

/// Whether a failure is reason to give up the fast route for the canonical one.
///
/// Fast is an optimization and not part of recovery, so a provider outage that
/// can be replayed safely may fall back without spending anything: the request
/// budget is about semantics, and going the ordinary way changes none.
#[must_use]
pub const fn should_disable_fast_route(fast_mode: bool, cause: FailureCause, replay_safe: bool) -> bool {
    fast_mode && matches_cause(cause, FailureCause::ProviderUnavailable) && replay_safe
}

/// What a bounded look for more overlap concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuationProbeOutcome {
    /// More incoming bytes could still lengthen the overlap.
    MayExtend,
    /// They could not, so what has been found is all there is.
    CannotExtend,
    /// The search ran out of comparisons before it could say.
    BudgetExhausted,
}

/// The outcome of a bounded look for more overlap, and what it cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContinuationProbe {
    /// What it concluded.
    pub outcome: ContinuationProbeOutcome,
    /// Byte comparisons performed, which never exceeds the budget given.
    pub comparisons: usize,
}

/// Whether more incoming bytes could lengthen the overlap, within a budget.
///
/// The budget is the point. This runs on a continued response while bytes are
/// still arriving, so it has to answer in bounded time on adversarial input: a
/// long run of one repeated byte is the case that makes a naive search quadratic,
/// and the caller would rather be told the search was inconclusive than wait.
#[must_use]
pub fn probe_continuation_extension(existing: &[u8], incoming: &[u8], comparison_budget: usize) -> ContinuationProbe {
    if incoming.len() >= existing.len() {
        return ContinuationProbe {
            outcome: ContinuationProbeOutcome::CannotExtend,
            comparisons: 0,
        };
    }

    // Alignments strictly before the last one: an occurrence that ends at the
    // end of `existing` has nothing after it left to extend into.
    let candidate_count = existing.len() - incoming.len();
    let mut comparisons = 0;
    for start in 0..candidate_count {
        let mut matched = true;
        for (offset, &byte) in incoming.iter().enumerate() {
            if comparisons == comparison_budget {
                return ContinuationProbe {
                    outcome: ContinuationProbeOutcome::BudgetExhausted,
                    comparisons,
                };
            }
            comparisons += 1;
            if existing[start + offset] != byte {
                matched = false;
                break;
            }
        }
        if matched {
            return ContinuationProbe {
                outcome: ContinuationProbeOutcome::MayExtend,
                comparisons,
            };
        }
    }

    ContinuationProbe {
        outcome: ContinuationProbeOutcome::CannotExtend,
        comparisons,
    }
}

/// How many leading bytes of `incoming` repeat the tail of `existing`.
///
/// Exact and nothing else is deliberate: a fuzzy or token-level match would sometimes delete
/// output the model meant to send, and a continued response is exactly the situation where
/// nobody can tell that happened.
#[must_use]
pub fn exact_continuation_overlap(existing: &[u8], incoming: &[u8]) -> usize {
    if existing.is_empty() || incoming.is_empty() {
        return 0;
    }

    let mut prefix = vec![0_usize; incoming.len()];
    let mut matched = 0;
    for index in 1..incoming.len() {
        while matched > 0 && incoming[index] != incoming[matched] {
            matched = prefix[matched - 1];
        }
        if incoming[index] == incoming[matched] {
            matched += 1;
        }
        prefix[index] = matched;
    }

    matched = 0;
    for &byte in existing {
        while matched > 0 && (matched == incoming.len() || incoming[matched] != byte) {
            matched = prefix[matched - 1];
        }
        if incoming[matched] == byte {
            matched += 1;
        }
    }
    matched
}

#[cfg(test)]
mod tests;
