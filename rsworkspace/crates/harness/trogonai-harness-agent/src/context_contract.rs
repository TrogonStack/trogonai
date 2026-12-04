//! What every entry point promises to tell a model about the project.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sha2::{Digest, Sha256};
use trogonai_harness_config::Limits as ContextLimits;
use trogonai_harness_contracts::{EMPTY_CONTEXT_PROVIDER_ID, PermissionMode, TargetEntryKind};
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::{HistoryTurn, Message};
use trogonai_harness_workspace::{AccessScope, ChangeTracker};

use crate::tool_preparation::ApplicableTarget;
use crate::turn_context::HostWorkspace;

/// Stable identity for one context-delivery ledger.
///
/// The identity is scoped by its owning runtime, session, and turn. Providers
/// may use it to retain host resources without sharing mutable delivery state
/// between concurrent turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContextTurnId([u8; 32]);

impl ContextTurnId {
    /// Creates a scoped turn identity from an owning runtime or session and a
    /// monotonically assigned turn number.
    #[must_use]
    pub fn scoped(owner: &str, turn: u64) -> Self {
        Self::from_parts(owner, &turn.to_string())
    }

    /// Creates a scoped identity when the runtime already owns a rich turn or
    /// work identifier.
    #[must_use]
    pub fn from_parts(owner: &str, turn: &str) -> Self {
        let mut digest = Sha256::new();
        digest.update(b"trogonai.context.turn\0");
        hash_count(&mut digest, owner.len());
        digest.update(owner.as_bytes());
        hash_count(&mut digest, turn.len());
        digest.update(turn.as_bytes());
        Self(digest.finalize().into())
    }

    /// The opaque identity supplied to a context provider.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

pub use crate::constants::{CONTRACT_NAME, EMPTY_CONTEXT_PROVIDER};
use crate::constants::{CURRENT_INVENTORY, ENTRYPOINT_LAYOUT, REQUIRED_FRAGMENTS, WRITE_INTO_STRING_CANNOT_FAIL};

/// What a context provider is allowed to spend before it gives up.
///
/// These are not configurable: they are the policy that keeps gathering context from becoming
/// the slowest thing in a turn, and a project large enough to exceed one of them is told what
/// was left out rather than made to wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderLimits;

impl ProviderLimits {
    /// How many nested rule files below the root are read at all.
    pub const SCOPED_RULES: usize = 32;
    /// How many separate reasons-for-omission are kept for the person to see.
    pub const PROJECT_OMISSION_RECORDS: usize = 32;
    /// How long everything git is asked for may take together.
    pub const GIT_READ_BUDGET: Duration = Duration::from_millis(50);
    /// How much of a git metadata file, such as `HEAD`, is read.
    pub const GIT_METADATA_FILE_BYTES: usize = 4096;
    /// How much of a repository's config is read.
    pub const GIT_CONFIG_FILE_BYTES: usize = 16 * 1024;
    /// How much of a repository's index is read.
    pub const GIT_INDEX_FILE_BYTES: u64 = 16 * 1024;
    /// How many index entries are looked at once the index is open.
    pub const GIT_INDEX_ENTRIES: u32 = 32;
}

/// Context a provider produced, and which provider produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatheredContribution {
    /// Which provider this came from.
    pub provider_id: String,
    /// What it wants the model told.
    pub content: String,
}

/// The images in a turn, as entries whose context may be wanted.
///
/// An image the person attached is a file in the project like any other, so the
/// rules that apply to where it sits apply to the turn that looks at it.
#[must_use]
pub fn applicable_targets_for_images(images: &[ImageAttachment]) -> Vec<ApplicableTarget> {
    images
        .iter()
        .map(|image| ApplicableTarget {
            path: image.path.clone(),
            kind: TargetEntryKind::File,
        })
        .collect()
}

/// Why something that would have been context was left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OmissionReason {
    /// The host would not say where home is.
    HomeUnavailable,
    /// The project is not below home, so the global rules do not reach it.
    HomeOutsideWorkspace,
    /// The path resolved to somewhere the runtime will not read from.
    UnsafeTarget,
    /// The file is there and would not read.
    Unreadable,
    /// The file is longer than what may be spent on one.
    Oversized,
    /// The entry is not a plain file.
    NonRegular,
    /// The entry is a symlink, which the runtime does not follow for rules.
    Symlink,
    /// There were more candidates than may be selected.
    SelectionCap,
    /// The rendered instructions were longer than the total byte budget.
    TotalLimit,
}

