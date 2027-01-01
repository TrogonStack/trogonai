//! What the runtime does when a gateway request fails on the way there or back.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::time::Duration;

use trogonai_harness_contracts::provider::{Delivery, NetworkFailure, NetworkFailureCause, ProviderError};
use trogonai_harness_host::HttpError;

use trogonai_harness_types::HttpStatus;

pub use crate::stream_failure::{names_missing_model, names_oversized_request};

mod constants;
use constants::EPOCH_MILLIS_THRESHOLD;
pub use constants::{
    AGENT_STREAM_STALL_TIMEOUT, CONNECTION_SETUP_TIMEOUT, DEFAULT_ATTEMPT_LIMIT, RETRY_AFTER_MAX, RETRY_BASE_DELAY,
    SUSPEND_GAP_TOLERANCE,
};

/// The bounded delivery policy one gateway provider runs under.
///
/// The policy owns only waits and ceilings. It cannot make an unsafe failure
/// retryable, rewrite delivery evidence, or bypass provider admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GatewayRetryPolicy {
    attempt_limit: NonZeroUsize,
    setup_timeout: Duration,
    base_delay: Duration,
    retry_after_max: Duration,
    stream_stall_timeout: Duration,
}

const DEFAULT_ATTEMPT_LIMIT_NONZERO: NonZeroUsize = match NonZeroUsize::new(DEFAULT_ATTEMPT_LIMIT) {
    Some(limit) => limit,
    None => NonZeroUsize::MIN,
};

impl GatewayRetryPolicy {
    /// The policy every gateway route uses unless its host supplies another.
    pub const DEFAULT: Self = Self {
        attempt_limit: DEFAULT_ATTEMPT_LIMIT_NONZERO,
        setup_timeout: CONNECTION_SETUP_TIMEOUT,
        base_delay: RETRY_BASE_DELAY,
        retry_after_max: RETRY_AFTER_MAX,
        stream_stall_timeout: AGENT_STREAM_STALL_TIMEOUT,
    };

    /// The default policy with a different attempt ceiling.
    #[must_use]
    pub const fn with_attempt_limit(mut self, limit: NonZeroUsize) -> Self {
        self.attempt_limit = limit;
        self
    }

    /// The same policy with a different whole-setup deadline.
    #[must_use]
    pub const fn with_setup_timeout(mut self, timeout: Duration) -> Self {
        self.setup_timeout = timeout;
        self
    }

    /// The same policy with a different first implicit retry wait.
    #[must_use]
    pub const fn with_base_delay(mut self, delay: Duration) -> Self {
        self.base_delay = delay;
        self
    }

    /// The same policy with a different ceiling for a provider-named wait.
    #[must_use]
    pub const fn with_retry_after_max(mut self, timeout: Duration) -> Self {
        self.retry_after_max = timeout;
        self
    }

    /// The same policy with a different mid-stream silence window.
    #[must_use]
    pub const fn with_stream_stall_timeout(mut self, timeout: Duration) -> Self {
        self.stream_stall_timeout = timeout;
        self
    }

    /// How many setup attempts one request may spend.
    #[must_use]
    pub const fn attempt_limit(self) -> usize {
        self.attempt_limit.get()
    }

    /// The whole-setup deadline.
    #[must_use]
    pub const fn setup_timeout(self) -> Duration {
        self.setup_timeout
    }

    /// The first implicit retry wait.
    #[must_use]
    pub const fn base_delay(self) -> Duration {
        self.base_delay
    }

    /// The ceiling for a provider-named wait.
    #[must_use]
    pub const fn retry_after_max(self) -> Duration {
        self.retry_after_max
    }

    /// The mid-stream silence window.
    #[must_use]
    pub const fn stream_stall_timeout(self) -> Duration {
        self.stream_stall_timeout
    }

