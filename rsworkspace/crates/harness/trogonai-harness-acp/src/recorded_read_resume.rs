//! Explicit host readmission for the bounded anonymous recorded-read profile.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use trogonai_harness_agent::portable_journal::{InputDisposition, InputKind, Journal, JournalError, JournalState};
use trogonai_harness_contracts::provider::StreamProvider;
use trogonai_harness_contracts::{HostToolEffect, HostToolReplayPolicy, Tool, ToolRisk, ToolSpec};
use trogonai_harness_host::handoff::ClaimAccess;
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_session::durable_state::{RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState};
use trogonai_harness_tooling::{Modes, ToolPolicy};
use trogonai_harness_types::{FileEvidenceAction, ModelRecoveryCause, PersistedToolStatus};

use crate::active_session::{SessionSettings, WasmSession};
use crate::prompt_seam::PromptHandles;
use crate::worker_handoff::WorkerAuthority;

/// Whether a recovered session may run `tool` again for a read it cannot
/// account for.
///
/// A tool the host runs in process can always be asked again. One the
/// embedding executes, such as a tool component, qualifies only when it
/// declares that it reads and that repeating a call is safe.
fn replays_reads_safely(tool: &dyn Tool) -> bool {
    tool.host_execution_policy().is_none_or(|policy| {
        policy.effect() == HostToolEffect::ReadOnly && policy.replay() == HostToolReplayPolicy::Idempotent
    })
}

pub(crate) struct RecordedReadReadmission {
    owner: Weak<Cell<u64>>,
    generation: u64,
    authority: WorkerAuthority,
    state: JournalState,
    profile: Profile,
}

struct Profile {
    settings: SessionSettings,
    canonical: WasmSession,
    provider: Arc<dyn StreamProvider>,
    modes: Modes,
    tools: Vec<(Arc<dyn Tool>, ToolSpec)>,
}

fn same_settings(a: &SessionSettings, b: &SessionSettings) -> bool {
    a.provider == b.provider
        && a.model == b.model
        && a.mode == b.mode
        && a.workspace_root == b.workspace_root
        && a.authorization == b.authorization
        && a.api_key == b.api_key
        && a.credential_source == b.credential_source
        && a.credential_refresh_after_ms == b.credential_refresh_after_ms
        && a.account_id == b.account_id
        && a.agent_step_limit == b.agent_step_limit
        && a.turn_tokens == b.turn_tokens
        && a.max_tool_result_bytes == b.max_tool_result_bytes
        && a.fast_mode == b.fast_mode
        && a.service_tier == b.service_tier
        && a.provider_routing == b.provider_routing
        && a.effort == b.effort
        && a.first_call_tool_choice == b.first_call_tool_choice
        && a.permission_mode == b.permission_mode
        && a.permission_rules == b.permission_rules
        && a.session_grants == b.session_grants
}

fn connection_matches<T>(handles: &PromptHandles<T>, settings: &SessionSettings) -> bool {
    let connection = handles.connection.borrow();
    connection.provider == settings.provider
        && connection.selected_model.as_ref() == Some(&settings.model)
        && connection.workspace_root.as_ref() == Some(&settings.workspace_root)
        && connection.workspace_access.directories().is_empty()
        && connection.host_tools_manifest.is_none()
        && connection.subagent_store.is_none()
        && connection.subagent_backend_factory.is_none()
}

impl Profile {
    fn capture<T>(handles: &PromptHandles<T>) -> Result<Self, JournalError> {
        let settings = handles.session.settings().clone();
        let canonical = handles.session.wasm.borrow().clone().ok_or(JournalError::Invalid)?;
        let configured = &handles.cfg;
        if !settings.authorization.is_host_managed()
            || settings.api_key.is_some()
            || settings.credential_source.is_some()
            || settings.account_id.is_some()
            || settings.fast_mode
            || !configured.allow_native_tools
            || configured.allow_acp_mcp
            || !configured.saved_directories_suppressed
            || !configured.additional_directories.is_empty()
            || handles.mcp_broker.is_some()
            || handles.session.mcp.is_live()
            || handles.session.store.is_some()
            || handles.session.log.is_writable()
            || canonical.revision.is_none()
            || canonical.state.id != handles.session.session_id
            || canonical.state.workspace_root.as_path() != settings.workspace_root.as_path()
            || canonical.state.origin_workspace_root.as_path() != settings.workspace_root.as_path()
            || canonical.state.recovery_checkpoint.is_some()
            || canonical.state.subagent_child
            || handles.workspace_root.as_ref() != Some(&settings.workspace_root)
            || configured.mode_registry.lookup(&settings.mode).is_none_or(|mode| {
                mode.tool_policy() != ToolPolicy::ReadOnly || mode.permission_mode() != settings.permission_mode
            })
            || configured
                .mode_registry
                .read_only_tools()
                .names()
                .any(|name| !trogonai_harness_tools::builtin_tools::READ_ONLY_TOOL_NAMES.contains(&name.as_str()))
        {
            return Err(JournalError::Invalid);
        }
        if !connection_matches(handles, &settings) || !handles.workspace_access.directories().is_empty() {
            return Err(JournalError::Invalid);
        }
        let provider = configured.stream_provider.clone().ok_or(JournalError::Invalid)?;
        // The reads resume where the session works, not where the launch began.
        let registry = configured
            .active_tools_at(settings.workspace_root.as_path())
            .map_err(|_| JournalError::Invalid)?;
        let tools = registry
            .tools()
            .cloned()
            .map(|tool| {
                let spec = tool.spec().clone();
                (tool, spec)
            })
            .collect::<Vec<_>>();
        if provider.host_binding().is_some()
            || tools.is_empty()
            || tools.iter().any(|(tool, spec)| {
                spec.risk != ToolRisk::ReadOnly
                    || !trogonai_harness_tools::builtin_tools::READ_ONLY_TOOL_NAMES.contains(&spec.name.as_str())
                    || !configured.mode_registry.read_only_tools().contains(&spec.name)
                    || tool.is_provider_executed()
                    || !replays_reads_safely(tool.as_ref())
            })
        {
            return Err(JournalError::Invalid);
        }
        Ok(Self {
            settings,
            canonical,
            provider,
            modes: configured.mode_registry.clone(),
            tools,
        })
    }

