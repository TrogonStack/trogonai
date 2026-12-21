//! Bounded observation of evidence produced by tool steps.

use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::time::Duration;

use sha2::{Digest, Sha256};
use trogonai_harness_host::Clock;
use trogonai_harness_tools::shell::{ShellEvidence, ShellSessionId};
use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind};
use trogonai_harness_types::{ArtifactHandle, CommittedFileContent, ContentHash, ToolCall, ToolName, ToolResultMemory};

/// Consecutive tool rounds allowed without new observable evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StalledRoundLimit(NonZeroUsize);

impl StalledRoundLimit {
    /// A positive stalled-round allowance.
    #[must_use]
    pub const fn new(rounds: NonZeroUsize) -> Self {
        Self(rounds)
    }

    /// The configured allowance.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0.get()
    }

    /// How many stalled rounds the model is warned after: half the allowance,
    /// which leaves it as many rounds to change course.
    const fn warning_round(self) -> usize {
        self.get().div_ceil(2)
    }
}

/// Distinct evidence identities the observer remembers, forgetting the least recently seen first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgressEvidenceCapacity(NonZeroUsize);

impl ProgressEvidenceCapacity {
    /// A positive evidence tracking budget.
    #[must_use]
    pub const fn new(entries: NonZeroUsize) -> Self {
        Self(entries)
    }

    /// The configured budget.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0.get()
    }
}

/// How long tool steps may keep observing a running operation that reports nothing new.
///
/// Watching a long command is legitimate work that produces no new evidence
/// between its own milestones, so it is bounded by time rather than by rounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveWaitLimit(Duration);

impl LiveWaitLimit {
    /// Long enough for a slow build or test suite to finish.
    pub const DEFAULT: Self = Self(Duration::from_secs(30 * 60));

    /// A wait bounded by `duration`.
    #[must_use]
    pub const fn new(duration: Duration) -> Self {
        Self(duration)
    }

    /// How long a quiet operation may be waited on.
    #[must_use]
    pub const fn duration(self) -> Duration {
        self.0
    }

    fn has_passed(self, waited: Duration) -> bool {
        waited >= self.0
    }
}

impl std::fmt::Display for LiveWaitLimit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let seconds = self.0.as_secs();
        if seconds >= 60 && seconds.is_multiple_of(60) {
            write!(formatter, "{} minutes", seconds / 60)
        } else {
            write!(formatter, "{seconds} seconds")
        }
    }
}

/// Independent bounds on repeated work and its evidence tracking memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolProgressPolicy {
    warn_on_stall: bool,
    stalled_rounds: StalledRoundLimit,
    evidence_capacity: ProgressEvidenceCapacity,
    live_wait: LiveWaitLimit,
}

impl ToolProgressPolicy {
    /// Bounded observation even when the global step budget is unbounded.
    pub const DEFAULT: Self = Self {
        warn_on_stall: true,
        stalled_rounds: StalledRoundLimit::new(NonZeroUsize::new(8).expect("positive limit")),
        evidence_capacity: ProgressEvidenceCapacity::new(NonZeroUsize::new(256).expect("positive capacity")),
        live_wait: LiveWaitLimit::DEFAULT,
    };

    /// Changes only the consecutive stalled-round allowance.
    #[must_use]
    pub const fn with_stall_limit(mut self, limit: StalledRoundLimit) -> Self {
        self.stalled_rounds = limit;
        self
    }

    /// Keep detecting stalls without adding a message to the conversation.
    #[must_use]
    pub const fn without_stall_reminder(mut self) -> Self {
        self.warn_on_stall = false;
        self
    }

    /// Changes only the retained evidence budget.
    #[must_use]
    pub const fn with_evidence_capacity(mut self, capacity: ProgressEvidenceCapacity) -> Self {
        self.evidence_capacity = capacity;
        self
    }

    /// Changes only how long a quiet running operation may be waited on.
    #[must_use]
    pub const fn with_live_wait_limit(mut self, limit: LiveWaitLimit) -> Self {
        self.live_wait = limit;
        self
    }

    /// How long a quiet running operation may be waited on.
    #[must_use]
    pub const fn live_wait_limit(self) -> LiveWaitLimit {
        self.live_wait
    }

    /// The consecutive stalled-round allowance.
    #[must_use]
    pub const fn stall_limit(self) -> StalledRoundLimit {
        self.stalled_rounds
    }