    /// Keeps the stricter of two attempt ceilings and setup deadlines.
    pub(crate) fn retain_stricter_bounds(self, other: Self) -> Self {
        let attempt_limit = if self.attempt_limit.get() <= other.attempt_limit.get() {
            self.attempt_limit
        } else {
            other.attempt_limit
        };
        let setup_timeout = if self.setup_timeout <= other.setup_timeout {
            self.setup_timeout
        } else {
            other.setup_timeout
        };
        Self {
            attempt_limit,
            setup_timeout,
            ..other
        }
    }

    /// The implicit wait after `attempt`, counting from zero.
    #[must_use]
    pub fn backoff_delay(self, attempt: usize) -> Duration {
        self.base_delay
            .saturating_mul(u32::try_from(attempt.saturating_add(1)).unwrap_or(u32::MAX))
    }

    /// A provider-named wait, capped by this policy.
    #[must_use]
    pub fn retry_after_delay(self, headers: &BTreeMap<String, String>) -> Option<Duration> {
        retry_after_seconds(header_value(headers, "retry-after")?)
            .map(Duration::from_secs)
            .map(|delay| delay.min(self.retry_after_max))
    }

    /// The wait before the next response request, provider advice first.
    #[must_use]
    pub fn delay_for_response(self, headers: &BTreeMap<String, String>, attempt: usize) -> Duration {
        self.retry_after_delay(headers)
            .unwrap_or_else(|| self.backoff_delay(attempt))
    }
}

/// Whether the connection itself went away.
///
/// This is the narrow set: the peer closed, reset, or stopped answering. A
/// request that merely outlived its own deadline is not in it, because the
/// gateway may well have been working on it.
#[must_use]
pub fn is_connection_broken(error: &HttpError) -> bool {
    matches!(error, HttpError::Transport { .. })
}

/// Whether a failure was the network being interrupted rather than the runtime being
/// wrong about the request.
///
/// The wide set: everything [`is_connection_broken`] covers, plus a request
/// that ran out of time. What is left out is what retrying cannot help with, a
/// request the host refused to send and a request the caller withdrew.
#[must_use]
pub fn is_network_interruption(error: &HttpError) -> bool {
    matches!(
        error,
        HttpError::Transport { .. } | HttpError::Timeout | HttpError::StreamStalled
    )
}

