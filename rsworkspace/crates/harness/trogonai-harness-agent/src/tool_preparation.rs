//! Classifying one ready tool call before anybody acts on it.
//!
//! What comes back for a call that is going to be tried is the list of entries
//! it is about, so the turn can gather context for them once rather than
//! discovering them again at the permission boundary.

use async_trait::async_trait;
use trogonai_harness_contracts::{ObservedEntry, TargetEntries, TargetEntryKind, Tool};
use trogonai_harness_host::CancelToken;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::target::{CallTargets, TargetResolver, TargetRole};
use trogonai_harness_tooling::{CallJudgement, prepare_file_mutation_call, run_command_context};
use trogonai_harness_types::chat::{ArgumentIntegrity, Provenance};
use trogonai_harness_types::{ToolCall, ToolName};

use crate::repeated_reads::DuplicateReadPolicy;

/// One entry a call is about.
///
/// The path is the resolved one the permission boundary would be asked about, not the one the
/// model wrote, because that is the entry the context would have to carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicableTarget {
    /// Where the entry is.
    pub path: String,
    /// What sort of entry it is.
    pub kind: TargetEntryKind,
}

/// Whether a classified call is over because it succeeded or because it failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolStatus {
    /// The call did what it was for without being run.
    Success,
    /// The call is over and did not do what it was for.
    #[default]
    Failure,
}

/// Terminal output a loop's own classifier produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallbackTerminal {
    /// What the model is told.
    pub model_output: String,
    /// How the call ended.
    pub status: ToolStatus,
}

impl CallbackTerminal {
    /// A terminal the model is told about, which failed.
    #[must_use]
    pub fn failed(model_output: impl Into<String>) -> Self {
        Self {
            model_output: model_output.into(),
            status: ToolStatus::Failure,
        }
    }

    /// A terminal the model is told about, which counts as done.
    #[must_use]
    pub fn succeeded(model_output: impl Into<String>) -> Self {
        Self {
            model_output: model_output.into(),
            status: ToolStatus::Success,
        }
    }
}

/// Why a call is over before anything was decided about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalKind {
    /// The call was already made and nothing would change by making it again.
    IdempotentSkip,
    /// The arguments do not describe anything this tool can do.
    ValidationFailure,
    /// The tool cannot run here.
    AvailabilityFailure,
    /// Nothing answers to the name.
    Unsupported,
    /// The loop had already decided to stop.
    StopPolicy,
    /// The call is a change to a file that could not be read as one.
    FileMutationFailure,
}

/// A call that is over before permission, presentation, or execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    /// Why it is over.
    pub kind: TerminalKind,
    /// What the model is told, when this classification already knows.
    ///
    /// [`None`] for [`TerminalKind::Unsupported`] alone, exactly as in the
    /// reference: each loop words an unsupported call its own way, and wording
    /// it here would change what the model reads.
    pub model_output: Option<String>,
    /// How the call ended.
    pub status: ToolStatus,
}

impl TerminalKind {
    /// The name this kind is traced under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::IdempotentSkip => "idempotent_skip",
            Self::ValidationFailure => "validation_failure",
            Self::AvailabilityFailure => "availability_failure",
            Self::Unsupported => "unsupported",
            Self::StopPolicy => "stop_policy",
            Self::FileMutationFailure => "file_mutation_failure",
        }
    }
}

pub(crate) use crate::constants::BLOCKED;
use crate::constants::PREFLIGHT_FAILED;

/// How the feed closes a call the classification already ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalClose {
    /// As a call that ran, with the outcome the classification gave it.
    AsRun,
    /// As a call that ran and failed.
    AsFailed,
    /// As a call a rule refused, which is never shown as having run.
    AsBlocked,
}

impl TerminalClose {
    /// What a refused row is labelled, when it is one.
    #[must_use]
    pub const fn denial_label(self) -> Option<&'static str> {
        match self {
            Self::AsBlocked => Some(BLOCKED),
            Self::AsRun | Self::AsFailed => None,
        }
    }
}

/// Whether a call the classification ended is shown before it is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowOpening {
    /// It is closed without ever having been shown.
    Never,
    /// It is shown first, whatever the tool would rather do.
    Always,
    /// It is shown unless the tool holds its own row back until permission.
    UnlessHeldBack,
}

