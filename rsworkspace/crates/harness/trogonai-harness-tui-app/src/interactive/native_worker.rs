use super::*;

use trogonai_harness_agent::app_worker_runtime::{ModalState, Runtime, WorkerSurface};
use trogonai_harness_agent::prompt_queue::{SkillBinding, SkillDisplaySpan};
use trogonai_harness_agent::worker_state::{PendingQuestionBatchSnapshot, StateSnapshot};
use trogonai_harness_contracts::SessionGrant;
use trogonai_harness_core::app::AppRuntimeComposition;
use trogonai_harness_core::app_callbacks::{Bindings, CallbackApplication};
use trogonai_harness_interaction::app_worker_runtime::AssistantTextDrainResult;
use trogonai_harness_output::tool_activity::{LifecycleSnapshot, LifecycleTransition, ToolPresentationRecord};
use trogonai_harness_render::facade::RESET_STYLE;
use trogonai_harness_text::DiffEntryPayload;
use trogonai_harness_text::diff::{FormatStyles, format_persisted_change_payload};
use trogonai_harness_types::{CommittedFileContent, CommittedFilePresentation, PersistedToolStatus};

#[derive(Clone)]
struct ReplayOwner {
    directory: Arc<dyn PrivateDirHandle>,
    display_path: String,
}

impl ReplayOwner {
    async fn capability(
        &self,
        mode: trogonai_harness_session::child_store::Mode,
    ) -> Result<SessionChildCapability, trogonai_harness_tooling::command_replay::SpoolError> {
        SessionChildCapability::init(Arc::clone(&self.directory), self.display_path.clone(), mode)
            .await
            .map_err(spool_error)
    }
}

fn current_replay_owner(
    writable: &Mutex<Option<trogonai_harness_session::NativeWritableSession>>,
) -> Result<ReplayOwner, trogonai_harness_tooling::command_replay::SpoolError> {
    let mut writable = writable
        .lock()
        .map_err(|_| spool_refused("writable session lock poisoned"))?;
    let writable = writable
        .as_mut()
        .ok_or_else(|| spool_refused("session replay requires its writable owner"))?;
    let display_path = writable
        .child_capability()
        .map_err(spool_refused)?
        .display_session_path()
        .to_owned();
    Ok(ReplayOwner {
        directory: Arc::clone(writable.store().handle()),
        display_path,
    })
}

pub(super) struct SessionCommandArtifacts {
    owner: Result<ReplayOwner, String>,
    clock: Arc<dyn Clock>,
    tracer: Arc<Tracer>,
}

impl SessionCommandArtifacts {
    pub(super) fn capture(
        writable: &Mutex<Option<trogonai_harness_session::NativeWritableSession>>,
        clock: Arc<dyn Clock>,
        tracer: Arc<Tracer>,
    ) -> Self {
        Self {
            owner: current_replay_owner(writable).map_err(|error| error.to_string()),
            clock,
            tracer,
        }
    }
}

impl std::fmt::Debug for SessionCommandArtifacts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionCommandArtifacts")
            .field("captured_owner", &self.owner.is_ok())
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl trogonai_harness_tooling::command_artifact::CommandArtifacts for SessionCommandArtifacts {
    async fn create(
        &self,
    ) -> Result<
        Box<dyn trogonai_harness_tooling::command_artifact::CommandArtifact + '_>,
        trogonai_harness_tooling::command_artifact::ArtifactError,
    > {
        let owner = self
            .owner
            .as_ref()
            .map_err(|error| trogonai_harness_tooling::command_artifact::ArtifactError::Unavailable(error.clone()))?;
        let artifacts = trogonai_harness_tools::managed_artifacts::ManagedArtifacts::of(
            Arc::clone(&owner.directory),
            owner.display_path.clone(),
            self.clock.as_ref(),
            self.tracer.as_ref(),
        );
        Ok(Box::new(artifacts.create_artifact().await?))
    }
}

pub(super) struct SessionReplayStore {
    writable: Arc<Mutex<Option<trogonai_harness_session::NativeWritableSession>>>,
    entropy: Arc<dyn Entropy>,
    owners: Mutex<std::collections::HashMap<trogonai_harness_types::ArtifactHandle, ReplayOwner>>,
}

impl SessionReplayStore {
    pub(super) fn new(
        writable: Arc<Mutex<Option<trogonai_harness_session::NativeWritableSession>>>,
        entropy: Arc<dyn Entropy>,
    ) -> Self {
        Self {
            writable,
            entropy,
            owners: Mutex::new(std::collections::HashMap::new()),
        }
    }

    fn current_owner(&self) -> Result<ReplayOwner, trogonai_harness_tooling::command_replay::SpoolError> {
        current_replay_owner(&self.writable)
    }

    fn owner(
        &self,
        handle: &trogonai_harness_types::ArtifactHandle,
    ) -> Result<ReplayOwner, trogonai_harness_tooling::command_replay::SpoolError> {
        self.owners
            .lock()
            .map_err(|_| spool_refused("replay owner lock poisoned"))?
            .get(handle)
            .cloned()
            .ok_or_else(|| spool_refused("replay descriptor has no captured session owner"))
    }
}