/// Whether a failure proves the network path itself is down before anything
/// reached a server.
///
/// Distinct from connected-but-failed errors such as a reset mid-stream, which
/// carry delivery ambiguity and belong to the retry class.
#[must_use]
pub fn is_connectivity_failure(error: &HttpError) -> bool {
    let HttpError::Transport { message, .. } = error else {
        return false;
    };
    let lower = message.to_ascii_lowercase();
    [
        "host not found",
        "dns",
        "no address",
        "network configuration",
        "address unavailable",
        "connection refused",
        "network unreachable",
        "host unreachable",
        "network down",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// Whether opening the connection may be attempted again.
///
/// A host reports the same thing as a transport failure here, so this is that same set under
/// the name the setup ladder reads it by.
#[must_use]
pub fn is_setup_retryable(error: &HttpError) -> bool {
    is_connection_broken(error)
}

/// Why a request that had already reached the network stopped.
///
/// Ranked, not combined: a cancelled request reports cancellation even if the
/// machine also slept, and a machine that slept reports the sleep even though
/// the transport has a failure of its own to offer. The transport's own failure
/// is the answer only when neither of the other two happened, because both of
/// them explain the transport's failure rather than compete with it.
#[derive(Debug)]
pub enum Interruption {
    /// The caller withdrew the request.
    Cancelled,
    /// The machine slept and woke with the request open.
    SystemResumed,
    /// The head arrived, then the stream went silent past the stall threshold.
    StreamStalled,
    /// Nothing else happened, so the transport's own failure stands.
    Transport(HttpError),
}

/// Ranks the three ways a connected request can stop.
#[must_use]
pub fn connected_failure(cancelled: bool, system_resumed: bool, transport: HttpError) -> Interruption {
    if cancelled {
        return Interruption::Cancelled;
    }
    if system_resumed {
        return Interruption::SystemResumed;
    }
    Interruption::Transport(transport)
}

/// What a stopped request proved about how far it got, when it proves anything.
///
/// Reports nothing for a withdrawn request and for a host that refused to send:
/// neither is evidence about the network, and recording them as such would let
/// a mistake in the runtime be reported to a person as their connection failing.
#[must_use]
pub fn network_failure_evidence(interruption: &Interruption, delivery: Delivery) -> Option<NetworkFailure> {
    let cause = match interruption {
        Interruption::SystemResumed => NetworkFailureCause::SystemResumed,
        Interruption::StreamStalled => NetworkFailureCause::StreamStalled,
        Interruption::Transport(error) if is_connectivity_failure(error) => NetworkFailureCause::ConnectivityLost,
        Interruption::Transport(error) if is_network_interruption(error) => NetworkFailureCause::TransportInterrupted,
        Interruption::Cancelled | Interruption::Transport(_) => return None,
    };
    Some(NetworkFailure { cause, delivery })
}

/// What a transport failure that followed output from the same stream proved.
///
/// Output is proof the request was served, so the failure can no longer claim
/// it never left or that no server was reached. Recovery then weighs the
/// output and tools already seen instead of sending the request again as new.
#[must_use]
pub const fn failure_after_output(failure: NetworkFailure) -> NetworkFailure {
    NetworkFailure {
        cause: match failure.cause {
            NetworkFailureCause::ConnectivityLost => NetworkFailureCause::TransportInterrupted,
            cause => cause,
        },
        delivery: Delivery::PossiblySent,
    }
}

/// How one attempt at opening the connection ended.
#[derive(Debug)]
pub enum SetupOutcome {
    /// The connection opened.
    Succeeded,
    /// It did not.
    Failed(HttpError),
}

/// What the setup ladder does next.
#[derive(Debug)]
pub enum SetupAction {
    /// Carry on with the open connection.
    Succeed,
    /// Try again.
    Retry,
    /// Give up and report this.
    Fail(HttpError),
    /// The caller withdrew while the ladder was climbing.
    Cancelled,
}

/// How long the setup ladder is allowed to keep climbing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupTiming {
    /// The whole budget, spanning every attempt rather than each one.
    pub timeout: Duration,
}

impl Default for SetupTiming {
    fn default() -> Self {
        Self {
            timeout: CONNECTION_SETUP_TIMEOUT,
        }
    }
}

/// The moment the setup budget runs out.
///
/// Here the reading is passed in, because a crate that reads a clock cannot be built for
/// `wasm32-unknown-unknown` and a deadline nobody can move is not worth that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupEpoch {
    /// Measured on the same monotonic scale the snapshot's `now` is read from.
    pub deadline: Duration,
}

impl SetupEpoch {
    /// The deadline a ladder starting now would have.
    #[must_use]
    pub fn starting_at(started: Duration, timing: SetupTiming) -> Self {
        Self {
            deadline: started.saturating_add(timing.timeout),
        }
    }
}

/// Everything the setup decision is allowed to read.
#[derive(Debug)]
pub struct SetupSnapshot {
    /// How many attempts have been made, counting this one.
    pub attempt: usize,
    /// How many are allowed.
    pub attempt_limit: usize,
    /// The monotonic reading this decision is made at.
    pub now: Duration,
    /// When the budget runs out, from [`SetupEpoch`].
    pub deadline: Duration,
    /// Whether the caller has withdrawn.
    pub cancelled: bool,
    /// How far the request has got so far.
    pub delivery: Delivery,
    /// How this attempt ended.
    pub outcome: SetupOutcome,
}