/// What the step remembers about a call the classification ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalMemory {
    /// Nothing is remembered; the call is only reported.
    Unrecorded,
    /// The outcome is remembered as it stands.
    Recorded,
    /// The outcome is remembered under the status the body itself reads as.
    RecordedAsTheBodyReads,
}

/// Everything the turn does with a call its classification already ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSettlement {
    /// How the feed closes the call.
    pub close: TerminalClose,
    /// Whether the call is shown before it is closed.
    pub opening: RowOpening,
    /// What the row says the trouble was, when it says anything.
    pub status_detail: Option<&'static str>,
    /// Whether the refusal is recorded against the tool.
    pub records_rejection: bool,
    /// Whether the same bad arguments coming back a second time is watched for.
    pub observes_validation: bool,
    /// What the step remembers about the outcome.
    pub memory: TerminalMemory,
}

impl TerminalSettlement {
    /// How a call ended this way is settled.
    #[must_use]
    pub const fn of(kind: TerminalKind) -> Self {
        let base = Self {
            close: TerminalClose::AsFailed,
            opening: RowOpening::Never,
            status_detail: None,
            records_rejection: false,
            observes_validation: false,
            memory: TerminalMemory::Unrecorded,
        };
        match kind {
            TerminalKind::IdempotentSkip => Self {
                close: TerminalClose::AsRun,
                memory: TerminalMemory::Recorded,
                ..base
            },
            TerminalKind::ValidationFailure => Self {
                records_rejection: true,
                observes_validation: true,
                ..base
            },
            TerminalKind::AvailabilityFailure => Self {
                records_rejection: true,
                ..base
            },
            TerminalKind::StopPolicy => Self {
                close: TerminalClose::AsBlocked,
                opening: RowOpening::UnlessHeldBack,
                ..base
            },
            TerminalKind::FileMutationFailure => Self {
                opening: RowOpening::Always,
                status_detail: Some(PREFLIGHT_FAILED),
                records_rejection: true,
                ..base
            },
            TerminalKind::Unsupported => Self {
                records_rejection: true,
                memory: TerminalMemory::RecordedAsTheBodyReads,
                ..base
            },
        }
    }

    /// Whether this call counts against the step's running error count.
    ///
    /// Only a call closed as one that ran can avoid counting, and only when
    /// neither its outcome nor its body reads as a failure.
    #[must_use]
    pub const fn counts_as_error(self, status: ToolStatus, body_reads_as_error: bool) -> bool {
        match self.close {
            TerminalClose::AsRun => matches!(status, ToolStatus::Failure) || body_reads_as_error,
            TerminalClose::AsFailed | TerminalClose::AsBlocked => true,
        }
    }
}

/// What sort of call is going to be tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    /// A tool this build has.
    Registered,
    /// A tool the model was told about, which arrived over a protocol.
    AdvertisedDynamic,
    /// A tool nothing advertises, which a live runtime says it will accept.
    DeferredDynamic,
    /// The entries could not be settled, so whatever the loop did before this
    /// existed has to settle them.
    LegacyTargetResolution,
}

/// One call that is going to be tried, and the entries it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// What sort of call it is.
    pub kind: CandidateKind,
    /// The entries it names, resolved.
    pub applicable_targets: Vec<ApplicableTarget>,
}

impl Candidate {
    /// A candidate that names no entries.
    #[must_use]
    pub const fn of(kind: CandidateKind) -> Self {
        Self {
            kind,
            applicable_targets: Vec::new(),
        }
    }
}

/// What one ready call turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preparation {
    /// It is already over.
    Terminal(Terminal),
    /// It is going to be tried.
    Candidate(Candidate),
}

/// Why a classifier could not answer.
///
/// One arm says the same thing and says what happened.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ClassifierError(pub String);

/// Why a call could not be classified.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrepareError {
    /// The call is not one of the calls this answers about: the provider
    /// already ran it, or its arguments never parsed.
    #[error("this call is not a ready local call")]
    NotLifecycleReady,
    /// The turn ended while the call was being classified.
    #[error("the turn ended before the call was classified")]
    Cancelled,
    /// A classifier the loop supplied could not answer.
    #[error(transparent)]
    Classifier(#[from] ClassifierError),
}

/// The questions only the surrounding loop can answer about a call.
#[async_trait(?Send)]
pub trait CallClassifier {
    /// The duplicate-read policy for this call.
    ///
    /// The default preserves the existing behavior and lets an idempotent classifier skip a call
    /// it has already seen. A host that cannot prove a read is safe to replay can disable that
    /// skip and leave the call to run normally.
    fn duplicate_read_policy(&self, _call: &ToolCall) -> DuplicateReadPolicy {
        DuplicateReadPolicy::DEFAULT
    }

