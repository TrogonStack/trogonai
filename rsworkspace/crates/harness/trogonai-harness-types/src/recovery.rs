//! What the runtime says while a model response is being retried.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

mod constants;
use constants::{RECOVERED, SEPARATOR, WARNING};

/// Why a model response needed recovering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelRecoveryCause {
    /// The connection dropped mid-request.
    NetworkInterrupted,
    /// The network path is provably down; nothing was sent.
    ConnectivityLost,
    /// The stream ended before the model said it was done.
    ResponseInterrupted,
    /// The whole response arrived and what the model wrote cannot be used.
    ResponseMalformed,
    /// The gateway held the stream open without sending anything.
    ///
    /// Distinct from [`Self::ResponseInterrupted`]: a stream that ended early
    /// gave the runtime something and stopped, while this gave the runtime nothing and did not
    /// stop, so the runtime is the one that ended it. Retrying it automatically would
    /// spend the whole allowance on waits.
    ProviderStreamTimeout,
    /// The provider had no route to serve the request.
    #[default]
    ProviderUnavailable,
    /// The provider asked for a slower pace.
    RateLimited,
    /// The machine came back from sleep with the request still open.
    SystemResumed,
    /// The credential in hand was no longer good.
    Authentication,
    /// The turn hit the ceiling the runtime puts on provider requests.
    RequestLimitReached,
    /// Compaction source was checkpointed before the summary finished.
    CompactionPrepared,
}

/// What the runtime is doing about the cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelRecoveryAction {
    /// Sending the same request again.
    #[default]
    RetryingRequest,
    /// Starting the response over rather than stitching onto a partial one.
    ContinuingResponse,
    /// Asking for a tool call that never started to be produced again.
    RegeneratingTool,
    /// Carrying on from a tool call known to have finished.
    ContinuingAfterTool,
    /// Working out whether a tool call ran before deciding anything else.
    ReconcilingTool,
    /// Waiting for the network rather than spending an attempt on it.
    WaitingForConnectivity,
    /// Probing the liveness channel before retrying on silence alone.
    CheckingLiveness,
    /// Not trying again without being told to.
    Paused,
    /// Handing over a final reply that was saved before the turn ended.
    DeliveringResponse,
}

/// What the person has to do before the turn can continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelRecoveryRequiredAction {
    /// Nothing. Recovery is the runtime's problem.
    #[default]
    None,
    /// Come back to this turn later.
    ContinueLater,
    /// Check a tool whose state the runtime could not establish.
    InspectUncertainTool,
    /// Change the request before sending it again.
    ChangeRequest,
    /// The same failure repeated at the same progress point.
    SurfaceStall,
}

/// Which half of the turn made resuming unsafe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteRecoveryUnsafeReason {
    /// Text had already reached the person, so a resend would repeat it.
    AssistantOutput,
    /// A tool had already been handed its arguments.
    ToolStart,
}

/// How a status line should read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteRecoveryStatusTone {
    /// Something is wrong and the runtime is still working on it.
    Warning,
    /// It was wrong and is not any more.
    Success,
    /// It was wrong and the runtime has stopped trying.
    Danger,
}

/// A provider's own words about the failure, bounded.
///
/// Mirrors `ModelFailureDiagnostic`, which carries the text inline in a fixed
/// 256-byte buffer so a status line cannot be pushed off the screen by a
/// provider that answers an outage with a paragraph. The cap is kept because it
/// is the reason the type exists; the fixed buffer is not, because owning a
/// `String` is how Rust says the same thing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub struct ModelFailureDiagnostic(String);

impl ModelFailureDiagnostic {
    /// The most text a diagnostic will ever hold, including the ellipsis.
    pub const MAX_BYTES: usize = 256;

    /// What replaces the part that did not fit.
    const MARKER: &'static str = "...";

    /// Records a diagnostic, truncating on a character boundary if it is long.
    ///
    /// `trogonai-harness-text` sits above this crate and so cannot be borrowed from; the walk
    /// is three lines and duplicating it is cheaper than inverting the graph.
    #[must_use]
    pub fn new(text: &str) -> Self {
        if text.len() <= Self::MAX_BYTES {
            return Self(text.to_owned());
        }

        let mut kept = Self::MAX_BYTES - Self::MARKER.len();
        while !text.is_char_boundary(kept) {
            kept -= 1;
        }
        let mut bounded = String::with_capacity(kept + Self::MARKER.len());
        bounded.push_str(&text[..kept]);
        bounded.push_str(Self::MARKER);
        Self(bounded)
    }