/// Decides what a setup attempt's ending means.
///
/// Withdrawal and the budget are checked before the outcome is even looked at,
/// so a request nobody is waiting for is never retried and a ladder that has run
/// out of time cannot climb one more rung on a lucky failure.
///
/// A retry needs three things at once: a failure that reopening can fix, proof
/// the request never left, and an attempt left to spend. The delivery test is
/// the one that matters, because a request that may already have been served is
/// a request a retry can be billed for twice.
#[must_use]
pub fn decide_setup(snapshot: SetupSnapshot) -> SetupAction {
    if snapshot.cancelled || matches!(snapshot.outcome, SetupOutcome::Failed(HttpError::Cancelled)) {
        return SetupAction::Cancelled;
    }
    if snapshot.now >= snapshot.deadline {
        return SetupAction::Fail(HttpError::Timeout);
    }

    match snapshot.outcome {
        SetupOutcome::Succeeded => SetupAction::Succeed,
        SetupOutcome::Failed(error) => {
            if is_setup_retryable(&error)
                && error.is_retry_safe()
                && snapshot.delivery == Delivery::DefinitelyUnsent
                && snapshot.attempt < snapshot.attempt_limit
            {
                SetupAction::Retry
            } else {
                SetupAction::Fail(error)
            }
        }
    }
}

/// The statuses worth asking the gateway about again.
///
/// A rate limit and the three ways a gateway can be temporarily unable to reach
/// a provider are conditions that pass. Everything else is about the request
/// itself and passes only if the request changes, so retrying it spends money
/// and a person's time on the same refusal.
#[must_use]
pub fn is_retryable_status(status: HttpStatus) -> bool {
    matches!(status.code(), 429 | 500 | 502 | 503 | 504)
}

/// Turns a retryable upstream refusal that names a missing model into the
/// bad request it is, so nothing spends another attempt on it.
#[must_use]
pub fn settle_missing_model(error: ProviderError) -> ProviderError {
    match error {
        ProviderError::Upstream { status, message }
            if is_retryable_status(HttpStatus::new(status)) && names_missing_model(&message) =>
        {
            ProviderError::BadRequest(message)
        }
        error => error,
    }
}

/// The status a gateway JSON fetch failed on, if it failed.
///
/// Only the plain success is a success here, and every other status is carried
/// through as itself rather than flattened into one failure, because what a
/// caller does next depends on which refusal it was.
#[must_use]
pub fn failed_gateway_json_status(status: HttpStatus) -> Option<HttpStatus> {
    if status.is_ok() { None } else { Some(status) }
}

/// The seconds a `retry-after` header asks for.
///
/// A header too large for the counter is read as the longest wait there is
/// rather than as no wait at all, because a gateway asking for an implausible
/// delay is still asking for a delay.
#[must_use]
pub fn retry_after_seconds(raw: &str) -> Option<u64> {
    let trimmed = raw.trim_matches([' ', '\t', '\r', '\n']);
    if trimmed.is_empty() || !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(trimmed.parse::<u64>().unwrap_or(u64::MAX))
}

/// How long until an `x-ratelimit-reset` header says the limit lifts.
///
/// Routers that front many models announce a throttle's end this way instead
/// of with `retry-after`, as an absolute epoch time in seconds or in
/// milliseconds. The wait is rounded up to whole seconds so the retry lands
/// after the reset, not just before it. A reset already past asks for no wait,
/// which is reported as no hint so the runtime's own backoff applies.
#[must_use]
pub fn rate_limit_reset_wait(headers: &BTreeMap<String, String>, now: std::time::SystemTime) -> Option<Duration> {
    let raw = retry_after_seconds(header_value(headers, "x-ratelimit-reset")?)?;
    let reset = if raw >= EPOCH_MILLIS_THRESHOLD {
        Duration::from_millis(raw)
    } else {
        Duration::from_secs(raw)
    };
    let now = now.duration_since(std::time::UNIX_EPOCH).ok()?;
    let wait = reset.checked_sub(now).filter(|wait| !wait.is_zero())?;
    let whole = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    Some(Duration::from_secs(whole))
}