fn spool_refused(error: impl ToString) -> trogonai_harness_tooling::command_replay::SpoolError {
    trogonai_harness_tooling::command_replay::SpoolError::Refused(error.to_string())
}

fn spool_error(
    error: trogonai_harness_session::child_store::ChildStoreError,
) -> trogonai_harness_tooling::command_replay::SpoolError {
    match error {
        trogonai_harness_session::child_store::ChildStoreError::AlreadyExists => {
            trogonai_harness_tooling::command_replay::SpoolError::AlreadyExists
        }
        trogonai_harness_session::child_store::ChildStoreError::NotFound => {
            trogonai_harness_tooling::command_replay::SpoolError::NotFound
        }
        error => spool_refused(error),
    }
}

fn spool_name(
    handle: &trogonai_harness_types::ArtifactHandle,
) -> Result<ManagedName, trogonai_harness_tooling::command_replay::SpoolError> {
    ManagedName::new(handle.as_str()).map_err(spool_error)
}

struct SessionReplayFile(trogonai_harness_session::child_store::ManagedFile);

#[async_trait]
impl trogonai_harness_tooling::command_replay::ReplaySpoolFile for SessionReplayFile {
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), trogonai_harness_tooling::command_replay::SpoolError> {
        self.0.write_all(bytes).await.map_err(spool_error)
    }
    async fn sync(&mut self) -> Result<(), trogonai_harness_tooling::command_replay::SpoolError> {
        self.0.sync().await.map_err(spool_error)
    }
    async fn size_bytes(&mut self) -> Result<usize, trogonai_harness_tooling::command_replay::SpoolError> {
        let size = self.0.handle().stat().await.map_err(spool_refused)?.size;
        usize::try_from(size).map_err(spool_refused)
    }
    async fn read_range(
        &mut self,
        offset: usize,
        len: usize,
    ) -> Result<Vec<u8>, trogonai_harness_tooling::command_replay::SpoolError> {
        self.0
            .read_range(u64::try_from(offset).map_err(spool_refused)?, len)
            .await
            .map_err(spool_error)
    }
}

#[async_trait]
impl trogonai_harness_tooling::command_replay::ReplaySpoolStore for SessionReplayStore {
    async fn create_spool(
        &self,
    ) -> Result<
        (
            trogonai_harness_types::ArtifactHandle,
            Box<dyn trogonai_harness_tooling::command_replay::ReplaySpoolFile>,
        ),
        trogonai_harness_tooling::command_replay::SpoolError,
    > {
        let owner = self.current_owner()?;
        let mut capability = owner
            .capability(trogonai_harness_session::child_store::Mode::Writable)
            .await?;
        let mut nonce = [0; 16];
        self.entropy.fill(&mut nonce);
        let name = format!("command-replay-{}.bin", trogonai_harness_types::hex::encode(&nonce));
        let handle =
            trogonai_harness_types::ArtifactHandle::new(name, trogonai_harness_tooling::command_replay::SPOOL_SUFFIX)
                .map_err(spool_refused)?;
        let file = capability
            .create_exclusive_file(ManagedChildKind::CommandArtifacts, &spool_name(&handle)?)
            .await
            .map_err(spool_error)?;
        self.owners
            .lock()
            .map_err(|_| spool_refused("replay owner lock poisoned"))?
            .insert(handle.clone(), owner);
        Ok((handle, Box::new(SessionReplayFile(file))))
    }
    async fn open_spool(
        &self,
        handle: &trogonai_harness_types::ArtifactHandle,
    ) -> Result<
        Box<dyn trogonai_harness_tooling::command_replay::ReplaySpoolFile>,
        trogonai_harness_tooling::command_replay::SpoolError,
    > {
        let mut capability = self
            .owner(handle)?
            .capability(trogonai_harness_session::child_store::Mode::ReadOnly)
            .await?;
        let file = capability
            .open_file_read_only(ManagedChildKind::CommandArtifacts, &spool_name(handle)?)
            .await
            .map_err(spool_error)?;
        Ok(Box::new(SessionReplayFile(file)))
    }
    async fn rename(
        &self,
        from: &trogonai_harness_types::ArtifactHandle,
        to: &trogonai_harness_types::ArtifactHandle,
    ) -> Result<(), trogonai_harness_tooling::command_replay::SpoolError> {
        let owner = self.owner(from)?;
        let mut capability = owner
            .capability(trogonai_harness_session::child_store::Mode::Writable)
            .await?;
        let result = capability
            .rename(ManagedChildKind::CommandArtifacts, &spool_name(from)?, &spool_name(to)?)
            .await;
        if result.is_ok()
            || matches!(
                result,
                Err(trogonai_harness_session::child_store::ChildStoreError::CommitIndeterminate)
            )
        {
            let mut owners = self
                .owners
                .lock()
                .map_err(|_| spool_refused("replay owner lock poisoned"))?;
            owners.insert(to.clone(), owner);
            if result.is_ok() {
                owners.remove(from);
            }
        }
        result.map_err(spool_error)
    }
    async fn delete(
        &self,
        handle: &trogonai_harness_types::ArtifactHandle,
    ) -> Result<(), trogonai_harness_tooling::command_replay::SpoolError> {
        let mut capability = self
            .owner(handle)?
            .capability(trogonai_harness_session::child_store::Mode::Writable)
            .await?;
        capability
            .delete(ManagedChildKind::CommandArtifacts, &spool_name(handle)?)
            .await
            .map_err(spool_error)?;
        self.owners
            .lock()
            .map_err(|_| spool_refused("replay owner lock poisoned"))?
            .remove(handle);
        Ok(())
    }
    async fn has_indeterminate_entry(&self, handle: &trogonai_harness_types::ArtifactHandle) -> bool {
        let Ok(owner) = self.owner(handle) else {
            return false;
        };
        let Ok(mut capability) = owner
            .capability(trogonai_harness_session::child_store::Mode::ReadOnly)
            .await
        else {
            return false;
        };
        let Ok(name) = spool_name(handle) else {
            return false;
        };
        capability.stat(ManagedChildKind::CommandArtifacts, &name).await.is_ok()
    }
}