impl OmissionReason {
    /// Every reason, in the order the counts array holds them.
    pub const ALL: [Self; 9] = [
        Self::HomeUnavailable,
        Self::HomeOutsideWorkspace,
        Self::UnsafeTarget,
        Self::Unreadable,
        Self::Oversized,
        Self::NonRegular,
        Self::Symlink,
        Self::SelectionCap,
        Self::TotalLimit,
    ];

    /// How many reasons there are.
    pub const COUNT: usize = Self::ALL.len();

    /// What a person is told this reason was.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::HomeUnavailable => "home unavailable",
            Self::HomeOutsideWorkspace => "workspace is not below home",
            Self::UnsafeTarget => "unsafe target",
            Self::Unreadable => "unreadable rule file",
            Self::Oversized => "oversized rule file",
            Self::NonRegular => "non-regular rule file",
            Self::Symlink => "symlinked rule file",
            Self::SelectionCap => "selection cap",
            Self::TotalLimit => "total limit",
        }
    }

    /// Where this reason's count sits, and what it hashes as.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::HomeUnavailable => 0,
            Self::HomeOutsideWorkspace => 1,
            Self::UnsafeTarget => 2,
            Self::Unreadable => 3,
            Self::Oversized => 4,
            Self::NonRegular => 5,
            Self::Symlink => 6,
            Self::SelectionCap => 7,
            Self::TotalLimit => 8,
        }
    }
}

/// One thing left out, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextOmissionInput {
    /// What was left out, named the way a person would recognise it.
    pub source: String,
    /// Why.
    pub reason: OmissionReason,
}

/// How much was left out of a gather, without keeping what.
///
/// The digest is what makes two gathers comparable. The sources themselves are
/// paths on somebody's machine and there are potentially many of them, so what
/// is kept is a count per reason and one hash standing for the whole set: enough
/// to say "the same things were left out as last time", which is the only
/// question anybody asks of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextOmissionSummary {
    /// How many things were left out altogether.
    pub omitted_count: usize,
    /// How many for each reason, indexed by [`OmissionReason::index`].
    pub reason_counts: [usize; OmissionReason::COUNT],
    /// What was left out, as one value.
    pub digest: [u8; 32],
}

/// Accumulates omissions into a [`ContextOmissionSummary`].
#[derive(Debug, Clone)]
pub struct ContextOmissionSummaryBuilder {
    /// How many have been added so far.
    omitted_count: usize,
    /// How many for each reason so far.
    reason_counts: [usize; OmissionReason::COUNT],
    /// The running digest of everything added.
    hasher: Sha256,
}

impl Default for ContextOmissionSummaryBuilder {
    fn default() -> Self {
        Self {
            omitted_count: 0,
            reason_counts: [0; OmissionReason::COUNT],
            hasher: Sha256::new(),
        }
    }
}

impl ContextOmissionSummaryBuilder {
    /// A builder holding nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records one thing left out.
    ///
    /// The length goes into the digest before the source does, so that two
    /// different sets of sources cannot run together into the same bytes.
    pub fn add(&mut self, source: &str, reason: OmissionReason) {
        self.omitted_count += 1;
        self.reason_counts[reason.index()] += 1;
        self.hasher.update(b"trogonai.context.omission-record\x00");
        self.hasher.update([u8::try_from(reason.index()).unwrap_or(u8::MAX)]);
        hash_count(&mut self.hasher, source.len());
        self.hasher.update(source.as_bytes());
    }

    /// Folds a summary somebody else built into this one.
    ///
    /// A summary that left nothing out changes nothing, rather than changing the
    /// digest to say a merge happened.
    pub fn merge(&mut self, summary: &ContextOmissionSummary) {
        if summary.omitted_count == 0 {
            return;
        }
        self.omitted_count += summary.omitted_count;
        for (count, additional) in self.reason_counts.iter_mut().zip(summary.reason_counts) {
            *count += additional;
        }
        self.hasher.update(b"trogonai.context.omission-summary\x00");
        hash_count(&mut self.hasher, summary.omitted_count);
        for count in summary.reason_counts {
            hash_count(&mut self.hasher, count);
        }
        self.hasher.update(summary.digest);
    }