/// How long a response asked to be left alone for, within what the runtime will wait.
#[must_use]
pub fn retry_after_delay(headers: &BTreeMap<String, String>) -> Option<Duration> {
    let seconds = retry_after_seconds(header_value(headers, "retry-after")?)?;
    Some(Duration::from_secs(seconds).min(RETRY_AFTER_MAX))
}

/// How long to wait after an attempt that asked for nothing.
///
/// Linear rather than doubling, and counted from the attempt just made, so the
/// first wait is one base delay rather than none.
#[must_use]
pub fn retry_backoff_delay(attempt: usize) -> Duration {
    RETRY_BASE_DELAY.saturating_mul(u32::try_from(attempt.saturating_add(1)).unwrap_or(u32::MAX))
}

/// How long to wait before asking again after this response.
///
/// What the gateway asked for wins over what the runtime would have chosen, because the
/// gateway is the one that knows when it will be ready.
#[must_use]
pub fn retry_delay_for_response(headers: &BTreeMap<String, String>, attempt: usize) -> Duration {
    retry_after_delay(headers).unwrap_or_else(|| retry_backoff_delay(attempt))
}

/// Reads one header without trusting the host to have lowercased its name.
///
/// [`HttpResponse::headers`](trogonai_harness_host::HttpResponse) is documented as lowercased,
/// but the host that fills it is somebody else's implementation and a header the runtime
/// silently fails to find is a wait the runtime silently fails to take.
#[must_use]
pub fn header_value<'headers>(headers: &'headers BTreeMap<String, String>, name: &str) -> Option<&'headers str> {
    headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// The header a gateway named the model it actually used in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedModelHeader<'headers> {
    /// The header's own name, kept so a trace says which of the five answered.
    pub name: &'headers str,
    /// The model name, with surrounding whitespace removed.
    pub value: &'headers str,
}

/// Whether a header name is one of the five a gateway may answer with.
///
/// Five names rather than one because the gateway has renamed this header
/// across versions and a proxy in front of it may pass through an older one.
#[must_use]
pub fn is_resolved_model_header_name(name: &str) -> bool {
    const NAMES: [&str; 5] = [
        "x-vercel-ai-gateway-model",
        "x-vercel-ai-gateway-model-id",
        "x-ai-gateway-model",
        "ai-gateway-model",
        "ai-language-model-id",
    ];
    NAMES.iter().any(|known| name.eq_ignore_ascii_case(known))
}

/// Finds which model the gateway says it used.
#[must_use]
pub fn find_resolved_model_header(headers: &BTreeMap<String, String>) -> Option<ResolvedModelHeader<'_>> {
    headers
        .iter()
        .find(|(name, _)| is_resolved_model_header_name(name))
        .map(|(name, value)| ResolvedModelHeader {
            name: name.as_str(),
            value: value.trim_matches([' ', '\t', '\r', '\n']),
        })
}

/// Two readings of the same moment, one from each clock.
///
/// Here they are passed in, because reading a clock is what a host does and this crate is built
/// for `wasm32-unknown-unknown` alongside the rest of the core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockSample {
    /// Time that passed while the machine was awake.
    pub awake: Duration,
    /// Time that passed on the wall, sleep included.
    pub boot: Duration,
}

/// Whether the machine slept between two samples.
///
/// A sleeping machine advances the boot clock and not the awake one, so the two
/// drifting apart by more than the tolerance is the sleep. Readings that went
/// backwards prove nothing and are not treated as a sleep, because a clock that
/// disagrees with itself is no evidence at all.
#[must_use]
pub fn suspend_gap_detected(previous: ClockSample, current: ClockSample) -> bool {
    let Some(awake_elapsed) = current.awake.checked_sub(previous.awake) else {
        return false;
    };
    let Some(boot_elapsed) = current.boot.checked_sub(previous.boot) else {
        return false;
    };
    boot_elapsed
        .checked_sub(awake_elapsed)
        .is_some_and(|gap| gap > SUSPEND_GAP_TOLERANCE)
}

#[cfg(test)]
mod tests;