pub(super) async fn replay_saved_session(
    runtime: &NativeAppRuntimeComposition<'_>,
    state: &trogonai_harness_session::DurableSessionState,
) -> Result<(), String> {
    let (handle, path) = {
        let mut writable = runtime.writable.lock().map_err(|_| "writable session lock poisoned")?;
        let writable = writable.as_mut().ok_or("resumed writable session is unavailable")?;
        let path = writable
            .child_capability()
            .map_err(|error| error.to_string())?
            .display_session_path()
            .to_owned();
        (Arc::clone(writable.store().handle()), path)
    };
    let mut artifacts =
        SessionChildCapability::init(handle, path, trogonai_harness_session::child_store::Mode::ReadOnly)
            .await
            .map_err(|error| error.to_string())?;
    let now = UnixMillis::from_system_time(runtime.clock.now())
        .unwrap_or(UnixMillis::new(0))
        .as_millis();
    let mut projection = {
        let transcript = runtime
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned")?;
        trogonai_harness_render::resume_projection::ResumeProjection::init_empty(&transcript, now, 1)
    };
    let workspace_root = runtime.workspace_root.to_string_lossy().into_owned();
    *runtime.historical_session_labels.borrow_mut() =
        trogonai_harness_core::app_session_runtime::HistoricalSessionLabels::new(workspace_root.clone());
    let mut saved_outputs = trogonai_harness_tooling::saved_output_sources::SavedOutputSources::new();
    let mut turns = state.history.turns().to_vec();
    if let Some(checkpoint) = &state.recovery_checkpoint {
        turns.push(checkpoint.interrupted_turn());
    }
    if turns.is_empty() {
        projection
            .append_notice(SemanticNotice::new(
                "session",
                trogonai_harness_types::NoticeTone::Neutral,
                "This session has no turns yet.",
            ))
            .map_err(|error| error.to_string())?;
    }
    for turn in &turns {
        let (user, execution, assistant) = match turn {
            HistoryTurn::CompactedSummary(summary) => {
                projection
                    .append_notice(SemanticNotice::new(
                        "session",
                        trogonai_harness_types::NoticeTone::Neutral,
                        trogonai_harness_session::history_context::format_compacted_continuation_message(
                            &summary.summary,
                        ),
                    ))
                    .map_err(|error| error.to_string())?;
                continue;
            }
            HistoryTurn::Assistant(turn) => (&turn.user, &turn.execution, Some(turn.assistant.as_str())),
            HistoryTurn::Interrupted(turn) => (&turn.user, &turn.execution, turn.assistant.as_deref()),
        };
        projection
            .append_user_turn(user.clone())
            .map_err(|error| error.to_string())?;
        for boundary in 0..=execution.tool_steps.len() {
            for steering in execution
                .steering
                .iter()
                .filter(|item| item.after_tool_steps == boundary)
            {
                if let Some(prefix) = &steering.assistant_prefix {
                    projection
                        .append_assistant_text(prefix)
                        .map_err(|error| error.to_string())?;
                }
                projection
                    .append_user_turn(trogonai_harness_types::UserTurn::new(&steering.text))
                    .map_err(|error| error.to_string())?;
            }
            let Some(step) = execution.tool_steps.get(boundary) else {
                continue;
            };
            if let Some(assistant) = &step.assistant {
                projection
                    .append_assistant_text(assistant)
                    .map_err(|error| error.to_string())?;
            }
            for call in &step.tool_calls {
                let named = saved_outputs
                    .resolve(call)
                    .map(|target| call.clone().displayed_as(target));
                let call = named.as_ref().unwrap_or(call);
                let Some(result) = step.result_for(&call.id) else {
                    let label = trogonai_harness_tooling::label::ActionInput::new(&runtime.tool_registry, call)
                        .in_workspace(&workspace_root)
                        .plain_label()
                        .map_err(|error| error.to_string())?;
                    let entry = projection
                        .append_tool_status(ToolOutcomeKind::Cancelled, &label)
                        .map_err(|error| error.to_string())?;
                    projection
                        .attach_historical_tool_call_without_result(entry, call)
                        .map_err(|error| error.to_string())?;
                    continue;
                };
                if let Some(created) = result.created_at {
                    projection.set_created_at_ms(created.as_millis());
                }
                let replayed =
                    replay_output(&mut artifacts, &mut projection, result.memory.command_output_replay()).await?;
                let diff = resolve_committed_file_diff(&mut artifacts, call, result).await;
                HistoricalToolRow {
                    registry: &runtime.tool_registry,
                    workspace_root: &workspace_root,
                    call,
                    result,
                }
                .project(
                    &mut projection,
                    &mut runtime.historical_session_labels.borrow_mut(),
                    replayed,
                    diff,
                )?;
            }
            saved_outputs.record_conversation(
                &runtime.tool_registry,
                &workspace_root,
                std::iter::once(trogonai_harness_tooling::saved_output_sources::Exchange::Calls(
                    &step.tool_calls,
                ))
                .chain(step.tool_results.iter().map(|result| {
                    trogonai_harness_tooling::saved_output_sources::Exchange::Result {
                        call_id: &result.call,
                        content: &result.output,
                        memory: Some(&result.memory),
                    }
                })),
            );
        }
        if let Some(assistant) = assistant {
            projection
                .append_assistant_text(assistant)
                .map_err(|error| error.to_string())?;
        }
        if let HistoryTurn::Interrupted(turn) = turn {
            if let Some(command) = &turn.cancelled_command {
                let replayed = replay_output(&mut artifacts, &mut projection, command.output_replay.as_ref()).await?;
                if let Some(call) = &turn.tool_call {
                    let entry = projection
                        .append_tool_status(ToolOutcomeKind::Cancelled, call.name.as_str())
                        .map_err(|error| error.to_string())?;
                    projection
                        .attach_historical_cancelled_command_detail(
                            entry,
                            call,
                            command.command_artifact_handle.as_deref(),
                            replayed,
                        )
                        .map_err(|error| error.to_string())?;
                }
            }
            projection
                .append_notice(trogonai_harness_session::turn::interrupted_turn_notice(
                    turn.terminal_reason,
                ))
                .map_err(|error| error.to_string())?;
        }
        if let Some(summary) = &execution.turn_summary {
            projection
                .append_turn_summary(summary)
                .map_err(|error| error.to_string())?;
        }
    }
    projection.finalize().map_err(|error| error.to_string())?;
    let mut transcript = runtime
        .transcript
        .lock()
        .map_err(|_| "transcript runtime lock poisoned")?;
    projection.install(&mut transcript);
    transcript.render_requests.request(Reason::Transcript);
    Ok(())
}