    /// The summary so far, or nothing when nothing was left out.
    #[must_use]
    pub fn finish(&self) -> Option<ContextOmissionSummary> {
        if self.omitted_count == 0 {
            return None;
        }
        Some(ContextOmissionSummary {
            omitted_count: self.omitted_count,
            reason_counts: self.reason_counts,
            digest: self.hasher.clone().finalize().into(),
        })
    }
}

/// Hashes a count the same width and order on every machine.
fn hash_count(hasher: &mut Sha256, value: usize) {
    hasher.update((value as u64).to_be_bytes());
}

/// What a provider is told before a turn, to gather context once.
#[derive(Debug, Clone, Copy)]
pub struct InitialContextInput<'input> {
    /// The delivery ledger this gather belongs to.
    pub turn: ContextTurnId,
    /// The project.
    pub workspace_root: &'input Path,
    /// The directories this run may reach, when the run is scoped.
    pub access_scope: Option<&'input AccessScope>,
    /// The entries the turn is already known to be about.
    pub targets: &'input [ApplicableTarget],
    /// What the caller has already decided to leave out.
    pub omissions: &'input [ContextOmissionInput],
    /// A summary of omissions from somewhere else, to be carried along.
    pub omission_summary: Option<ContextOmissionSummary>,
    /// The byte ceilings in force.
    pub context_limits: &'input ContextLimits,
    /// Whether rule selection should charge a reconstruction budget.
    pub bounded_reconstruction: bool,
}

/// What a provider is told mid-turn, to decide whether anything is new.
#[derive(Debug, Clone, Copy)]
pub struct LaterContextInput<'input> {
    /// Revisions already delivered in this turn.
    pub delivered_revisions: &'input [trogonai_harness_types::context_note::ContextSourceStamp],
    /// Revisions retained from earlier admitted turns.
    pub prior_revisions: &'input [trogonai_harness_types::context_note::ContextSourceStamp],
    /// The delivery ledger this selection belongs to.
    pub turn: ContextTurnId,
    /// The project.
    pub workspace_root: &'input Path,
    /// The directories this run may reach, when the run is scoped.
    pub access_scope: Option<&'input AccessScope>,
    /// The entries the call about to run is about.
    pub targets: &'input [ApplicableTarget],
    /// What the model has already been shown, so it is not shown twice.
    pub delivered_sources: &'input [String],
    /// Which places have already been looked at, so they are not looked at again.
    pub evaluated_endpoints: &'input [String],
    /// The byte ceilings in force.
    pub context_limits: &'input ContextLimits,
}

/// What a provider produced, and what producing it settled.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderContext {
    /// Source-qualified admitted instruction revisions.
    pub source_stamps: Vec<trogonai_harness_types::context_note::ContextSourceStamp>,
    /// Previously admitted sources confirmed missing for this target.
    pub unavailable_sources: Vec<trogonai_harness_types::context_note::ContextSourceStamp>,
    /// What the model is to be told, when there is anything.
    pub content: Option<String>,
    /// The sources this content came from.
    pub delivered_sources: Vec<String>,
    /// The places that were looked at, whether or not they yielded anything.
    pub evaluated_endpoints: Vec<String>,
    /// What a person is to be told about the gathering itself.
    pub notices: Vec<String>,
    /// Host-owned selection authority waiting for model-visible delivery.
    pub delivery: Option<ContextDelivery>,
    /// What became of each instruction file, for telemetry.
    pub rule_reports: Vec<crate::context_rule_report::ContextRuleReport>,
}

impl ProviderContext {
    /// The text a model would actually see, empty when there is none.
    #[must_use]
    pub fn model_visible_text(&self) -> &str {
        self.content.as_deref().unwrap_or("")
    }
}

