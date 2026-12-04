use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};
use tokio::sync::Mutex as AsyncMutex;
use trogonai_harness_agent::context_contract::{
    ContextOmissionInput, ContextOmissionSummary, InitialContextInput, LaterContextInput, OmissionReason,
    ProviderContext,
};
use trogonai_harness_agent::project_context::{DefaultContextProvider, StructuredProviderContext};
use trogonai_harness_agent::tool_preparation::ApplicableTarget;
use trogonai_harness_config::{Limits as ContextLimits, Name};
use trogonai_harness_contracts::TargetEntryKind;
use trogonai_harness_host::{Environment, Host};
use trogonai_harness_workspace::{GitReader, HeadRef, WorktreeState};

use crate::core::trogonstack::trogonai_context::workspace_context as wit;
use trogonai_harness_agent::context_rule_report::relative_path;
use trogonai_harness_agent::project_context::InstructionScopeMetadata;

mod constants;
use constants::{MAX_CONTEXT_SELECTIONS, MAX_CONTEXT_TURNS};

#[derive(Clone, Default)]
pub(crate) struct ContextService {
    active: Option<Arc<ActiveContextService>>,
}

impl std::fmt::Debug for ContextService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ContextService")
            .field("active", &self.active.is_some())
            .finish()
    }
}

struct ActiveContextService {
    provider: Arc<dyn HostContextProvider>,
    workspace_root: PathBuf,
    workspace: crate::core::trogonstack::trogonai::workspace::WorkspaceInfo,
    context_limits: ContextLimits,
    /// When false, discovery returns an empty selection and does not touch the provider.
    instructions_enabled: bool,
    host: Arc<Host>,
    environment: Arc<dyn Environment>,
    resources: Mutex<ResourceState>,
}

#[derive(Default)]
struct ResourceState {
    next: u32,
    turns: HashMap<u32, Arc<AsyncMutex<TurnState>>>,
    selections: HashMap<u32, SelectionState>,
}

#[derive(Default)]
struct TurnState {
    revision: u64,
    delivered_sources: Vec<String>,
    evaluated_endpoints: Vec<String>,
    initial_request: Option<[u8; 32]>,
    initial_selection: Option<StructuredProviderContext>,
    initial_acknowledged: bool,
}

#[derive(Clone)]
struct SelectionState {
    turn: u32,
    based_on: u64,
    context: ProviderContext,
    included: Vec<trogonai_harness_agent::project_context::IncludedInstructionMetadata>,
    omissions: Vec<ContextOmissionInput>,
    upstream_omissions: Vec<String>,
    upstream_omission_overflow: Option<wit::OmissionSummary>,
    truncations: Vec<trogonai_harness_agent::project_context::InstructionTruncationMetadata>,
    /// Home as the provider resolved it, for labelling sources under it.
    home_root: Option<String>,
    targets: Vec<wit::InstructionTarget>,
    initial: bool,
    acknowledged: Option<u64>,
}