    /// Whether this call was already made and would change nothing.
    async fn idempotent(&self, call: &ToolCall) -> Result<Option<CallbackTerminal>, ClassifierError> {
        let _ = call;
        Ok(None)
    }

    /// Whether the arguments describe something the tool can do.
    async fn validation(&self, call: &ToolCall) -> Result<Option<CallbackTerminal>, ClassifierError> {
        let _ = call;
        Ok(None)
    }

    /// Whether the tool can run at all here.
    async fn availability(&self, call: &ToolCall) -> Result<Option<CallbackTerminal>, ClassifierError> {
        let _ = call;
        Ok(None)
    }

    /// Whether the loop had already decided to stop.
    async fn stop_policy(&self, call: &ToolCall) -> Result<Option<CallbackTerminal>, ClassifierError> {
        let _ = call;
        Ok(None)
    }

    /// Whether a name nothing is registered under is one a live runtime accepts.
    ///
    /// Asked only when nothing answers to the name and nothing advertises it.
    async fn deferred_dynamic(&self, call: &ToolCall) -> Result<bool, ClassifierError> {
        let _ = call;
        Ok(false)
    }
}

/// A loop that classifies nothing and lets every call through.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoClassification;

impl CallClassifier for NoClassification {}

/// Everything classifying a call needs from its surroundings.
///
/// The workspace is not a field: it is the one the calls are judged against,
/// which [`CallJudgement`] already carries, and a second copy could disagree
/// with it.
///
/// Copy so a step can hand a caller a fresher `advertised_dynamic` than the
/// one the turn was built with, without disturbing anything else in it.
#[derive(Clone, Copy)]
pub struct PreparationConfig<'a> {
    /// What the call is judged against.
    pub judgement: &'a CallJudgement<'a>,
    /// How a change to a file is read and resolved.
    pub mutations: &'a FileTargetPreparer,
    /// The names the model was told about that nothing here is registered under.
    pub advertised_dynamic: &'a [ToolName],
    /// Whether the turn is still running.
    pub cancel: &'a CancelToken,
    /// The questions the loop answers.
    pub classifiers: &'a dyn CallClassifier,
}

/// Classifies one ready call without deciding, showing, or running anything.
///
/// # Errors
///
/// Returns [`PrepareError`] when the call is not a ready local call, when the
/// turn ended while it was being classified, or when a classifier could not
/// answer.
pub async fn prepare_ready_call(call: &ToolCall, config: &PreparationConfig<'_>) -> Result<Preparation, PrepareError> {
    if call.provenance != Provenance::Local || call.argument_integrity() != ArgumentIntegrity::Valid {
        return Err(PrepareError::NotLifecycleReady);
    }
    cancelled(config)?;

    let Some(tool) = config.judgement.registry.get(&call.name).cloned() else {
        return unregistered(call, config).await;
    };

    let duplicate_read_policy = config.classifiers.duplicate_read_policy(call);
    let idempotent = if duplicate_read_policy.allows_idempotent_skip() {
        config.classifiers.idempotent(call).await?
    } else {
        None
    };
    for (kind, answer) in [
        (TerminalKind::IdempotentSkip, idempotent),
        (
            TerminalKind::ValidationFailure,
            config.classifiers.validation(call).await?,
        ),
        (
            TerminalKind::AvailabilityFailure,
            config.classifiers.availability(call).await?,
        ),
        (TerminalKind::StopPolicy, config.classifiers.stop_policy(call).await?),
    ] {
        if let Some(terminal) = answer {
            cancelled(config)?;
            return Ok(Preparation::Terminal(from_callback(kind, terminal)));
        }
    }

    let targets = if tool.file_mutation().is_some() {
        match mutation_targets(call, config).await {
            Ok(targets) => targets,
            Err(terminal) => {
                cancelled(config)?;
                return Ok(Preparation::Terminal(terminal));
            }
        }
    } else {
        match registered_targets(call, tool.as_ref(), config).await {
            RegisteredTargets::Prepared(targets) => targets,
            RegisteredTargets::Legacy => {
                return Ok(Preparation::Candidate(Candidate::of(
                    CandidateKind::LegacyTargetResolution,
                )));
            }
        }
    };
    cancelled(config)?;

    Ok(Preparation::Candidate(Candidate {
        kind: CandidateKind::Registered,
        applicable_targets: targets,
    }))
}