/// The one gather done before a turn, kept for as long as the turn runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GatheredContextSnapshot {
    /// What was gathered, when anything was.
    pub contribution: Option<GatheredContribution>,
    /// The sources it came from.
    pub delivered_sources: Vec<String>,
    /// The admitted revision of each source it came from.
    ///
    /// Kept for the run's provenance record only. The delivery ledger does not
    /// read it, so carrying it changes nothing about what a turn is shown.
    pub source_stamps: Vec<trogonai_harness_types::context_note::ContextSourceStamp>,
    /// The places that were looked at.
    pub evaluated_endpoints: Vec<String>,
    /// What a person is to be told about the gathering itself.
    pub notices: Vec<String>,
    /// Host-owned selection authority waiting for the stable prefix.
    pub delivery: Option<ContextDelivery>,
    /// What became of each instruction file, for telemetry.
    pub rule_reports: Vec<crate::context_rule_report::ContextRuleReport>,
}

/// Opaque authority for acknowledging one provider selection exactly once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContextDelivery {
    turn: ContextTurnId,
    sequence: u64,
}

impl ContextDelivery {
    /// Creates provider-scoped delivery authority.
    #[must_use]
    pub const fn new(turn: ContextTurnId, sequence: u64) -> Self {
        Self { turn, sequence }
    }

    /// The turn that owns this delivery.
    #[must_use]
    pub const fn turn(self) -> ContextTurnId {
        self.turn
    }

    /// The provider-local sequence carried by this authority.
    #[must_use]
    pub const fn sequence(self) -> u64 {
        self.sequence
    }
}

/// Why a provider selection could not be committed with its model context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ContextDeliveryError {
    /// The host no longer recognizes this selection authority.
    #[error("context selection is stale or belongs to another turn")]
    Conflict,
    /// The host context service failed while committing this selection.
    #[error("context selection acknowledgment failed")]
    Failed,
}

impl GatheredContextSnapshot {
    /// The text a model would actually see, empty when there is none.
    #[must_use]
    pub fn model_visible_text(&self) -> &str {
        self.contribution
            .as_ref()
            .map_or("", |contribution| contribution.content.as_str())
    }
}

/// What of the contract has already been honoured this turn.
///
/// A turn shows the model project context once and then, as tool calls turn out to be about
/// files nobody had looked at, shows it the rules for those too. This is what says which is
/// which: without it every call about the same file would add the same rules again, and a long
/// turn would spend its whole context window repeating itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeliveryState {
    /// Matching source revisions still represented in visible prior history.
    pub prior_revisions: Vec<trogonai_harness_types::context_note::ContextSourceStamp>,
    /// Revisions already visible in this turn.
    pub delivered_revisions: Vec<trogonai_harness_types::context_note::ContextSourceStamp>,
    /// Everything the model has been shown.
    pub delivered_sources: Vec<String>,
    /// Everywhere that has been looked at.
    pub evaluated_endpoints: Vec<String>,
    /// Trusted guidance awaiting the qualifying result carrier.
    pub pending_notes: Vec<trogonai_harness_types::context_note::ContextNote>,
}

impl DeliveryState {
    /// The state a turn starts in, having shown the model its opening context.
    #[must_use]
    pub fn from_snapshot(snapshot: &GatheredContextSnapshot) -> Self {
        Self {
            delivered_sources: snapshot.delivered_sources.clone(),
            evaluated_endpoints: snapshot.evaluated_endpoints.clone(),
            pending_notes: Vec::new(),
            delivered_revisions: Vec::new(),
            prior_revisions: Vec::new(),
        }
    }

    /// Takes what a provider just settled into what has been settled.
    ///
    /// The content is deliberately left where it is: committing says the model is being shown
    /// this, and putting it in front of the model is the caller's to do in the same breath.
    pub fn commit(&mut self, selected: &mut ProviderContext) {
        for stamp in &selected.unavailable_sources {
            self.delivered_revisions.retain(|prior| prior.source != stamp.source);
            self.prior_revisions.retain(|prior| prior.source != stamp.source);
            self.delivered_sources.retain(|source| *source != stamp.source);
        }
        for stamp in selected.source_stamps.drain(..) {
            self.delivered_revisions.retain(|prior| prior.source != stamp.source);
            self.delivered_revisions.push(stamp);
        }
        self.delivered_sources.append(&mut selected.delivered_sources);
        self.evaluated_endpoints.append(&mut selected.evaluated_endpoints);
    }
}