    /// What the runtime says when the provider said nothing usable.
    #[must_use]
    pub fn for_cause(cause: ModelRecoveryCause) -> Self {
        Self::new(Self::default_text_for_cause(cause))
    }

    /// The stand-in text for a cause, in the provider's own vocabulary.
    #[must_use]
    pub fn default_text_for_cause(cause: ModelRecoveryCause) -> &'static str {
        match cause {
            ModelRecoveryCause::NetworkInterrupted => "NetworkInterrupted",
            ModelRecoveryCause::ConnectivityLost => "ConnectionUnavailable",
            ModelRecoveryCause::ResponseInterrupted => "StreamInterrupted",
            ModelRecoveryCause::ResponseMalformed => "MalformedResponse",
            ModelRecoveryCause::ProviderStreamTimeout => "gateway_stream_timeout",
            ModelRecoveryCause::ProviderUnavailable => "provider_error",
            ModelRecoveryCause::RateLimited => "HTTP 429",
            ModelRecoveryCause::SystemResumed => "SystemResumed",
            ModelRecoveryCause::Authentication => "AuthenticationExpired",
            ModelRecoveryCause::RequestLimitReached => "ProviderRequestLimitReached",
            ModelRecoveryCause::CompactionPrepared => "CompactionPrepared",
        }
    }

    /// The text, at most [`Self::MAX_BYTES`] of it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ModelFailureDiagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl From<String> for ModelFailureDiagnostic {
    fn from(text: String) -> Self {
        Self::new(&text)
    }
}

impl From<ModelFailureDiagnostic> for String {
    fn from(diagnostic: ModelFailureDiagnostic) -> Self {
        diagnostic.0
    }
}

/// One try out of the allowance for a turn.
///
/// Pairing a number with its limit means a status line cannot print a count against a ceiling
/// that belongs to a different tally.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    number: u32,
    limit: u32,
}

impl Attempt {
    /// Records the attempt the runtime is on and how many it is allowed.
    #[must_use]
    pub const fn new(number: u32, limit: u32) -> Self {
        Self { number, limit }
    }

    /// Which attempt this is.
    #[must_use]
    pub const fn number(self) -> u32 {
        self.number
    }

    /// How many attempts the turn is allowed.
    #[must_use]
    pub const fn limit(self) -> u32 {
        self.limit
    }

    /// Whether the allowance has anything left in it.
    #[must_use]
    pub const fn has_attempts_left(self) -> bool {
        self.number < self.limit
    }
}

impl fmt::Display for Attempt {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}/{}", self.number, self.limit)
    }
}

/// A retry that is under way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryProgress {
    /// The attempt that failed, against the allowance.
    pub attempt: Attempt,
    /// Why it failed.
    pub cause: ModelRecoveryCause,
    /// What the runtime is doing next.
    pub action: ModelRecoveryAction,
    /// How long the runtime is waiting before doing it.
    pub delay: Duration,
    /// When the wait ends, on the monotonic clock.
    ///
    /// Kept beside the delay because a label that says "in 12s" is wrong a
    /// second after it is written: the delay is the wait the runtime chose, and this is
    /// what a redraw subtracts the present from to say what is left of it.
    pub deadline: Option<Duration>,
    /// What the provider said, if it said anything.
    pub diagnostic: Option<ModelFailureDiagnostic>,
}

/// A retry that has stopped short of the allowance or run through it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PausedRecovery {
    /// The attempt the runtime stopped on, against the allowance.
    pub attempt: Attempt,
    /// Why it stopped.
    pub cause: ModelRecoveryCause,
    /// What the runtime was doing when it stopped, when that distinction matters.
    pub action: Option<ModelRecoveryAction>,
    /// What the provider said, if it said anything.
    pub diagnostic: Option<ModelFailureDiagnostic>,
}