    fn matches(&self, other: &Self) -> bool {
        same_settings(&self.settings, &other.settings)
            && self.canonical.state == other.canonical.state
            && self.canonical.revision == other.canonical.revision
            && Arc::ptr_eq(&self.provider, &other.provider)
            && self.modes == other.modes
            && self.tools.len() == other.tools.len()
            && self
                .tools
                .iter()
                .zip(&other.tools)
                .all(|((tool, spec), (current, current_spec))| Arc::ptr_eq(tool, current) && spec == current_spec)
    }
}

impl RecordedReadReadmission {
    pub(crate) async fn admit<T: HttpTransport + Clone + 'static>(
        handles: &PromptHandles<T>,
        authority: WorkerAuthority,
        generation: u64,
    ) -> Result<Self, JournalError> {
        let profile = Profile::capture(handles)?;
        let state = handles.session.journal.state().await.ok_or(JournalError::Invalid)?;
        validate_state(handles, &state, &profile)?;
        if generation == u64::MAX {
            return Err(JournalError::Invalid);
        }
        let grant = Self {
            owner: Rc::downgrade(&handles.session.journal.recorded_read_generation),
            generation,
            authority,
            state,
            profile,
        };
        let checkpoint = grant
            .state
            .open_turn()
            .ok_or(JournalError::Invalid)?
            .resume_checkpoint();
        grant.validate(handles, &checkpoint).await?;
        Ok(grant)
    }

    pub(crate) fn matches_journal(&self, journal: &crate::session_journal::SessionJournal) -> bool {
        self.generation == journal.recorded_read_generation.get()
            && self.owner.ptr_eq(&Rc::downgrade(&journal.recorded_read_generation))
    }

    pub(crate) fn matches_request(&self, request: &crate::prompt_seam::PromptRequest) -> bool {
        request.mode == self.profile.settings.mode && request.permission_mode == self.profile.settings.permission_mode
    }

    pub(crate) fn matches_authority(&self, authority: &WorkerAuthority) -> bool {
        self.authority.is(&authority.store, &authority.claim)
    }

    pub(crate) async fn validate<T: HttpTransport + Clone + 'static>(
        &self,
        handles: &PromptHandles<T>,
        checkpoint: &RecoveryCheckpoint,
    ) -> Result<(), JournalError> {
        let (store, claim) = handles
            .session
            .journal
            .worker_authority()
            .ok_or(JournalError::Invalid)?;
        if !self.matches_journal(&handles.session.journal)
            || !self.authority.is(&store, &claim)
            || handles.session.cancel_token.is_cancelled()
            || !self.profile.matches(&Profile::capture(handles)?)
            || self
                .state
                .open_turn()
                .is_none_or(|open| &open.resume_checkpoint() != checkpoint)
        {
            return Err(JournalError::Invalid);
        }
        self.authority.journal_check()?;
        self.authority
            .store
            .confirm_claim(&claim, ClaimAccess::Execution)
            .await
            .map_err(|_| JournalError::Invalid)?;
        let loaded = Journal::open(Arc::new(self.authority.clone()), claim.journal_id().clone()).await?;
        if loaded.state() != &self.state || handles.session.journal.state().await.as_ref() != Some(&self.state) {
            return Err(JournalError::Invalid);
        }
        validate_state(handles, &self.state, &self.profile)?;
        let (current_store, current_claim) = handles
            .session
            .journal
            .worker_authority()
            .ok_or(JournalError::Invalid)?;
        if !self.matches_journal(&handles.session.journal)
            || !self.authority.is(&current_store, &current_claim)
            || handles.session.cancel_token.is_cancelled()
            || !self.profile.matches(&Profile::capture(handles)?)
        {
            return Err(JournalError::Invalid);
        }
        self.authority.journal_check()
    }
}