/// What a call to a name nothing is registered under turns out to be.
///
/// A name the model was told about is still classified, because the loop can
/// answer for it even though nothing local can run it. A name nobody has heard
/// of is only a candidate if a live runtime says so.
async fn unregistered(call: &ToolCall, config: &PreparationConfig<'_>) -> Result<Preparation, PrepareError> {
    if config.advertised_dynamic.contains(&call.name) {
        for (kind, answer) in [
            (
                TerminalKind::ValidationFailure,
                config.classifiers.validation(call).await?,
            ),
            (
                TerminalKind::AvailabilityFailure,
                config.classifiers.availability(call).await?,
            ),
            (TerminalKind::StopPolicy, config.classifiers.stop_policy(call).await?),
        ] {
            if let Some(terminal) = answer {
                cancelled(config)?;
                return Ok(Preparation::Terminal(from_callback(kind, terminal)));
            }
        }
        return Ok(Preparation::Candidate(Candidate::of(CandidateKind::AdvertisedDynamic)));
    }
    if config.classifiers.deferred_dynamic(call).await? {
        return Ok(Preparation::Candidate(Candidate::of(CandidateKind::DeferredDynamic)));
    }
    Ok(Preparation::Terminal(Terminal {
        kind: TerminalKind::Unsupported,
        model_output: None,
        status: ToolStatus::Failure,
    }))
}

/// The entry a change to a file is aimed at.
///
/// The failure is a terminal rather than an error because the model can act on
/// it: it names a file, and the text says what was wrong with the way it named
/// it.
async fn mutation_targets(call: &ToolCall, config: &PreparationConfig<'_>) -> Result<Vec<ApplicableTarget>, Terminal> {
    match prepare_file_mutation_call(
        config.judgement.registry,
        config.mutations,
        config.judgement.command.workspace_root,
        call,
    )
    .await
    {
        Ok(prepared) => Ok(vec![ApplicableTarget {
            path: prepared.target_path().to_owned(),
            kind: TargetEntryKind::File,
        }]),
        Err(failure) => Err(Terminal {
            kind: TerminalKind::FileMutationFailure,
            model_output: Some(failure.to_string()),
            status: ToolStatus::Failure,
        }),
    }
}

/// What projecting a registered call's entries came to.
enum RegisteredTargets {
    /// The entries, which may be none.
    Prepared(Vec<ApplicableTarget>),
    /// Nothing could be proven, so the loop keeps whatever path it had.
    Legacy,
}

/// The entries a registered call is about.
///
/// A call that spends command authority is about the directory the command
/// would run in, whatever else its arguments name. Everything else is about the
/// paths it resolved to, and what sort of entry those are is the tool's own
/// answer.
async fn registered_targets(call: &ToolCall, tool: &dyn Tool, config: &PreparationConfig<'_>) -> RegisteredTargets {
    let Ok(arguments) = serde_json::from_str::<serde_json::Value>(&call.arguments_json) else {
        return RegisteredTargets::Legacy;
    };

    if tool.uses_command_authority(&arguments) {
        let Ok(context) = run_command_context(
            config.judgement.registry,
            &call.name,
            &arguments,
            config.judgement.command,
        )
        .await
        else {
            return RegisteredTargets::Legacy;
        };
        return RegisteredTargets::Prepared(vec![ApplicableTarget {
            path: context.resolved_cwd,
            kind: TargetEntryKind::Directory,
        }]);
    }

    let Ok(targets) = config
        .judgement
        .targets
        .resolve_all(tool.spec(), &arguments, config.judgement.context)
        .await
    else {
        return RegisteredTargets::Legacy;
    };

    let kind = match tool.target_entries() {
        TargetEntries::Untracked => None,
        TargetEntries::Every(kind) => Some(kind),
        TargetEntries::Observed(which) => {
            let Some(kind) = observed_kind(which, &targets, config).await else {
                return RegisteredTargets::Legacy;
            };
            Some(kind)
        }
    };

    RegisteredTargets::Prepared(match kind {
        Some(kind) => targets
            .iter()
            .map(|target| ApplicableTarget {
                path: target.target.as_str().to_owned(),
                kind,
            })
            .collect(),
        None => Vec::new(),
    })
}