/// Where a turn stands with its provider route.
///
/// Mirrors `RouteRecoveryStatus.Kind`, whose eight tags each read a different
/// subset of one flat struct's eight fields. Here each tag carries what it
/// reads, so there is no state where an attempt count is set and nothing prints
/// it, or where a label prints a count nobody set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteRecoveryKind {
    /// The runtime is trying again on its own.
    AutoRetry(RetryProgress),
    /// The runtime tried again on its own and it worked.
    AutoRecovered {
        /// The attempt that succeeded, against the allowance.
        attempt: Attempt,
    },
    /// The fast route is gone and the runtime is going on without it.
    ManualRetryWithoutFast {
        /// What the provider said, if it said anything.
        diagnostic: Option<ModelFailureDiagnostic>,
    },
    /// Going on without the fast route worked.
    ManualRecoveredWithoutFast,
    /// The runtime has stopped trying.
    TerminalProviderError(PausedRecovery),
    /// Resuming would repeat something that already happened.
    Unsafe {
        /// Which half of the turn had already committed.
        reason: RouteRecoveryUnsafeReason,
        /// What the provider said, if it said anything.
        diagnostic: Option<ModelFailureDiagnostic>,
    },
    /// The provider refused the content.
    ContentFilter {
        /// What the provider said, if it said anything.
        diagnostic: Option<ModelFailureDiagnostic>,
    },
}

/// One turn's recovery state and the line that describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteRecoveryStatus {
    /// Where the turn stands.
    pub kind: RouteRecoveryKind,
    /// What is being asked of the person, which every kind can carry.
    pub required_action: ModelRecoveryRequiredAction,
}

impl RouteRecoveryStatus {
    /// Wraps a kind with nothing asked of the person.
    #[must_use]
    pub fn new(kind: RouteRecoveryKind) -> Self {
        Self {
            kind,
            required_action: ModelRecoveryRequiredAction::None,
        }
    }

    /// Wraps a kind with something asked of the person.
    #[must_use]
    pub fn requiring(kind: RouteRecoveryKind, required_action: ModelRecoveryRequiredAction) -> Self {
        Self { kind, required_action }
    }

    /// How the line should read.
    #[must_use]
    pub fn tone(&self) -> RouteRecoveryStatusTone {
        match self.kind {
            RouteRecoveryKind::AutoRecovered { .. } | RouteRecoveryKind::ManualRecoveredWithoutFast => {
                RouteRecoveryStatusTone::Success
            }
            RouteRecoveryKind::TerminalProviderError(_)
            | RouteRecoveryKind::Unsafe { .. }
            | RouteRecoveryKind::ContentFilter { .. } => RouteRecoveryStatusTone::Danger,
            RouteRecoveryKind::AutoRetry(_) | RouteRecoveryKind::ManualRetryWithoutFast { .. } => {
                RouteRecoveryStatusTone::Warning
            }
        }
    }

    /// Whether the turn came back.
    #[must_use]
    pub fn is_recovered(&self) -> bool {
        matches!(
            self.kind,
            RouteRecoveryKind::AutoRecovered { .. } | RouteRecoveryKind::ManualRecoveredWithoutFast
        )
    }

    /// The attempt this state is about, when it is about one.
    ///
    /// Both are the same "no number here" in disguise, so this returns `None` and the fallback
    /// has nothing left to do.
    #[must_use]
    pub fn reported_attempt(&self) -> Option<Attempt> {
        match &self.kind {
            RouteRecoveryKind::AutoRetry(progress) => Some(progress.attempt),
            RouteRecoveryKind::AutoRecovered { attempt } => Some(*attempt),
            RouteRecoveryKind::TerminalProviderError(paused) => Some(paused.attempt),
            RouteRecoveryKind::ManualRetryWithoutFast { .. }
            | RouteRecoveryKind::ManualRecoveredWithoutFast
            | RouteRecoveryKind::Unsafe { .. }
            | RouteRecoveryKind::ContentFilter { .. } => None,
        }
    }

    /// The single line shown in place of the stream that stopped.
    ///
    #[must_use]
    pub fn label(&self) -> String {
        match &self.kind {
            RouteRecoveryKind::AutoRetry(progress) => retry_label(progress),
            RouteRecoveryKind::AutoRecovered { attempt } => {
                if attempt.number() > 0 {
                    format!("{RECOVERED} recovered{SEPARATOR}attempt {}", attempt.number())
                } else {
                    format!("{RECOVERED} recovered")
                }
            }
            RouteRecoveryKind::ManualRetryWithoutFast { diagnostic } => line(
                WARNING,
                &[
                    Some("Provider route unavailable"),
                    text_of(diagnostic),
                    Some("continuing without Fast"),
                ],
            ),
            RouteRecoveryKind::ManualRecoveredWithoutFast => {
                format!("{RECOVERED} recovered{SEPARATOR}Fast disabled")
            }
            RouteRecoveryKind::TerminalProviderError(paused) => {
                if self.required_action == ModelRecoveryRequiredAction::SurfaceStall {
                    surface_stall_label(Some(paused.cause), &paused.diagnostic)
                } else {
                    paused_label(paused)
                }
            }
            RouteRecoveryKind::Unsafe {
                reason: RouteRecoveryUnsafeReason::AssistantOutput,
                diagnostic,
            } => failure_label(diagnostic, "Response interrupted", "partial output preserved"),
            RouteRecoveryKind::Unsafe {
                reason: RouteRecoveryUnsafeReason::ToolStart,
                diagnostic,
            } => failure_label(diagnostic, "Tool state needs review", "context preserved"),
            RouteRecoveryKind::ContentFilter { diagnostic } => failure_label(diagnostic, "blocked", "content filter"),
        }
    }
}