/// The part of a turn's configuration the context provider reads.
///
/// Keeping them together is what lets the context gate be asked its question without the turn's
/// gateway URLs and cancel flag coming along for the ride.
#[derive(Debug, Clone, Copy)]
pub struct ContextScope<'scope> {
    /// The delivery ledger this scope belongs to.
    pub turn: ContextTurnId,
    /// The project.
    pub workspace_root: &'scope Path,
    /// The directories this run may reach, when the run is scoped.
    pub access_scope: Option<&'scope AccessScope>,
    /// The byte ceilings in force.
    pub context_limits: &'scope ContextLimits,
}

impl<'scope> ContextScope<'scope> {
    /// What to ask a provider before a turn.
    #[must_use]
    pub const fn initial_input(
        self,
        targets: &'scope [ApplicableTarget],
        omissions: &'scope [ContextOmissionInput],
        omission_summary: Option<ContextOmissionSummary>,
    ) -> InitialContextInput<'scope> {
        InitialContextInput {
            turn: self.turn,
            workspace_root: self.workspace_root,
            access_scope: self.access_scope,
            targets,
            omissions,
            omission_summary,
            context_limits: self.context_limits,
            bounded_reconstruction: false,
        }
    }

    /// What to ask a provider mid-turn, given what has already been delivered.
    #[must_use]
    pub const fn later_input(
        self,
        targets: &'scope [ApplicableTarget],
        delivered: &'scope DeliveryState,
    ) -> LaterContextInput<'scope> {
        LaterContextInput {
            turn: self.turn,
            workspace_root: self.workspace_root,
            access_scope: self.access_scope,
            targets,
            delivered_revisions: delivered.delivered_revisions.as_slice(),
            prior_revisions: delivered.prior_revisions.as_slice(),
            delivered_sources: delivered.delivered_sources.as_slice(),
            evaluated_endpoints: delivered.evaluated_endpoints.as_slice(),
            context_limits: self.context_limits,
        }
    }
}

/// What a provider is told when the fixed project context is being written out.
#[derive(Debug, Clone, Copy)]
pub struct StaticContextInput<'input> {
    /// The project context, already gathered.
    pub project_context: &'input str,
    /// The host selection committed with this stable prefix.
    pub delivery: Option<ContextDelivery>,
}

/// Whether there is a person on the other end of this run.
///
/// It is an enum because the two runs differ in what the model is told to do when it gets
/// stuck, and a bare `true` at a call site does not say which of them it means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Interactivity {
    /// Someone is watching and can be asked.
    #[default]
    Interactive,
    /// Nobody is watching, so a blocked decision is stated rather than asked.
    Noninteractive,
}

/// What a provider is told about the run as it stands right now.
///
/// Transient because every field of it can differ between two turns of the same session: the
/// mode may have been changed, the sandbox may have resolved differently, and files may have
/// been touched since the last time the model was told about it.
#[derive(Clone, Copy)]
pub struct TransientContextInput<'input> {
    /// Where the session is rooted.
    pub workspace_root: &'input Path,
    /// The workspace an embedding host describes for itself, when there is one.
    pub host_workspace: Option<&'input HostWorkspace>,
    /// What this run may reach beyond that root.
    pub access_scope: Option<&'input AccessScope>,
    /// Whether a blocked decision can be put to someone.
    pub interactivity: Interactivity,
    /// The mode in force for this turn.
    pub permission_mode: PermissionMode,
    /// The sandbox backend that was asked for, before it is resolved.
    /// What this turn has already changed, when anything is tracking that.
    pub tracker: Option<&'input ChangeTracker>,
    /// The session's history, in history order, so the appender can find which
    /// commands were ever started here.
    pub history: &'input [HistoryTurn],
    /// Whether restored history references shell handles this process no longer owns.
    pub stale_shell_handles: bool,
}

impl std::fmt::Debug for TransientContextInput<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TransientContextInput")
            .field("workspace_root", &self.workspace_root)
            .field("host_workspace", &self.host_workspace)
            .field("access_scope", &self.access_scope)
            .field("interactivity", &self.interactivity)
            .field("permission_mode", &self.permission_mode)
            .field("tracker", &self.tracker)
            .field("history_turns", &self.history.len())
            .field("stale_shell_handles", &self.stale_shell_handles)
            .finish()
    }
}