    /// The retained evidence budget.
    #[must_use]
    pub const fn evidence_capacity(self) -> ProgressEvidenceCapacity {
        self.evidence_capacity
    }
}

impl Default for ToolProgressPolicy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// An operation a tool reported as still running, which a later call can observe again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LiveOperation {
    Shell(Option<ShellSessionId>),
}

impl std::fmt::Display for LiveOperation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Shell(Some(session)) => write!(formatter, "shell session {session}"),
            Self::Shell(None) => formatter.write_str("a running shell command"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProgressEnding {
    NoNewObservableEvidence,
    LiveOperationWaitExceeded {
        operation: LiveOperation,
        limit: LiveWaitLimit,
    },
}

impl ProgressEnding {
    pub(crate) fn notice(&self) -> String {
        match self {
            Self::NoNewObservableEvidence => {
                "Stopped after repeated tool steps produced no new observable evidence. Review the completed work before continuing.".to_owned()
            }
            Self::LiveOperationWaitExceeded { operation, limit } => format!(
                "Stopped waiting on {operation}, which reported no new output for {limit}. It may still be running; check on it or stop it before continuing."
            ),
        }
    }
}

/// The model's one warning that its steps keep repeating, before they end the turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StallWarning {
    stalled: usize,
    remaining: usize,
}

impl StallWarning {
    /// The note the model reads in the user turn, naming what it last called.
    pub(crate) fn note(self, called: &[&ToolName]) -> ContextNote {
        let Self { stalled, remaining } = self;
        let names = called.iter().map(|name| name.as_str()).collect::<Vec<_>>().join(", ");
        let latest = if names.is_empty() {
            String::new()
        } else {
            format!(" (most recently {names})")
        };
        ContextNote {
            kind: ContextNoteKind::RuntimeGuidance,
            sources: Vec::new(),
            text: format!(
                "Your last {stalled} tool steps only repeated calls{latest} whose results you already have. If the next {remaining} repeat them too, this turn ends without an answer. Do not repeat those calls: work from the results above, make a call you have not made yet, or finish with your answer."
            ),
        }
    }
}

impl std::fmt::Display for StallWarning {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "stalled_rounds={} remaining_rounds={}",
            self.stalled, self.remaining
        )
    }
}

/// One stretch of rounds without new evidence, and whether the model was told.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct StalledRounds {
    rounds: usize,
    warned: bool,
}

impl StalledRounds {
    const fn advanced(self) -> Self {
        Self {
            rounds: self.rounds.saturating_add(1),
            ..self
        }
    }

    const fn has_reached(self, limit: StalledRoundLimit) -> bool {
        self.rounds >= limit.get()
    }

    const fn warn(&mut self, limit: StalledRoundLimit) -> Option<StallWarning> {
        if self.warned || self.rounds < limit.warning_round() || self.has_reached(limit) {
            return None;
        }
        self.warned = true;
        Some(StallWarning {
            stalled: self.rounds,
            remaining: limit.get() - self.rounds,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EvidenceFingerprint(ContentHash);

fn field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update(u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_le_bytes());
    hasher.update(bytes);
}

#[expect(
    clippy::expect_used,
    reason = "retained tool evidence is plain data that always serializes"
)]
fn json_field(hasher: &mut Sha256, value: &impl serde::Serialize) {
    let mut value = serde_json::to_value(value).expect("retained tool evidence serializes");
    canonicalize_json(&mut value);
    field(
        hasher,
        &serde_json::to_vec(&value).expect("retained tool evidence serializes"),
    );
}

fn json_or_raw_field(hasher: &mut Sha256, text: &str) {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(value) => json_field(hasher, &value),
        Err(_) => field(hasher, text.as_bytes()),
    }
}

pub(crate) fn canonicalize_json(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            object.sort_keys();
            for value in object.values_mut() {
                canonicalize_json(value);
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                canonicalize_json(value);
            }
        }
        _ => {}
    }
}

fn snapshot_field(hasher: &mut Sha256, snapshot: Option<&CommittedFileContent>) {
    let identity = snapshot.map(|content| {
        let digest = match content {
            CommittedFileContent::Inline(text) => ContentHash::of(text.as_bytes()),
            CommittedFileContent::Spilled { digest, .. } => *digest,
        };
        (content.len(), digest)
    });
    json_field(hasher, &identity);
}