/// Joins the segments that are present behind a leading sign.
///
/// Writing it once is what keeps the separator from drifting between fifteen format strings.
fn line(sign: &str, segments: &[Option<&str>]) -> String {
    let mut label = String::from(sign);
    let mut leading = " ";
    for segment in segments.iter().flatten() {
        label.push_str(leading);
        label.push_str(segment);
        leading = SEPARATOR;
    }
    label
}

/// Borrows a diagnostic's text as an optional segment.
fn text_of(diagnostic: &Option<ModelFailureDiagnostic>) -> Option<&str> {
    diagnostic.as_ref().map(ModelFailureDiagnostic::as_str)
}

/// The line for a retry that runtime is still working through.
fn retry_label(progress: &RetryProgress) -> String {
    let cause = match progress.cause {
        ModelRecoveryCause::NetworkInterrupted => "Network interrupted",
        ModelRecoveryCause::ConnectivityLost => "Connection lost",
        ModelRecoveryCause::ResponseInterrupted => "Response ended early",
        ModelRecoveryCause::ResponseMalformed => "Malformed response",
        ModelRecoveryCause::ProviderStreamTimeout => "Gateway stream timed out",
        ModelRecoveryCause::ProviderUnavailable => "Provider unavailable",
        ModelRecoveryCause::RateLimited => "Rate limited",
        ModelRecoveryCause::SystemResumed => "Mac woke from sleep",
        ModelRecoveryCause::Authentication => "Authentication refreshed",
        ModelRecoveryCause::RequestLimitReached => "Provider request limit reached",
        ModelRecoveryCause::CompactionPrepared => "Compaction prepared",
    };
    let action = match progress.action {
        ModelRecoveryAction::RetryingRequest => "retrying request",
        ModelRecoveryAction::ContinuingResponse => "restarting response",
        ModelRecoveryAction::RegeneratingTool => "regenerating unstarted tool",
        ModelRecoveryAction::ContinuingAfterTool => "continuing after confirmed tool",
        ModelRecoveryAction::DeliveringResponse => "delivering saved response",
        ModelRecoveryAction::ReconcilingTool => "checking uncertain tool state",
        ModelRecoveryAction::WaitingForConnectivity => "waiting for connection",
        ModelRecoveryAction::CheckingLiveness => "checking liveness",
        ModelRecoveryAction::Paused => "recovery paused",
    };

    if matches!(
        progress.action,
        ModelRecoveryAction::WaitingForConnectivity | ModelRecoveryAction::CheckingLiveness
    ) {
        let seconds = progress.delay.as_secs();
        if seconds > 0 {
            return line(WARNING, &[Some(cause), Some(action), Some(&format!("{seconds}s"))]);
        }
        return line(WARNING, &[Some(cause), Some(action)]);
    }

    let seconds = progress.delay.as_secs();
    let next = if seconds > 0 {
        format!("{action} in {seconds}s")
    } else {
        action.to_owned()
    };

    line(WARNING, &[Some(cause), text_of(&progress.diagnostic), Some(&next)])
}

/// The line for a failure the runtime has stopped working on.
fn failure_label(diagnostic: &Option<ModelFailureDiagnostic>, cause: &str, action: &str) -> String {
    line(WARNING, &[Some(cause), text_of(diagnostic), Some(action)])
}