/// Whatever decides what a model is told about the project it is working in.
///
/// There is no context parameter here because the thing that would have been passed in it is
/// the implementor.
#[async_trait]
pub trait ContextProvider: std::fmt::Debug + Send + Sync {
    /// What this provider is called, which is recorded with what it produces.
    fn id(&self) -> &str;

    /// Gathers the project context once, before a turn.
    ///
    /// Gathering is asynchronous because the rules a project has are files, and
    /// reaching a file goes through the host's filesystem seam.
    async fn gather_project_context(&self, input: &InitialContextInput<'_>) -> ProviderContext;

    /// Decides what, if anything, is new about the entries a call is about.
    async fn select_applicable_project_context(&self, input: &LaterContextInput<'_>) -> ProviderContext {
        let _ = input;
        no_applicable_project_context()
    }

    /// Writes the fixed project context into the conversation.
    fn append_static(&self, input: &StaticContextInput<'_>, messages: &mut Vec<Message>);

    /// Writes what is true of the run right now into the conversation.
    ///
    /// Writing is asynchronous for the same reason gathering is: what is true of
    /// the run right now includes what the repository says about itself, and
    /// reading that goes through the host.
    async fn append_transient(&self, input: &TransientContextInput<'_>, messages: &mut Vec<Message>);

    /// Commits one host selection after its text has a stable delivery path.
    fn acknowledge_delivery(&self, _delivery: ContextDelivery) -> Result<(), ContextDeliveryError> {
        Ok(())
    }

    /// Releases provider-owned resources retained for one completed turn.
    fn end_context_turn(&self, _turn: ContextTurnId) {}
}

/// What a provider with nothing to add mid-turn answers.
#[must_use]
pub fn no_applicable_project_context() -> ProviderContext {
    ProviderContext::default()
}

/// A context provider that never adds anything to a turn.
///
/// Every gather and append is a no-op and the provider id stays [`EMPTY_CONTEXT_PROVIDER_ID`].
#[derive(Debug, Clone, Copy, Default)]
pub struct EmptyContextProvider;

#[async_trait]
impl ContextProvider for EmptyContextProvider {
    fn id(&self) -> &str {
        EMPTY_CONTEXT_PROVIDER_ID
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        ProviderContext::default()
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}
}

/// The providers in force, which for now is the one there is.
#[derive(Debug, Clone)]
pub struct Registry {
    /// The provider everything goes through.
    default_provider: Arc<dyn ContextProvider>,
}

impl Registry {
    /// A registry over one provider.
    #[must_use]
    pub fn new(default_provider: Arc<dyn ContextProvider>) -> Self {
        Self { default_provider }
    }

    /// The provider everything goes through.
    #[must_use]
    pub fn default_provider(&self) -> &Arc<dyn ContextProvider> {
        &self.default_provider
    }

    /// Owns cleanup for one turn across success, error, cancellation, and
    /// enclosing session shutdown.
    #[must_use]
    pub fn begin_context_turn(&self, turn: ContextTurnId) -> ContextTurnLease {
        ContextTurnLease {
            provider: Arc::clone(&self.default_provider),
            turn,
        }
    }

    /// Gathers the one snapshot a turn is assembled around.
    ///
    /// Content that came back empty is dropped rather than recorded as a
    /// contribution of nothing, because a contribution is what names the
    /// provider to the model and there is nothing to attribute.
    pub async fn gather_default_snapshot(&self, input: &InitialContextInput<'_>) -> GatheredContextSnapshot {
        let gathered = self.default_provider.gather_project_context(input).await;
        let contribution = gathered
            .content
            .filter(|content| !content.is_empty())
            .map(|content| GatheredContribution {
                provider_id: self.default_provider.id().to_owned(),
                content,
            });
        GatheredContextSnapshot {
            contribution,
            delivered_sources: gathered.delivered_sources,
            source_stamps: gathered.source_stamps,
            evaluated_endpoints: gathered.evaluated_endpoints,
            notices: gathered.notices,
            delivery: gathered.delivery,
            rule_reports: gathered.rule_reports,
        }
    }

    /// Asks the provider what is new about the entries a call is about.
    pub async fn select_default_applicable_context(&self, input: &LaterContextInput<'_>) -> ProviderContext {
        self.default_provider.select_applicable_project_context(input).await
    }

    /// Writes the fixed project context into the conversation.
    pub fn append_default_static(
        &self,
        input: &StaticContextInput<'_>,
        messages: &mut Vec<Message>,
    ) -> Result<(), ContextDeliveryError> {
        if let Some(delivery) = input.delivery {
            self.default_provider.acknowledge_delivery(delivery)?;
        }
        self.default_provider.append_static(input, messages);
        Ok(())
    }

    /// Acknowledges one selection before retaining its trusted notes.
    pub fn commit_default_selection(
        &self,
        stable_prefix: &mut Vec<Message>,
        delivery_state: &mut DeliveryState,
        selected: &mut ProviderContext,
    ) -> Result<(), ContextDeliveryError> {
        if let Some(delivery) = selected.delivery {
            self.default_provider.acknowledge_delivery(delivery)?;
        }
        crate::context_gate::commit_selected_context(stable_prefix, delivery_state, selected);
        Ok(())
    }

    /// Writes what is true of the run right now into the conversation.
    pub async fn append_default_transient(&self, input: &TransientContextInput<'_>, messages: &mut Vec<Message>) {
        self.default_provider.append_transient(input, messages).await;
    }
}

/// Drop guard for resources a provider retains across one turn.
pub struct ContextTurnLease {
    provider: Arc<dyn ContextProvider>,
    turn: ContextTurnId,
}

impl std::fmt::Debug for ContextTurnLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ContextTurnLease")
            .field("turn", &self.turn)
            .finish_non_exhaustive()
    }
}

impl Drop for ContextTurnLease {
    fn drop(&mut self) {
        self.provider.end_context_turn(self.turn);
    }
}

/// One of the seven things every entry point promises to tell the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fragment {
    /// Where the model is working.
    WorkspaceIdentity,
    /// What the repository looks like.
    RepoIdentity,
    /// The rules that apply, and the skills that are visible.
    ScopedInstructions,
    /// What the model may call.
    AvailableTools,
    /// What it will and will not be allowed to do without asking.
    PermissionMode,
    /// What machine this is.
    EnvironmentMetadata,
    /// What conversation this is.
    SessionMetadata,
}