/// One persisted call and its result, as a resumed transcript shows them.
struct HistoricalToolRow<'a> {
    registry: &'a Registry,
    workspace_root: &'a str,
    call: &'a ToolCall,
    result: &'a PersistedToolResult,
}

/// How a resumed row ended and the words it closed under.
struct HistoricalToolStatus {
    outcome: ToolOutcomeKind,
    phrase: String,
}

impl HistoricalToolRow<'_> {
    /// Writes the row as it read when the call settled, recording a run's
    /// launch command so later rows on its session can name it.
    fn project(
        &self,
        projection: &mut trogonai_harness_render::resume_projection::ResumeProjection,
        labels: &mut trogonai_harness_core::app_session_runtime::HistoricalSessionLabels,
        replayed: bool,
        diff: Option<DiffEntryPayload>,
    ) -> Result<(), String> {
        let status = self.status(labels).map_err(|error| error.to_string())?;
        let call = self.call;
        let result = self.result;
        if status.outcome == ToolOutcomeKind::Completed
            && (call.name.as_str() == "shell"
                || trogonai_harness_contracts::is_captured_command_call(call.name.as_str(), &call.arguments_json))
        {
            labels.record(call, result);
        }
        let entry = projection
            .append_tool_status(status.outcome, &status.phrase)
            .map_err(|error| error.to_string())?;
        if let Some(diff) = diff {
            projection.append_diff(diff).map_err(|error| error.to_string())?;
        }
        let activity = self.registry.activity_kind_for_call(call);
        if replayed {
            projection
                .attach_historical_tool_detail_after_command_output(entry, call, activity, result)
                .map_err(|error| error.to_string())?;
        } else {
            projection
                .attach_historical_tool_detail(entry, call, activity, result)
                .map_err(|error| error.to_string())?;
        }
        if let Some((display, label)) = self
            .registry
            .stored_command_metadata(self.workspace_root, call, labels.reflow_for_call(call))
            .map_err(|error| error.to_string())?
        {
            projection
                .set_historical_tool_command_metadata(entry, &display, &label)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn status(
        &self,
        labels: &trogonai_harness_core::app_session_runtime::HistoricalSessionLabels,
    ) -> Result<HistoricalToolStatus, trogonai_harness_tooling::compatibility::AmbiguousCompatibilityError> {
        let (registry, call, memory) = (self.registry, self.call, &self.result.memory);
        let decision = (registry.activity_kind_for_call(call) == ToolActivityKind::Command)
            .then(|| memory.command_process())
            .flatten()
            .map(trogonai_harness_agent::tool_presentation::command_outcome_decision)
            .or_else(|| {
                (call.name.as_str() == "terminal")
                    .then(|| memory.terminal_action())
                    .flatten()
                    .map(trogonai_harness_agent::tool_presentation::terminal_action_outcome_decision)
            });
        let succeeded = self.result.status.succeeded();
        let word = |completed: String| match &decision {
            Some(decision) => decision.label.clone(),
            None if succeeded => completed,
            None => "Failed".to_owned(),
        };
        let phrase = if let Some(activity) = registry.run_command_activity(self.workspace_root, call)? {
            let completed = registry
                .run_command_completed_action_label(call)?
                .unwrap_or_else(|| "Ran".to_owned());
            format!("{} {}", word(completed), activity.detail)
        } else if let (Some(completed), Some(target)) = (
            registry.terminal_session_completed_action_label(call),
            labels.compact_for_call(call),
        ) {
            format!("{} {target}", word(completed))
        } else {
            trogonai_harness_tooling::label::ActionInput::new(registry, call)
                .in_workspace(self.workspace_root)
                .plain_label()?
        };
        let outcome = decision.as_ref().map_or(
            if succeeded {
                ToolOutcomeKind::Completed
            } else {
                ToolOutcomeKind::Failed
            },
            |decision| decision.outcome,
        );
        let phrase = match decision.and_then(|decision| decision.detail) {
            Some(detail) if !detail.is_empty() => format!("{phrase}: {detail}"),
            _ => phrase,
        };
        Ok(HistoricalToolStatus { outcome, phrase })
    }
}

async fn replay_output(
    artifacts: &mut SessionChildCapability,
    projection: &mut trogonai_harness_render::resume_projection::ResumeProjection,
    replay: Option<&trogonai_harness_types::CommandOutputReplay>,
) -> Result<bool, String> {
    let Some(descriptor) = replay.and_then(trogonai_harness_types::CommandOutputReplay::descriptor) else {
        return Ok(false);
    };
    let name = ManagedName::new(&descriptor.handle).map_err(|error| error.to_string())?;
    let file = match artifacts
        .open_file_read_only(ManagedChildKind::CommandArtifacts, &name)
        .await
    {
        Ok(file) => file,
        Err(_) => return Ok(false),
    };
    let bytes = file
        .read_to_end(descriptor.framed_bytes)
        .await
        .map_err(|error| error.to_string())?;
    if bytes.len() != descriptor.framed_bytes {
        return Err("saved command replay size does not match its descriptor".to_owned());
    }
    for frame in trogonai_harness_tooling::command_replay::frames(&bytes).map_err(|error| error.to_string())? {
        let frame = frame.map_err(|error| error.to_string())?;
        projection
            .append_command_output(None, frame.stream, &String::from_utf8_lossy(frame.payload))
            .map_err(|error| error.to_string())?;
    }
    projection
        .finish_command_output(None)
        .map_err(|error| error.to_string())?;
    Ok(true)
}

/// Resolves one committed file's diff for resume rendering, expanding a spilled snapshot
/// through the session artifacts the same way a live edit would read its own file.
pub(super) async fn resolve_committed_file_diff(
    artifacts: &mut SessionChildCapability,
    call: &ToolCall,
    result: &PersistedToolResult,
) -> Option<DiffEntryPayload> {
    if result.status != PersistedToolStatus::Success || !matches!(call.name.as_str(), "write_file" | "edit_file") {
        return None;
    }
    let presentation = result.memory.committed_file()?;
    let resolved = resolve_committed_file_presentation_content(artifacts, presentation).await;
    let theme = trogonai_harness_render::facade::RenderTheme::default();
    let styles = FormatStyles::default()
        .with_line_colors(
            &theme.diff_added_style,
            &theme.diff_removed_style,
            &theme.statusline_style,
        )
        .with_marker_accents(&theme.diff_added_marker_style, &theme.diff_removed_marker_style)
        .with_reset(RESET_STYLE);
    format_persisted_change_payload(&resolved, &styles).ok()
}

/// Resolves a presentation's before/after content for this one resume pass.
///
/// Matches upstream's `loadResumeDiffContent` bound: expansion happens once,
/// synchronously, for this render, and is never cached beyond it.
async fn resolve_committed_file_presentation_content(
    artifacts: &mut SessionChildCapability,
    presentation: &CommittedFilePresentation,
) -> CommittedFilePresentation {
    let mut resolved = presentation.clone();
    if let Some(review) = &presentation.review_lines {
        resolved.review_lines =
            trogonai_harness_session::execution_externalization::resolve_committed_file_review_for_resume(
                artifacts, review,
            )
            .await
            .map(trogonai_harness_types::CommittedFileReview::Inline);
    }
    if let Some(content) = &presentation.previous_content {
        resolved.previous_content = resolve_committed_file_content(artifacts, content)
            .await
            .or_else(|| Some(content.clone()));
    }
    if let Some(content) = &presentation.after_content {
        resolved.after_content = resolve_committed_file_content(artifacts, content)
            .await
            .or_else(|| Some(content.clone()));
    }
    resolved
}

async fn resolve_committed_file_content(
    artifacts: &mut SessionChildCapability,
    content: &CommittedFileContent,
) -> Option<CommittedFileContent> {
    let text = trogonai_harness_session::execution_externalization::resolve_committed_file_snapshot_for_resume(
        artifacts, content,
    )
    .await?;
    Some(CommittedFileContent::inline(text))
}

pub(super) fn collect(
    runtime: &NativeAppRuntimeComposition<'_>,
    notifications: &dyn NotificationProvider,
) -> Result<(), String> {
    {
        let publication = runtime.publication.lock().map_err(|_| "publication lock poisoned")?;
        let mut worker = runtime.worker.lock().map_err(|_| "worker runtime lock poisoned")?;
        // A queued event holds this exact turn active until UI collection.
        // Session transitions revoke producers and discard the prior events.
        for event in worker.take_events() {
            match event {
                WorkerEvent::RestoreFailedPrompt(prompt) if !*publication => runtime.restore_composer_if_empty(&prompt),
                WorkerEvent::RestoreFailedPrompt(_) => {}
                event => worker.push_event(event),
            }
        }
    }
    let mut worker = runtime.worker.lock().map_err(|_| "worker runtime lock poisoned")?;
    let callbacks = Callbacks {
        runtime,
        active_turn: worker.active_turn_id(),
        cancelled: worker.signals().is_cancel_requested(),
        committed_turns: RefCell::new(Vec::new()),
        grants: RefCell::new(Vec::new()),
    };
    let mut stream = runtime.stream.lock().map_err(|_| "stream state lock poisoned")?;
    let mut surface = Surface {
        runtime,
        notifications,
        stream: &mut stream,
    };
    let result =
        Runtime::tick(&mut worker, &mut surface, &mut Bindings::new(&callbacks)).map_err(|error| error.to_string());
    let result = result.and_then(|()| {
        for turn in callbacks.committed_turns.into_inner() {
            worker
                .propagate_history_turn(&turn, ToolLimits::FULL.max_history_turns)
                .map_err(|error| error.to_string())?;
        }
        for grant in callbacks.grants.into_inner() {
            worker.propagate_grant(grant);
        }
        Ok(())
    });
    if result.is_err() {
        if let Some(turn_id) = worker.active_turn_id() {
            worker.latch_finalization_failure(
                trogonai_harness_agent::worker_state::FinalizationFailure {
                    turn_id,
                    outcome: trogonai_harness_types::TurnPresentationOutcome::Failed,
                },
                &runtime.tracer,
            );
        }
        runtime.worker_shutdown.store(true, Ordering::SeqCst);
    }
    drop(stream);
    drop(worker);
    runtime.worker_cv.notify_one();
    result
}

struct Callbacks<'a, 'host> {
    runtime: &'a NativeAppRuntimeComposition<'host>,
    active_turn: Option<trogonai_harness_types::TurnId>,
    cancelled: bool,
    committed_turns: RefCell<Vec<HistoryTurn>>,
    grants: RefCell<Vec<SessionGrant>>,
}

impl Callbacks<'_, '_> {
    fn transcript<T>(&self, effect: impl FnOnce(&mut TranscriptRuntime) -> Result<T, String>) -> Result<T, String> {
        let mut transcript = self
            .runtime
            .transcript
            .lock()
            .map_err(|_| "transcript runtime lock poisoned")?;
        effect(&mut transcript)
    }
}

impl CallbackApplication for Callbacks<'_, '_> {
    type Error = String;

    fn command_output_cancelled(&self) -> bool {
        self.cancelled
    }
    fn active_turn_id(&self) -> Option<trogonai_harness_types::TurnId> {
        self.active_turn
    }
    fn push_worker_event(&self, _event: WorkerEvent) -> Result<(), String> {
        Err("native worker consumer cannot publish worker events".to_owned())
    }
    fn handle_delivery_error(&self, error: String) {
        self.runtime.write_worker_error(&error);
    }
    fn lifecycle_snapshot(&self) -> LifecycleSnapshot {
        self.runtime
            .transcript
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .lifecycle_snapshot()
    }
    fn lifecycle_record(&self, id: &ToolLifecycleId) -> Option<ToolPresentationRecord> {
        self.runtime
            .transcript
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .tool_activity_record(id)
            .cloned()
    }
    fn apply_tool_lifecycle(
        &self,
        event: trogonai_harness_types::ToolLifecycleEvent,
    ) -> Result<LifecycleTransition, String> {
        let finished = match &event {
            trogonai_harness_types::ToolLifecycleEvent::TurnFinished(finished) => Some(*finished),
            _ => None,
        };
        let transition = self.transcript(|transcript| {
            transcript
                .apply_tool_lifecycle(event)
                .map_err(|error| error.to_string())
        })?;
        if let Some(finished) = finished {
            self.runtime
                .program_status
                .lock()
                .map_err(|_| "program status lock poisoned")?
                .note_lifecycle_finished(finished);
        }
        Ok(transition)
    }
    fn finish_tool_lifecycle_batch(&self) -> Result<(), String> {
        self.transcript(|transcript| transcript.finish_lifecycle_batch().map_err(|error| error.to_string()))
    }
    fn write_user_prompt(&self, prompt: trogonai_harness_types::UserTurn) -> Result<(), String> {
        self.write_user_prompt_with_skill_bindings(prompt, &[], &[])
    }
    fn write_user_prompt_with_skill_bindings(
        &self,
        prompt: trogonai_harness_types::UserTurn,
        _bindings: &[SkillBinding],
        spans: &[SkillDisplaySpan],
    ) -> Result<(), String> {
        self.runtime
            .program_status
            .lock()
            .map_err(|_| "program status lock poisoned")?
            .note_turn_started();
        // A turn can settle before the next render samples it busy.
        self.runtime.report_working_status()?;
        {
            let mut frame = self
                .runtime
                .frame
                .lock()
                .map_err(|_| "native frame state lock poisoned")?;
            if frame
                .presented_pending_prompt
                .as_ref()
                .is_some_and(|card| card.user == prompt)
            {
                frame.presented_pending_prompt = None;
                return Ok(());
            }
        }
        let has_prior = !self
            .runtime
            .session
            .lock()
            .map_err(|_| "session runtime lock poisoned")?
            .history()
            .is_empty();
        let tokens = spans
            .iter()
            .map(|span| {
                let token = SkillToken::new(
                    span.span,
                    span.binding.name.as_str(),
                    span.binding.path.clone(),
                    span.display_source,
                );
                if span.owns_trailing_separator {
                    token.owning_trailing_separator()
                } else {
                    token
                }
            })
            .collect::<Vec<_>>();
        self.transcript(|transcript| {
            transcript
                .write_user_prompt_card(prompt, has_prior, &tokens)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })
    }
    fn append_assistant_text(&self, text: &str) -> Result<(), String> {
        self.transcript(|transcript| {
            transcript.append_streaming_transcript(text.as_bytes());
            Ok(())
        })
    }
    fn append_assistant_table(&self, table: TablePayload) -> Result<(), String> {
        AppRuntimeComposition::append_assistant_table(self.runtime, table)
    }
    fn append_assistant_code_block(&self, block: CodeBlockPayload) -> Result<(), String> {
        AppRuntimeComposition::append_assistant_code_block(self.runtime, block)
    }
    fn append_assistant_thematic_rule(&self) -> Result<(), String> {
        AppRuntimeComposition::append_assistant_thematic_rule(self.runtime)
    }
    fn drain_assistant_text(&self) -> Result<AssistantTextDrainResult, String> {
        Ok(AssistantTextDrainResult::Drained)
    }
    fn open_model_picker(&self) -> Result<(), String> {
        AppRuntimeComposition::open_model_menu(self.runtime)
    }
    fn write_error_notice(&self, notice: SemanticNotice) -> Result<(), String> {
        if notice.tone == trogonai_harness_types::NoticeTone::Error {
            self.runtime
                .program_status
                .lock()
                .map_err(|_| "program status lock poisoned")?
                .note_worker_failure();
        }
        self.write_notice(notice)
    }
    fn write_notice(&self, notice: SemanticNotice) -> Result<(), String> {
        AppRuntimeComposition::write_domain_notice(self.runtime, notice, true)
    }
    fn write_command_output(
        &self,
        id: Option<ToolLifecycleId>,
        stream: trogonai_harness_tooling::Stream,
        text: &str,
    ) -> Result<(), String> {
        AppRuntimeComposition::write_command_output_chunk_for_lifecycle(
            self.runtime,
            id.as_ref(),
            stream,
            text.as_bytes(),
            true,
        )
    }
    fn finish_command_output(&self, id: Option<ToolLifecycleId>) -> Result<(), String> {
        AppRuntimeComposition::flush_command_output_summary_for_lifecycle(self.runtime, id.as_ref(), true)
    }
    fn register_diff(&self, diff: DiffEntryPayload) -> Result<(), String> {
        AppRuntimeComposition::register_and_emit_diff_block(self.runtime, diff)
    }
    fn append_finished_prompt(&self, mut finished: FinishedPrompt) -> Result<(), String> {
        let summary = finished.summary.or_else(|| finished.turn.summary());
        if let Some(summary) = summary {
            finished.turn.set_summary(summary);
        }
        let turn = finished.turn.clone();
        let outcome = finished
            .terminal_outcome
            .unwrap_or(trogonai_harness_types::TurnPresentationOutcome::Completed);
        AppRuntimeComposition::append_finished_prompt(self.runtime, finished)?;
        if let Some(summary) = summary {
            self.transcript(|transcript| {
                transcript.append_turn_summary_entry(&summary);
                Ok(())
            })?;
        }
        self.runtime
            .program_status
            .lock()
            .map_err(|_| "program status lock poisoned")?
            .note_published_outcome(outcome);
        self.committed_turns.borrow_mut().push(turn);
        Ok(())
    }
    fn allow_session_grant(&self, grant: SessionGrant) -> Result<(), String> {
        self.grants.borrow_mut().push(grant);
        Ok(())
    }
}

struct Surface<'a, 'host> {
    runtime: &'a NativeAppRuntimeComposition<'host>,
    notifications: &'a dyn NotificationProvider,
    stream: &'a mut StreamState,
}

impl Surface<'_, '_> {
    fn transcript(&self, effect: impl FnOnce(&mut TranscriptRuntime)) {
        effect(
            &mut self
                .runtime
                .transcript
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }
}

impl WorkerSurface for Surface<'_, '_> {
    type Error = String;
    fn stream_state(&mut self) -> &mut StreamState {
        self.stream
    }
    fn now(&self) -> UnixMillis {
        UnixMillis::new(self.runtime.now_ms())
    }
    fn begin_frame_admission_block(&mut self) {
        self.transcript(|transcript| transcript.render_requests.begin_frame_admission_block());
    }
    fn end_frame_admission_block(&mut self) {
        self.transcript(|transcript| transcript.render_requests.end_frame_admission_block());
    }
    fn request_footer(&mut self) {
        self.transcript(|transcript| transcript.render_requests.request(Reason::Footer));
    }
    fn request_modal(&mut self) {
        self.transcript(|transcript| transcript.render_requests.request(Reason::Modal));
    }
    fn request_animation_reset(&mut self) {
        self.transcript(|transcript| transcript.render_requests.request_animation_reset());
    }
    fn finish_submitted_prompt_transition(&mut self) {
        let turn = self
            .runtime
            .submission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pending
            .as_ref()
            .map(|pending| pending.draft.turn_id);
        if let Some(turn) = turn {
            self.runtime.accept_pending_presented_prompt(turn);
        }
    }
    fn reset_command_output(&mut self, reason: &'static str) {
        self.transcript(|transcript| transcript.reset_command_output_display(reason));
    }
    fn open_command_output_lifecycle_id(&self) -> Option<ToolLifecycleId> {
        self.runtime
            .transcript
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .open_command_output_lifecycle_id()
            .cloned()
    }
    fn notification(&mut self, event: Notification) {
        self.notifications.queue(event);
    }
    fn question_requested(
        &mut self,
        question: Option<PendingQuestionBatchSnapshot>,
        turn: Option<trogonai_harness_types::TurnId>,
    ) -> Result<(), String> {
        self.runtime.sync_question_batch(question, turn);
        Ok(())
    }
    fn set_route_recovery_status(&mut self, status: trogonai_harness_types::RouteRecoveryStatus, now: UnixMillis) {
        self.transcript(|transcript| transcript.worker_status.set_route_recovery(&status, now));
    }
    fn clear_route_recovery_status(&mut self) -> bool {
        self.runtime
            .transcript
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .worker_status
            .clear_route_recovery()
    }
    fn set_api_status(&mut self, text: String) {
        self.transcript(|transcript| {
            transcript
                .worker_status
                .set_api(text, trogonai_harness_output::tool_activity::Tone::Danger)
        });
    }
    fn append_full_detail_record(&mut self, notice: SemanticNotice) -> Result<(), String> {
        self.transcript(|transcript| transcript.append_full_detail_record(notice, self.runtime.now_ms()));
        Ok(())
    }
    fn sync_modals(
        &mut self,
        worker: &StateSnapshot<'_>,
        question: Option<PendingQuestionBatchSnapshot>,
    ) -> Result<ModalState, String> {
        self.runtime.sync_approval_request(
            worker
                .pending_permission
                .as_ref()
                .map(|pending| pending.request.clone()),
            worker.active_turn_id,
        );
        self.runtime.sync_question_batch(question, worker.active_turn_id);
        Ok(ModalState {
            approval_active: self
                .runtime
                .approval_prompt
                .lock()
                .map_err(|_| "approval prompt lock poisoned")?
                .is_active(),
            question_active: self
                .runtime
                .question_prompt
                .lock()
                .map_err(|_| "question prompt lock poisoned")?
                .is_active(),
        })
    }
    fn finish_tick(&mut self, now: UnixMillis, _lifecycle: &LifecycleSnapshot) {
        self.transcript(|transcript| {
            if transcript.worker_status.expire_transient(now)
                || transcript
                    .worker_status
                    .refresh_route_recovery(self.runtime.clock.elapsed())
            {
                transcript.render_requests.request(Reason::Footer);
            }
        });
    }
    fn mark_turn_finalization_delivery_failed(&mut self) {
        self.runtime.worker_shutdown.store(true, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod resume_diff_tests;

#[cfg(test)]
mod command_artifact_tests;