/// One text part of the recorded follow-up input, as encoded in the journal.
#[derive(serde::Serialize)]
struct TextPart<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    text: &'a str,
}

fn validate_state<T>(handles: &PromptHandles<T>, state: &JournalState, profile: &Profile) -> Result<(), JournalError> {
    let baseline = &profile.canonical.state;
    let open = state.open_turn().ok_or(JournalError::Invalid)?;
    if open.is_yielded()
        || open.ambiguous_calls().next().is_some()
        || state.context_history_start() != 0
        || baseline.history.context_start() != 0
        || state.history() != baseline.history.turns()
        || !state.authenticates_history(baseline.history.turns(), 0)
        || !state.external_operations().is_empty()
        || state.subscriptions() != &Default::default()
        || state.history().iter().any(|turn| {
            turn.user()
                .is_some_and(|user| !user.images.is_empty() || user.work_id.is_some())
                || turn.execution().is_some_and(|execution| {
                    execution.tool_steps.iter().any(|step| {
                        step.tool_results.iter().any(|result| {
                            result.memory.has_images()
                                || result.memory.images_unavailable()
                                || result.memory.image_handle().is_some()
                        })
                    })
                })
        })
    {
        return Err(JournalError::Invalid);
    }
    {
        let runtime = handles.session.runtime.borrow();
        if runtime.history() != state.history() || runtime.context_history_start() != 0 {
            return Err(JournalError::Invalid);
        }
    }
    let checkpoint = open.resume_checkpoint();
    if checkpoint.disposition != RecoveryCheckpointDisposition::Continuable
        || checkpoint.cause == ModelRecoveryCause::CompactionPrepared
        || matches!(
            checkpoint.tool_state,
            RecoveryToolState::Uncertain | RecoveryToolState::ProvenUnexecuted
        )
        || checkpoint.authority.credential_source.is_some()
        || checkpoint.authority.credential_identity.is_some()
        || checkpoint.authority.model != profile.settings.model
        || checkpoint.authority.provider != profile.settings.provider
        || checkpoint.requested_fast_mode
        || checkpoint.fast_mode
        || checkpoint.assistant_source.as_str() != Some("")
        || !checkpoint.user.images.is_empty()
        || checkpoint.user.work_id.is_some()
        || !checkpoint.execution.external_observations.is_empty()
    {
        return Err(JournalError::Invalid);
    }
    let mut calls = HashSet::new();
    for step in &checkpoint.execution.tool_steps {
        if step.provider_replay.is_some() || step.tool_results.len() != step.tool_calls.len() {
            return Err(JournalError::Invalid);
        }
        for call in &step.tool_calls {
            if !calls.insert(&call.id)
                || !matches!(&call.provenance, trogonai_harness_types::chat::Provenance::Local)
                || !profile.tools.iter().any(|(_, spec)| spec.name == call.name)
                || !serde_json::from_str::<serde_json::Value>(&call.arguments_json).is_ok_and(|value| value.is_object())
            {
                return Err(JournalError::Invalid);
            }
            let mut results = step.tool_results.iter().filter(|result| result.call == call.id);
            let result = results.next().ok_or(JournalError::Invalid)?;
            if results.next().is_some()
                || result.tool_name != call.name
                || result.status != PersistedToolStatus::Success
                || result.provider_native
                || result.memory.has_images()
                || result.memory.images_unavailable()
                || result.memory.image_handle().is_some()
            {
                return Err(JournalError::Invalid);
            }
        }
    }
    if calls.is_empty()
        || checkpoint.execution.files.iter().any(|file| {
            !calls.contains(&file.call)
                || file.new_path.is_some()
                || file.status != PersistedToolStatus::Success
                || !checkpoint
                    .execution
                    .tool_steps
                    .iter()
                    .flat_map(|step| &step.tool_calls)
                    .any(|call| call.id == file.call && call.name == file.tool_name)
                || !matches!(
                    file.action,
                    FileEvidenceAction::Read | FileEvidenceAction::List | FileEvidenceAction::Search
                )
        })
    {
        return Err(JournalError::Invalid);
    }
    let current = state
        .inputs()
        .iter()
        .filter(|input| input.turn == checkpoint.turn_id && input.disposition == InputDisposition::Placed)
        .collect::<Vec<_>>();
    if current.len() != 1
        || current[0].input.kind != InputKind::FollowUp
        || current[0].input.operation.is_some()
        || current[0].input.text
            != serde_json::to_string(&[TextPart {
                kind: "text",
                text: checkpoint.user.text.as_str(),
            }])
            .map_err(|_| JournalError::Invalid)?
        || !state.pending_text_only()
    {
        return Err(JournalError::Invalid);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