/// The line for a route the runtime has given up on for now.
///
/// Three causes read as something other than exhaustion and say so. The rest
/// report the count they stopped at. Note that a paused authentication failure
/// is "expired" where a retried one is "refreshed": by the time recovery stops,
/// refreshing is what did not work.
fn paused_cause_display_name(cause: ModelRecoveryCause) -> &'static str {
    match cause {
        ModelRecoveryCause::NetworkInterrupted => "Network interrupted",
        ModelRecoveryCause::ConnectivityLost => "Connection lost",
        ModelRecoveryCause::ResponseInterrupted => "Response ended early",
        ModelRecoveryCause::ResponseMalformed => "Malformed response",
        ModelRecoveryCause::ProviderStreamTimeout => "Gateway stream timed out",
        ModelRecoveryCause::ProviderUnavailable => "Provider unavailable",
        ModelRecoveryCause::RateLimited => "Rate limited",
        ModelRecoveryCause::SystemResumed => "Mac woke from sleep",
        ModelRecoveryCause::Authentication => "Authentication expired",
        ModelRecoveryCause::RequestLimitReached => "Provider request limit reached",
        ModelRecoveryCause::CompactionPrepared => "Saved compaction",
    }
}

fn paused_label(paused: &PausedRecovery) -> String {
    let attempt = paused.attempt;
    let diagnostic = text_of(&paused.diagnostic);
    let counted = format!("attempt {}", attempt.number());

    match paused.cause {
        ModelRecoveryCause::RateLimited if attempt.has_attempts_left() => line(
            WARNING,
            &[
                Some("Rate limited"),
                diagnostic,
                Some("server requested a longer wait"),
                Some("recovery paused"),
                Some(&counted),
            ],
        ),
        ModelRecoveryCause::SystemResumed if attempt.has_attempts_left() => line(
            WARNING,
            &[
                Some("Mac woke from sleep"),
                diagnostic,
                Some("connection still unavailable"),
                Some("recovery paused"),
                Some(&counted),
            ],
        ),
        ModelRecoveryCause::ProviderStreamTimeout => line(
            WARNING,
            &[
                Some("Gateway stream timed out"),
                diagnostic,
                Some("automatic retry paused"),
                Some(&counted),
            ],
        ),
        ModelRecoveryCause::RequestLimitReached => {
            let limit = format!("{attempt} provider-request safety limit reached");
            line(WARNING, &[Some("Response paused"), diagnostic, Some(&limit)])
        }
        ModelRecoveryCause::NetworkInterrupted => {
            exhausted_label(diagnostic, "Network interrupted", attempt, paused.action)
        }
        ModelRecoveryCause::ConnectivityLost => exhausted_label(diagnostic, "Connection lost", attempt, paused.action),
        ModelRecoveryCause::ResponseInterrupted => {
            exhausted_label(diagnostic, "Response ended early", attempt, paused.action)
        }
        ModelRecoveryCause::ResponseMalformed => {
            exhausted_label(diagnostic, "Malformed response", attempt, paused.action)
        }
        ModelRecoveryCause::ProviderUnavailable => {
            exhausted_label(diagnostic, "Provider unavailable", attempt, paused.action)
        }
        ModelRecoveryCause::RateLimited => exhausted_label(diagnostic, "Rate limited", attempt, paused.action),
        ModelRecoveryCause::SystemResumed => exhausted_label(diagnostic, "Mac woke from sleep", attempt, paused.action),
        ModelRecoveryCause::Authentication => {
            exhausted_label(diagnostic, "Authentication expired", attempt, paused.action)
        }
        ModelRecoveryCause::CompactionPrepared => {
            exhausted_label(diagnostic, "Compaction prepared", attempt, paused.action)
        }
    }
}

/// The line for a cause that simply ran out of attempts.
fn exhausted_label(
    diagnostic: Option<&str>,
    name: &str,
    attempt: Attempt,
    action: Option<ModelRecoveryAction>,
) -> String {
    let state_text = if action == Some(ModelRecoveryAction::Paused) {
        "recovery paused"
    } else {
        "stopped"
    };
    let plural = if attempt.number() == 1 { "" } else { "s" };
    let spent = format!("{state_text} after {} attempt{plural}", attempt.number());
    line(WARNING, &[Some(name), diagnostic, Some(&spent)])
}

/// The line for a terminal stall surfaced instead of an endless restart loop.
#[must_use]
pub fn surface_stall_label(cause: Option<ModelRecoveryCause>, diagnostic: &Option<ModelFailureDiagnostic>) -> String {
    let cause_text = cause.map(paused_cause_display_name).unwrap_or("Response failed");
    if let Some(text) = text_of(diagnostic) {
        line(
            WARNING,
            &[
                Some(cause_text),
                Some(text),
                Some("kept failing at the same point"),
                Some("stopped"),
            ],
        )
    } else {
        line(
            WARNING,
            &[
                Some(cause_text),
                Some("kept failing at the same point"),
                Some("stopped"),
            ],
        )
    }
}

#[cfg(test)]
mod tests;