/// What is at the path of a call whose tool cannot say without looking.
///
/// Both leave the entries unproven rather than guessed at.
async fn observed_kind(
    which: ObservedEntry,
    targets: &CallTargets,
    config: &PreparationConfig<'_>,
) -> Option<TargetEntryKind> {
    let path = match which {
        ObservedEntry::Only => {
            if targets.count() != 1 {
                return None;
            }
            targets.primary().target.as_str()
        }
        ObservedEntry::Source => targets.get(TargetRole::Source)?.as_str(),
    };
    let metadata = config
        .judgement
        .context
        .host
        .files()
        .metadata(std::path::Path::new(path))
        .await
        .ok()?;
    Some(if metadata.is_dir {
        TargetEntryKind::Directory
    } else {
        TargetEntryKind::File
    })
}

/// Whether the entries a candidate was prepared with are still the entries the
/// call names.
///
/// Asked immediately before the permission boundary: a mismatch means the workspace moved under
/// the turn, and the context gathered for the old entries is about somewhere else.
pub async fn applicable_targets_fresh(call: &ToolCall, candidate: &Candidate, config: &PreparationConfig<'_>) -> bool {
    match candidate.kind {
        CandidateKind::AdvertisedDynamic | CandidateKind::DeferredDynamic => return true,
        CandidateKind::Registered if candidate.applicable_targets.is_empty() => return true,
        CandidateKind::Registered | CandidateKind::LegacyTargetResolution => {}
    }
    let Some(tool) = config.judgement.registry.get(&call.name).cloned() else {
        return false;
    };
    match registered_targets(call, tool.as_ref(), config).await {
        RegisteredTargets::Legacy => candidate.kind == CandidateKind::LegacyTargetResolution,
        RegisteredTargets::Prepared(current) => {
            if candidate.kind == CandidateKind::LegacyTargetResolution {
                current.is_empty()
            } else {
                candidate.applicable_targets == current
            }
        }
    }
}

/// The calls of one batch, and every entry they are about.
///
/// Kept for the same reason.
#[derive(Debug, Default)]
pub struct PreparedCalls {
    preparations: Vec<Option<Preparation>>,
    applicable_targets: Vec<ApplicableTarget>,
}

impl PreparedCalls {
    /// Room for a batch of this many calls, none of them classified yet.
    #[must_use]
    pub fn of(call_count: usize) -> Self {
        Self {
            preparations: vec![None; call_count],
            applicable_targets: Vec::new(),
        }
    }

    /// Classifies the call at one position of the batch.
    ///
    /// Only the ready calls of a batch are classified, which is why the
    /// position is given rather than appended to. Classifying the same position
    /// twice is a caller error.
    ///
    /// # Errors
    ///
    /// Returns [`PrepareError`] for the same reasons [`prepare_ready_call`]
    /// does, leaving the position unclassified.
    ///
    /// # Panics
    ///
    /// Panics when the position is not one of this batch's calls.
    pub async fn prepare(
        &mut self,
        index: usize,
        call: &ToolCall,
        config: &PreparationConfig<'_>,
    ) -> Result<(), PrepareError> {
        debug_assert!(self.preparations[index].is_none(), "a call is classified once");
        let preparation = prepare_ready_call(call, config).await?;
        if let Preparation::Candidate(candidate) = &preparation {
            self.applicable_targets
                .extend(candidate.applicable_targets.iter().cloned());
        }
        self.preparations[index] = Some(preparation);
        Ok(())
    }

    /// How the call at one position was classified, when it was.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&Preparation> {
        self.preparations.get(index)?.as_ref()
    }

    /// Every entry the classified calls of this batch are about.
    #[must_use]
    pub fn applicable_targets(&self) -> &[ApplicableTarget] {
        &self.applicable_targets
    }

    /// How many calls this batch holds room for.
    #[must_use]
    pub fn len(&self) -> usize {
        self.preparations.len()
    }

    /// Whether this batch holds room for no calls at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.preparations.is_empty()
    }
}

/// A terminal from a loop's own answer.
fn from_callback(kind: TerminalKind, terminal: CallbackTerminal) -> Terminal {
    Terminal {
        kind,
        model_output: Some(terminal.model_output),
        status: terminal.status,
    }
}

/// Stops as soon as the turn has ended.
fn cancelled(config: &PreparationConfig<'_>) -> Result<(), PrepareError> {
    if config.cancel.is_cancelled() {
        return Err(PrepareError::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