impl EvidenceFingerprint {
    #[cfg(test)]
    pub(crate) fn of(call: &ToolCall, failed: bool, output: &str, memory: Option<&ToolResultMemory>) -> Self {
        ToolObservation::of(call, failed, output, memory).into_evidence()
    }

    fn hashed(call: &ToolCall, failed: bool, output: ObservedOutput<'_>, memory: Option<&ToolResultMemory>) -> Self {
        let mut hasher = Sha256::new();
        field(&mut hasher, b"trogonai.tool-observable-evidence.v3");
        field(&mut hasher, call.name.as_str().as_bytes());
        json_or_raw_field(&mut hasher, &call.arguments_json);
        field(&mut hasher, &[u8::from(failed)]);
        match output {
            ObservedOutput::Shell(evidence) => {
                field(&mut hasher, b"shell");
                json_field(&mut hasher, evidence.content());
            }
            ObservedOutput::Text(text) => {
                field(&mut hasher, b"text");
                json_or_raw_field(&mut hasher, text);
            }
        }
        if let Some(memory) = memory {
            json_field(&mut hasher, &memory.coverage());
            json_field(&mut hasher, &memory.images());
            json_field(&mut hasher, &memory.output_fragments());
            if let Some(observations) = memory.observations() {
                json_field(&mut hasher, &observations.coverage);
                for path in &observations.touched_paths {
                    field(&mut hasher, path.as_os_str().as_encoded_bytes());
                }
                if let Some(read) = &observations.read {
                    field(&mut hasher, read.path.as_os_str().as_encoded_bytes());
                    field(&mut hasher, read.content_hash.as_bytes());
                }
            }
            if let Some(committed) = memory.committed_file() {
                json_field(
                    &mut hasher,
                    &(
                        &committed.path,
                        &committed.kind,
                        &committed.lines,
                        &committed.stat,
                        committed.truncated,
                    ),
                );
                snapshot_field(&mut hasher, committed.previous_content.as_ref());
                snapshot_field(&mut hasher, committed.after_content.as_ref());
            }
            json_field(&mut hasher, &memory.command_process());
            json_field(&mut hasher, &memory.terminal_action());
            if let Some(replay) = memory.command_output_replay() {
                let identity = replay.descriptor().map(|descriptor| {
                    let handle = ArtifactHandle::new(
                        descriptor.handle.clone(),
                        trogonai_harness_tooling::command_replay::SPOOL_SUFFIX,
                    )
                    .ok();
                    (
                        descriptor.framed_bytes,
                        handle.and_then(|handle| handle.digest_hex().map(str::to_owned)),
                    )
                });
                json_field(&mut hasher, &identity);
            }
        }
        Self(ContentHash::from_bytes(hasher.finalize().into()))
    }
}

enum ObservedOutput<'a> {
    Shell(&'a ShellEvidence),
    Text(&'a str),
}

/// One tool result as progress tracking sees it.
///
/// A result that reports a still-running operation is pending: observing it
/// again unchanged is waiting, which is bounded by time, not a repeated
/// result, which is bounded by rounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ToolObservation {
    Settled(EvidenceFingerprint),
    Pending {
        evidence: EvidenceFingerprint,
        operation: LiveOperation,
    },
}

impl ToolObservation {
    pub(crate) fn of(call: &ToolCall, failed: bool, output: &str, memory: Option<&ToolResultMemory>) -> Self {
        let shell = trogonai_harness_types::command_tool::is_shell_tool(call.name.as_str())
            .then(|| ShellEvidence::parse(output))
            .flatten();
        let Some(shell) = shell else {
            return Self::Settled(EvidenceFingerprint::hashed(
                call,
                failed,
                ObservedOutput::Text(output),
                memory,
            ));
        };
        let evidence = EvidenceFingerprint::hashed(call, failed, ObservedOutput::Shell(&shell), memory);
        if shell.is_running() {
            Self::Pending {
                evidence,
                operation: LiveOperation::Shell(shell.session().cloned()),
            }
        } else {
            Self::Settled(evidence)
        }
    }