impl Fragment {
    /// The name this fragment goes by in a snapshot.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::WorkspaceIdentity => "workspace_identity",
            Self::RepoIdentity => "repo_identity",
            Self::ScopedInstructions => "scoped_instructions",
            Self::AvailableTools => "available_tools",
            Self::PermissionMode => "permission_mode",
            Self::EnvironmentMetadata => "environment_metadata",
            Self::SessionMetadata => "session_metadata",
        }
    }

    /// What an entry point has to deliver to have delivered this fragment.
    #[must_use]
    pub const fn contract_text(self) -> &'static str {
        match self {
            Self::WorkspaceIdentity => "workspace root and current directory",
            Self::RepoIdentity => "git branch, worktree state, and sanitized GitHub origin when known",
            Self::ScopedInstructions => {
                "bounded global, workspace, and nested scoped rules plus the bounded visible skill catalog"
            }
            Self::AvailableTools => {
                "gateway-advertised tool schemas after permission, deferred MCP discovery, and entrypoint filtering"
            }
            Self::PermissionMode => {
                "captured ask, auto, or yolo baseline for the active turn without rule or grant contents"
            }
            Self::EnvironmentMetadata => {
                "OS, shell, date, home directory, sandbox, and live/non-live background runtime hints"
            }
            Self::SessionMetadata => {
                "model, step budget, max tool-result bytes, conversation history, grants, loaded skills, and persisted session id when present"
            }
        }
    }
}

/// One of the ways the runtime is entered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryPoint {
    /// A person at a terminal.
    Interactive,
    /// One prompt from the command line.
    Ask,
    /// An editor speaking the agent client protocol.
    Acp,
    /// A child the runtime started for itself.
    Subagent,
}