#[async_trait::async_trait]
trait HostContextProvider: Send + Sync {
    async fn gather(&self, input: &InitialContextInput<'_>) -> StructuredProviderContext;
    async fn select(&self, input: &LaterContextInput<'_>) -> StructuredProviderContext;
}

#[async_trait::async_trait]
impl HostContextProvider for DefaultContextProvider {
    async fn gather(&self, input: &InitialContextInput<'_>) -> StructuredProviderContext {
        self.gather_structured(input).await
    }

    async fn select(&self, input: &LaterContextInput<'_>) -> StructuredProviderContext {
        self.select_structured(input).await
    }
}

impl ContextService {
    pub(crate) fn live_resources(&self) -> anyhow::Result<(usize, usize)> {
        let Some(active) = &self.active else {
            return Ok((0, 0));
        };
        let resources = active
            .resources
            .lock()
            .map_err(|_| anyhow::anyhow!("context resource state poisoned"))?;
        Ok((resources.turns.len(), resources.selections.len()))
    }

    pub(crate) fn active(
        provider: Arc<DefaultContextProvider>,
        workspace_root: PathBuf,
        workspace: crate::core::trogonstack::trogonai::workspace::WorkspaceInfo,
        host: Arc<Host>,
        environment: Arc<dyn Environment>,
    ) -> Self {
        Self::with_provider(
            provider,
            workspace_root,
            workspace,
            host,
            environment,
            ContextLimits::default(),
            true,
        )
    }

    fn with_provider(
        provider: Arc<dyn HostContextProvider>,
        workspace_root: PathBuf,
        workspace: crate::core::trogonstack::trogonai::workspace::WorkspaceInfo,
        host: Arc<Host>,
        environment: Arc<dyn Environment>,
        context_limits: ContextLimits,
        instructions_enabled: bool,
    ) -> Self {
        Self {
            active: Some(Arc::new(ActiveContextService {
                provider,
                workspace_root,
                workspace,
                context_limits,
                instructions_enabled,
                host,
                environment,
                resources: Mutex::new(ResourceState::default()),
            })),
        }
    }

    fn active_service(&self) -> Result<&Arc<ActiveContextService>, wit::ContextError> {
        self.active.as_ref().ok_or(wit::ContextError::Unavailable)
    }

    pub(crate) fn open(&self) -> Result<u32, wit::ContextError> {
        let active = self.active_service()?;
        let mut resources = active.resources.lock().map_err(|_| wit::ContextError::Failed)?;
        if resources.turns.len() >= MAX_CONTEXT_TURNS {
            return Err(wit::ContextError::LimitExceeded);
        }
        let id = next_id(&mut resources)?;
        resources
            .turns
            .insert(id, Arc::new(AsyncMutex::new(TurnState::default())));
        Ok(id)
    }

    pub(crate) fn policy(&self, turn: u32) -> Result<wit::InstructionPolicy, wit::ContextError> {
        let active = self.active_service()?;
        ensure_turn(active, turn)?;
        let limits = &active.context_limits;
        Ok(wit::InstructionPolicy {
            revision: revision(0),
            enabled: active.instructions_enabled,
            filename_order: vec!["AGENTS.md".to_owned()],
            limits: wit::InstructionLimits {
                file_bytes: limits.get(Name::ProjectInstructionFileBytes).effective_bytes() as u64,
                total_bytes: limits.get(Name::ProjectInstructionsTotalBytes).effective_bytes() as u64,
                scoped_files: trogonai_harness_agent::context_contract::ProviderLimits::SCOPED_RULES as u32,
                diagnostic_records: trogonai_harness_agent::context_contract::ProviderLimits::PROJECT_OMISSION_RECORDS
                    as u32,
            },
        })
    }

    pub(crate) async fn gather_initial(
        &self,
        turn: u32,
        request: wit::InitialInstructionRequest,
    ) -> Result<u32, wit::ContextError> {
        let active = Arc::clone(self.active_service()?);
        let turn_state = turn_state(&active, turn)?;
        let mut state = turn_state.lock().await;
        if state.initial_acknowledged {
            return Err(wit::ContextError::Conflict);
        }
        let request_digest = request_digest(&request);
        let structured = if let Some(existing) = state.initial_request {
            if existing != request_digest {
                return Err(wit::ContextError::Conflict);
            }
            state.initial_selection.clone().ok_or(wit::ContextError::Failed)?
        } else if !active.instructions_enabled {
            let structured = StructuredProviderContext::default();
            state.initial_request = Some(request_digest);
            state.initial_selection = Some(structured.clone());
            structured
        } else {
            let targets = normalize_targets(&active.workspace_root, &request.targets)?;
            let omissions = request
                .upstream_omissions
                .iter()
                .map(|omission| ContextOmissionInput {
                    source: bounded_label(&omission.source_label),
                    reason: omission_reason_from_wit(omission.reason),
                })
                .collect::<Vec<_>>();
            let omission_summary = request
                .upstream_omission_overflow
                .as_ref()
                .map(omission_summary_from_wit)
                .transpose()?;
            let structured = active
                .provider
                .gather(&InitialContextInput {
                    turn: trogonai_harness_agent::context_contract::ContextTurnId::from_parts(
                        "wasm-host",
                        &turn.to_string(),
                    ),
                    workspace_root: &active.workspace_root,
                    access_scope: None,
                    targets: &targets,
                    omissions: &omissions,
                    omission_summary,
                    context_limits: &active.context_limits,
                    bounded_reconstruction: false,
                })
                .await;
            state.initial_request = Some(request_digest);
            state.initial_selection = Some(structured.clone());
            structured
        };
        let based_on = state.revision;
        drop(state);
        self.insert_selection(SelectionState {
            turn,
            based_on,
            context: structured.context,
            included: structured.included,
            omissions: structured.omissions,
            upstream_omissions: request
                .upstream_omissions
                .iter()
                .map(|item| bounded_label(&item.source_label))
                .collect(),
            upstream_omission_overflow: request.upstream_omission_overflow,
            truncations: structured.truncations,
            home_root: structured.home_root,
            targets: request.targets,
            initial: true,
            acknowledged: None,
        })
    }

    #[cfg(test)]
    pub(crate) async fn select(
        &self,
        turn: u32,
        targets: Vec<wit::InstructionTarget>,
    ) -> Result<u32, wit::ContextError> {
        self.select_request(
            turn,
            wit::LaterInstructionRequest {
                targets,
                prior_source_stamps: Vec::new(),
            },
        )
        .await
    }

    pub(crate) async fn select_request(
        &self,
        turn: u32,
        request: wit::LaterInstructionRequest,
    ) -> Result<u32, wit::ContextError> {
        let targets = request.targets;
        let active = Arc::clone(self.active_service()?);
        let normalized = normalize_targets(&active.workspace_root, &targets)?;
        let prior_revisions = bind_prior_stamps(&active.workspace_root, &normalized, request.prior_source_stamps)?;
        let turn_state = turn_state(&active, turn)?;
        let state = turn_state.lock().await;
        if !state.initial_acknowledged {
            return Err(wit::ContextError::Conflict);
        }
        let structured = if !active.instructions_enabled {
            StructuredProviderContext::default()
        } else {
            active
                .provider
                .select(&LaterContextInput {
                    prior_revisions: &prior_revisions,
                    delivered_revisions: &[],
                    turn: trogonai_harness_agent::context_contract::ContextTurnId::from_parts(
                        "wasm-host",
                        &turn.to_string(),
                    ),
                    workspace_root: &active.workspace_root,
                    access_scope: None,
                    targets: &normalized,
                    delivered_sources: &state.delivered_sources,
                    evaluated_endpoints: &state.evaluated_endpoints,
                    context_limits: &active.context_limits,
                })
                .await
        };
        let based_on = state.revision;
        drop(state);
        self.insert_selection(SelectionState {
            turn,
            based_on,
            context: structured.context,
            included: structured.included,
            omissions: structured.omissions,
            upstream_omissions: Vec::new(),
            upstream_omission_overflow: None,
            truncations: structured.truncations,
            home_root: structured.home_root,
            targets,
            initial: false,
            acknowledged: None,
        })
    }

    fn insert_selection(&self, selection: SelectionState) -> Result<u32, wit::ContextError> {
        let active = self.active_service()?;
        let mut resources = active.resources.lock().map_err(|_| wit::ContextError::Failed)?;
        if !resources.turns.contains_key(&selection.turn) {
            return Err(wit::ContextError::Conflict);
        }
        if resources.selections.len() >= MAX_CONTEXT_SELECTIONS {
            return Err(wit::ContextError::LimitExceeded);
        }
        let id = next_id(&mut resources)?;
        resources.selections.insert(id, selection);
        Ok(id)
    }

    pub(crate) fn read(&self, selection: u32) -> Result<wit::InstructionBatch, wit::ContextError> {
        let active = self.active_service()?;
        let resources = active.resources.lock().map_err(|_| wit::ContextError::Failed)?;
        let selection = resources
            .selections
            .get(&selection)
            .ok_or(wit::ContextError::Conflict)?;
        let home_root = selection.home_root.as_deref();
        Ok(wit::InstructionBatch {
            based_on: revision(selection.based_on),
            model_context: selection.context.content.clone(),
            included: selection
                .included
                .iter()
                .map(|included| included_to_wit(active, home_root, included))
                .collect(),
            evaluated_targets: selection.targets.clone(),
            unavailable_sources: selection
                .context
                .unavailable_sources
                .iter()
                .map(|stamp| wit::InstructionSourceStamp {
                    source_id: safe_source(active, home_root, &stamp.source).id,
                    content_revision: wit::Revision {
                        value: stamp.revision.as_bytes().to_vec(),
                    },
                })
                .collect(),
            omissions: selection
                .omissions
                .iter()
                .map(|omission| {
                    omission_to_wit(
                        active,
                        home_root,
                        omission,
                        if selection.upstream_omissions.contains(&omission.source) {
                            wit::DiagnosticOrigin::Upstream
                        } else {
                            wit::DiagnosticOrigin::Discovery
                        },
                    )
                })
                .collect(),
            omission_overflow: selection
                .upstream_omission_overflow
                .clone()
                .map(|summary| wit::OriginSummary {
                    origin: wit::DiagnosticOrigin::Upstream,
                    summary,
                })
                .into_iter()
                .collect(),
            truncations: selection
                .truncations
                .iter()
                .map(|truncation| wit::InstructionTruncation {
                    source: safe_source(active, home_root, &truncation.source),
                    observed_bytes: truncation.observed_bytes as u64,
                    included_bytes: truncation.included_bytes as u64,
                })
                .collect(),
            notices: selection.context.notices.clone(),
        })
    }

    pub(crate) fn acknowledge(&self, selection_id: u32) -> Result<wit::Revision, wit::ContextError> {
        let active = Arc::clone(self.active_service()?);
        let mut resources = active.resources.lock().map_err(|_| wit::ContextError::Failed)?;
        let selection = resources
            .selections
            .get(&selection_id)
            .ok_or(wit::ContextError::Conflict)?;
        if let Some(committed) = selection.acknowledged {
            return Ok(revision(committed));
        }
        let turn_state = Arc::clone(
            resources
                .turns
                .get(&selection.turn)
                .ok_or(wit::ContextError::Conflict)?,
        );
        let mut state = turn_state.try_lock().map_err(|_| wit::ContextError::Conflict)?;
        if state.revision != selection.based_on {
            return Err(wit::ContextError::Conflict);
        }
        let mut context = selection.context.clone();
        for withdrawn in &context.unavailable_sources {
            state.delivered_sources.retain(|source| *source != withdrawn.source);
        }
        state.delivered_sources.append(&mut context.delivered_sources);
        state.evaluated_endpoints.append(&mut context.evaluated_endpoints);
        state.revision = state.revision.checked_add(1).ok_or(wit::ContextError::LimitExceeded)?;
        if selection.initial {
            state.initial_acknowledged = true;
        }
        let committed = state.revision;
        let stored = resources
            .selections
            .get_mut(&selection_id)
            .ok_or(wit::ContextError::Conflict)?;
        stored.acknowledged = Some(committed);
        Ok(revision(committed))
    }

    pub(crate) fn drop_turn(&self, turn: u32) {
        if let Some(active) = &self.active
            && let Ok(mut resources) = active.resources.lock()
        {
            resources.turns.remove(&turn);
            resources.selections.retain(|_, selection| selection.turn != turn);
        }
    }

    pub(crate) fn drop_selection(&self, selection: u32) {
        if let Some(active) = &self.active
            && let Ok(mut resources) = active.resources.lock()
        {
            resources.selections.remove(&selection);
        }
    }

    pub(crate) async fn turn_facts(&self) -> Result<wit::TurnFacts, wit::ContextError> {
        let active = self.active_service()?;
        let cwd = Path::new(&active.workspace.cwd)
            .strip_prefix(&active.workspace_root)
            .ok()
            .map_or_else(|| ".".to_owned(), |path| path.to_string_lossy().into_owned());
        let repository = if active.workspace.git_available {
            let git = GitReader::new(active.host.file_system(), active.host.clock_source())
                .collect(&active.workspace_root)
                .await;
            wit::RepositoryObservation::Available(wit::RepositoryFacts {
                head: git.head.map(|head| match head {
                    HeadRef::Branch(value) => wit::RepositoryHead::Branch(value),
                    HeadRef::Ref(value) => wit::RepositoryHead::Reference(value),
                    HeadRef::Detached(value) => wit::RepositoryHead::Detached(value),
                }),
                worktree: match git.worktree {
                    WorktreeState::Dirty => wit::WorktreeObservation::Dirty,
                    WorktreeState::Unknown => wit::WorktreeObservation::Unknown,
                },
                identity: git.remote.map(|remote| wit::RepositoryIdentity {
                    host: remote.host().to_owned(),
                    owner: remote.owner().to_owned(),
                    name: remote.name().to_owned(),
                }),
            })
        } else {
            wit::RepositoryObservation::NotApplicable
        };
        Ok(wit::TurnFacts {
            cwd: wit::RelativePath { value: cwd },
            operating_system: active.host.operating_system_text().to_owned(),
            shell: trogonai_harness_agent::turn_context::shell_path(active.environment.as_ref()),
            ephemeral: active.workspace.ephemeral,
            repository,
            notices: Vec::new(),
        })
    }
}

fn next_id(resources: &mut ResourceState) -> Result<u32, wit::ContextError> {
    resources.next = resources.next.checked_add(1).ok_or(wit::ContextError::LimitExceeded)?;
    Ok(resources.next)
}

fn ensure_turn(active: &ActiveContextService, turn: u32) -> Result<(), wit::ContextError> {
    let resources = active.resources.lock().map_err(|_| wit::ContextError::Failed)?;
    resources
        .turns
        .contains_key(&turn)
        .then_some(())
        .ok_or(wit::ContextError::Conflict)
}

fn turn_state(active: &ActiveContextService, turn: u32) -> Result<Arc<AsyncMutex<TurnState>>, wit::ContextError> {
    let resources = active.resources.lock().map_err(|_| wit::ContextError::Failed)?;
    resources.turns.get(&turn).cloned().ok_or(wit::ContextError::Conflict)
}

fn normalize_targets(
    root: &Path,
    targets: &[wit::InstructionTarget],
) -> Result<Vec<ApplicableTarget>, wit::ContextError> {
    targets
        .iter()
        .map(|target| {
            let relative = Path::new(&target.path.value);
            if relative.is_absolute()
                || relative.components().any(|component| {
                    matches!(
                        component,
                        Component::ParentDir | Component::RootDir | Component::Prefix(_)
                    )
                })
            {
                return Err(wit::ContextError::InvalidTarget);
            }
            Ok(ApplicableTarget {
                path: root.join(relative).to_string_lossy().into_owned(),
                kind: match target.kind {
                    wit::TargetKind::File => TargetEntryKind::File,
                    wit::TargetKind::Directory => TargetEntryKind::Directory,
                },
            })
        })
        .collect()
}

fn request_digest(request: &wit::InitialInstructionRequest) -> [u8; 32] {
    let mut digest = Sha256::new();
    for target in &request.targets {
        digest.update(target.path.value.as_bytes());
        digest.update([match target.kind {
            wit::TargetKind::File => 0,
            wit::TargetKind::Directory => 1,
        }]);
    }
    for omission in &request.upstream_omissions {
        digest.update(omission.source_label.as_bytes());
        digest.update([omission.reason as u8]);
    }
    digest.finalize().into()
}

fn bounded_label(label: &str) -> String {
    trogonai_harness_text::prefix_by_bytes(label, 256).to_owned()
}

fn omission_summary_from_wit(summary: &wit::OmissionSummary) -> Result<ContextOmissionSummary, wit::ContextError> {
    let digest: [u8; 32] = summary
        .digest
        .value
        .as_slice()
        .try_into()
        .map_err(|_| wit::ContextError::Failed)?;
    let mut reason_counts = [0usize; OmissionReason::COUNT];
    let mut omitted_count = 0usize;
    for count in &summary.counts {
        let reason = omission_reason_from_wit(count.reason);
        let amount = usize::try_from(count.count).unwrap_or(usize::MAX);
        let slot = &mut reason_counts[reason.index()];
        *slot = slot.saturating_add(amount);
        omitted_count = omitted_count.saturating_add(amount);
    }
    if omitted_count == 0 {
        return Err(wit::ContextError::Failed);
    }
    Ok(ContextOmissionSummary {
        omitted_count,
        reason_counts,
        digest,
    })
}

fn omission_reason_from_wit(reason: wit::OmissionReason) -> OmissionReason {
    match reason {
        wit::OmissionReason::HomeUnavailable => OmissionReason::HomeUnavailable,
        wit::OmissionReason::WorkspaceOutsideHome => OmissionReason::HomeOutsideWorkspace,
        wit::OmissionReason::UnsafeTarget => OmissionReason::UnsafeTarget,
        wit::OmissionReason::Unreadable => OmissionReason::Unreadable,
        wit::OmissionReason::Oversized => OmissionReason::Oversized,
        wit::OmissionReason::NonRegular => OmissionReason::NonRegular,
        wit::OmissionReason::Symlink => OmissionReason::Symlink,
        wit::OmissionReason::SelectionCap => OmissionReason::SelectionCap,
        wit::OmissionReason::TotalLimit => OmissionReason::TotalLimit,
    }
}

fn revision(value: u64) -> wit::Revision {
    let mut digest = Sha256::new();
    digest.update(b"trogonai.context.revision\0");
    digest.update(value.to_be_bytes());
    wit::Revision {
        value: digest.finalize().to_vec(),
    }
}

fn included_to_wit(
    active: &ActiveContextService,
    home_root: Option<&str>,
    included: &trogonai_harness_agent::project_context::IncludedInstructionMetadata,
) -> wit::IncludedInstruction {
    wit::IncludedInstruction {
        source: safe_source(active, home_root, &included.source),
        scope: match &included.scope {
            InstructionScopeMetadata::Global => wit::InstructionScope::Global,
            InstructionScopeMetadata::Ancestor(distance) => wit::InstructionScope::Ancestor(*distance),
            InstructionScopeMetadata::Workspace => wit::InstructionScope::Workspace,
            InstructionScopeMetadata::Subtree(path) => {
                let relative = Path::new(path)
                    .strip_prefix(&active.workspace_root)
                    .ok()
                    .map_or_else(String::new, |path| path.to_string_lossy().into_owned());
                wit::InstructionScope::Subtree(wit::RelativePath { value: relative })
            }
        },
        content_revision: wit::Revision {
            value: included.content_revision.to_vec(),
        },
        span: wit::TextSpan {
            start_byte: included.start_byte as u64,
            end_byte: included.end_byte as u64,
        },
        included_bytes: included.included_bytes as u64,
    }
}

fn bind_prior_stamps(
    workspace_root: &Path,
    normalized: &[ApplicableTarget],
    stamps: Vec<wit::InstructionSourceStamp>,
) -> Result<Vec<trogonai_harness_types::context_note::ContextSourceStamp>, wit::ContextError> {
    let mut candidates = Vec::new();
    for target in normalized {
        let path = Path::new(&target.path);
        let mut directory = if target.kind == TargetEntryKind::Directory {
            Some(path)
        } else {
            path.parent()
        };
        while let Some(scope) = directory.filter(|scope| scope.starts_with(workspace_root)) {
            let source = scope.join("AGENTS.md").to_string_lossy().into_owned();
            if !candidates.contains(&source) {
                candidates.push(source);
            }
            directory = scope.parent();
        }
    }
    let mut prior_revisions = Vec::new();
    for stamp in stamps {
        let revision: [u8; 32] = stamp
            .content_revision
            .value
            .try_into()
            .map_err(|_| wit::ContextError::InvalidTarget)?;
        let Some(source) = candidates.iter().find(|source| source_id(source) == stamp.source_id) else {
            continue;
        };
        let stamp = trogonai_harness_types::context_note::ContextSourceStamp {
            source: source.clone(),
            revision: trogonai_harness_types::hash::ContentHash::from_bytes(revision),
        };
        if !prior_revisions.contains(&stamp) {
            prior_revisions.push(stamp);
        }
    }
    Ok(prior_revisions)
}

fn safe_source(active: &ActiveContextService, home_root: Option<&str>, source: &str) -> wit::InstructionSource {
    wit::InstructionSource {
        id: source_id(source),
        label: safe_label(active, home_root, source),
    }
}

/// `source` as the guest may see it: relative to the workspace, `~/` under
/// home (as the provider resolved it or as configured), `../` above the
/// workspace, or only its name.
fn safe_label(active: &ActiveContextService, home_root: Option<&str>, source: &str) -> String {
    let homes: Vec<&str> = home_root
        .into_iter()
        .chain(Some(active.workspace.home.as_str()).filter(|home| !home.is_empty()))
        .collect();
    bounded_label(&relative_path(source, &active.workspace_root, &homes))
}

fn source_id(source: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"trogonai.context.source\0");
    digest.update(source.as_bytes());
    trogonai_harness_types::hex::encode(&digest.finalize())
}

fn omission_to_wit(
    active: &ActiveContextService,
    home_root: Option<&str>,
    omission: &ContextOmissionInput,
    origin: wit::DiagnosticOrigin,
) -> wit::InstructionOmission {
    let reason = match omission.reason {
        OmissionReason::HomeUnavailable => wit::OmissionReason::HomeUnavailable,
        OmissionReason::HomeOutsideWorkspace => wit::OmissionReason::WorkspaceOutsideHome,
        OmissionReason::UnsafeTarget => wit::OmissionReason::UnsafeTarget,
        OmissionReason::Unreadable => wit::OmissionReason::Unreadable,
        OmissionReason::Oversized => wit::OmissionReason::Oversized,
        OmissionReason::NonRegular => wit::OmissionReason::NonRegular,
        OmissionReason::Symlink => wit::OmissionReason::Symlink,
        OmissionReason::SelectionCap => wit::OmissionReason::SelectionCap,
        OmissionReason::TotalLimit => wit::OmissionReason::TotalLimit,
    };
    let mut digest = Sha256::new();
    digest.update(b"trogonai.context.omission-source\0");
    digest.update(omission.source.as_bytes());
    wit::InstructionOmission {
        source: wit::InstructionSource {
            id: trogonai_harness_types::hex::encode(&digest.finalize()),
            // The guest has no use for the machine's layout, and a path it
            // was not given cannot leak.
            label: safe_label(active, home_root, &omission.source),
        },
        reason,
        origin,
    }
}

#[cfg(test)]
mod tests;