    #[cfg(test)]
    fn into_evidence(self) -> EvidenceFingerprint {
        match self {
            Self::Settled(evidence) | Self::Pending { evidence, .. } => evidence,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RoundFingerprint(ContentHash);

#[derive(Debug, Default)]
struct StepObservations {
    identity: Option<Sha256>,
    results: usize,
    new_evidence: bool,
    pending: Option<LiveOperation>,
}

impl StepObservations {
    fn round(self) -> Option<RoundFingerprint> {
        let identity = self.identity?;
        let mut hasher = Sha256::new();
        field(&mut hasher, b"trogonai.tool-round-evidence.v1");
        hasher.update(u64::try_from(self.results).unwrap_or(u64::MAX).to_le_bytes());
        hasher.update(identity.finalize());
        Some(RoundFingerprint(ContentHash::from_bytes(hasher.finalize().into())))
    }
}

#[derive(Debug)]
struct LiveWait {
    operation: LiveOperation,
    started: Duration,
    waited: Duration,
}

fn remember<T: PartialEq>(seen: &mut VecDeque<T>, capacity: ProgressEvidenceCapacity, item: T) -> bool {
    if let Some(position) = seen.iter().position(|known| *known == item) {
        if let Some(known) = seen.remove(position) {
            seen.push_back(known);
        }
        return false;
    }
    if seen.len() == capacity.get() {
        seen.pop_front();
    }
    seen.push_back(item);
    true
}

#[derive(Debug)]
pub(crate) struct ToolProgress {
    policy: ToolProgressPolicy,
    recent: VecDeque<EvidenceFingerprint>,
    recent_rounds: VecDeque<RoundFingerprint>,
    step: StepObservations,
    stalled_rounds: StalledRounds,
    wait: Option<LiveWait>,
}

impl Default for ToolProgress {
    fn default() -> Self {
        Self::new(ToolProgressPolicy::default())
    }
}

impl ToolProgress {
    pub(crate) const fn new(policy: ToolProgressPolicy) -> Self {
        Self {
            policy,
            recent: VecDeque::new(),
            recent_rounds: VecDeque::new(),
            step: StepObservations {
                identity: None,
                results: 0,
                new_evidence: false,
                pending: None,
            },
            stalled_rounds: StalledRounds {
                rounds: 0,
                warned: false,
            },
            wait: None,
        }
    }

    pub(crate) fn observe(&mut self, observation: ToolObservation) {
        let evidence = match observation {
            ToolObservation::Settled(evidence) => evidence,
            ToolObservation::Pending { evidence, operation } => {
                self.step.pending.get_or_insert(operation);
                evidence
            }
        };
        field(
            self.step.identity.get_or_insert_with(Sha256::new),
            evidence.0.as_bytes(),
        );
        self.step.results += 1;
        if remember(&mut self.recent, self.policy.evidence_capacity(), evidence) {
            self.step.new_evidence = true;
        }
    }

    pub(crate) fn accept_steering(&mut self) {
        self.stalled_rounds = StalledRounds::default();
        self.wait = None;
    }

    pub(crate) fn finish_step(&mut self, clock: &dyn Clock) {
        let step = std::mem::take(&mut self.step);
        let pending = step.pending.clone();
        let new_evidence = step.new_evidence;
        let new_round = step
            .round()
            .is_some_and(|round| remember(&mut self.recent_rounds, self.policy.evidence_capacity(), round));
        if new_evidence && new_round {
            self.stalled_rounds = StalledRounds::default();
            self.wait = None;
            return;
        }
        let Some(operation) = pending else {
            self.stalled_rounds = self.stalled_rounds.advanced();
            self.wait = None;
            return;
        };
        let now = clock.elapsed();
        let started = match self.wait.take() {
            Some(wait) if wait.operation == operation => wait.started,
            _ => now,
        };
        self.wait = Some(LiveWait {
            operation,
            started,
            waited: now.saturating_sub(started),
        });
    }

    /// The warning this stretch of stalled rounds owes the model, given once.
    pub(crate) const fn take_warning(&mut self) -> Option<StallWarning> {
        if !self.policy.warn_on_stall {
            return None;
        }
        self.stalled_rounds.warn(self.policy.stall_limit())
    }

    pub(crate) fn ending(&self) -> Option<ProgressEnding> {
        if self.stalled_rounds.has_reached(self.policy.stall_limit()) {
            return Some(ProgressEnding::NoNewObservableEvidence);
        }
        let limit = self.policy.live_wait_limit();
        self.wait
            .as_ref()
            .filter(|wait| limit.has_passed(wait.waited))
            .map(|wait| ProgressEnding::LiveOperationWaitExceeded {
                operation: wait.operation.clone(),
                limit,
            })
    }
}

#[cfg(test)]
#[path = "tool_progress_tests.rs"]
mod tests;