impl EntryPoint {
    /// What this entry point is called in a snapshot.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Ask => "trogonai-agent ask",
            Self::Acp => "ACP",
            Self::Subagent => "subagent",
        }
    }
}

/// Whether an entry point's difference from the others is meant to be there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriftStatus {
    /// The difference is the point of that entry point.
    Intentional,
    /// The difference is not meant to last.
    Temporary,
    /// The difference is somebody's already-named follow-up.
    Phase12FollowUp,
}

impl DriftStatus {
    /// What this status is called in a snapshot.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Intentional => "intentional",
            Self::Temporary => "temporary",
            Self::Phase12FollowUp => "phase12_follow_up",
        }
    }
}

/// How one entry point honours the contract, and where it differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntrypointInventory {
    /// Which entry point this describes.
    pub entrypoint: EntryPoint,
    /// The calls a turn goes through on the way from a prompt to a request.
    pub assembly_path: &'static str,
    /// Where its fixed project context comes from.
    pub static_context: &'static str,
    /// What it adds about the machine at each model step.
    pub transient_context: &'static str,
    /// What tools it advertises.
    pub tools: &'static str,
    /// How approvals work.
    pub permission: &'static str,
    /// What session and history it runs over.
    pub session: &'static str,
    /// Whether its differences are meant to be there.
    pub drift_status: DriftStatus,
    /// What those differences are.
    pub drift: &'static str,
}

/// The fragments every entry point owes the model.
#[must_use]
pub const fn required_fragments() -> &'static [Fragment] {
    &REQUIRED_FRAGMENTS
}

/// What each entry point does today.
#[must_use]
pub const fn inventory() -> &'static [EntrypointInventory] {
    &CURRENT_INVENTORY
}

/// The contract itself, as text a person or a test can compare.
#[must_use]
pub fn minimum_contract_snapshot() -> String {
    let mut out = String::new();
    writeln!(out, "contract: {CONTRACT_NAME}").expect(WRITE_INTO_STRING_CANNOT_FAIL);
    out.push_str("required_fragments:\n");
    for fragment in required_fragments() {
        writeln!(out, "- {}: {}", fragment.label(), fragment.contract_text()).expect(WRITE_INTO_STRING_CANNOT_FAIL);
    }
    out
}

/// What each entry point does today, as text a person or a test can compare.
#[must_use]
pub fn entrypoint_inventory_snapshot() -> String {
    let mut out = String::new();
    writeln!(out, "contract: {CONTRACT_NAME}").expect(WRITE_INTO_STRING_CANNOT_FAIL);
    out.push_str("entrypoints:\n");
    for item in inventory() {
        writeln!(out, "- entrypoint: {}", item.entrypoint.label()).expect(WRITE_INTO_STRING_CANNOT_FAIL);
        writeln!(out, "  assembly_path: {}", item.assembly_path).expect(WRITE_INTO_STRING_CANNOT_FAIL);
        writeln!(out, "  static_context: {}", item.static_context).expect(WRITE_INTO_STRING_CANNOT_FAIL);
        writeln!(out, "  transient_context: {}", item.transient_context).expect(WRITE_INTO_STRING_CANNOT_FAIL);
        writeln!(out, "  tools: {}", item.tools).expect(WRITE_INTO_STRING_CANNOT_FAIL);
        writeln!(out, "  permission: {}", item.permission).expect(WRITE_INTO_STRING_CANNOT_FAIL);
        writeln!(out, "  session: {}", item.session).expect(WRITE_INTO_STRING_CANNOT_FAIL);
        writeln!(out, "  drift_status: {}", item.drift_status.label()).expect(WRITE_INTO_STRING_CANNOT_FAIL);
        writeln!(out, "  drift: {}", item.drift).expect(WRITE_INTO_STRING_CANNOT_FAIL);
    }
    out
}

/// The order the model is shown things in, per entry point.
#[must_use]
pub fn entrypoint_layout_snapshot() -> String {
    let mut out = String::new();
    writeln!(out, "contract: {CONTRACT_NAME}").expect(WRITE_INTO_STRING_CANNOT_FAIL);
    out.push_str(ENTRYPOINT_LAYOUT);
    out
}

#[cfg(test)]
mod tests;
