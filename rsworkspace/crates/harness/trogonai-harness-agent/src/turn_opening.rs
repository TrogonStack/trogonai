//! Laying one queued prompt out before its first step runs.

use trogonai_harness_gateway::capabilities::{Cancelled, CancelledError, Capabilities, CapabilityResolver};
use trogonai_harness_host::{TraceContext, Tracer, trace_event};
use trogonai_harness_permissions::SessionGrants;
use trogonai_harness_session::history_messages::{
    HistoryBudget, append_execution_memory_messages_with_steering, append_history_messages_budgeted_with_steering,
};
use trogonai_harness_types::Message;
use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind};

use crate::interruption::{interrupted_history_count, partial_text_interrupted_closures};
use crate::prompt_context::history_context_budget_tokens;
use crate::prompt_queue::QueuedPrompt;
use crate::request_shape::requires_resolved_request_capabilities;
use crate::runtime_config::RuntimeConfig;
use crate::runtime_deps::SurfaceContext;
use crate::runtime_execution_memory::restored_steering_message;
use crate::telemetry::{history_turn_kinds, message_roles};

use crate::constants::{AGENT_TRACE_SCOPE, HISTORY_TRACE_SCOPE};

/// What laying a turn out needs from the runtime around it.
pub struct TurnOpeningRuntime<'a> {
    /// What each model can do, for the turn to shape its requests against.
    pub capabilities: &'a dyn CapabilityResolver,
    /// What the surface has to say before the turn's first request.
    pub surface: &'a dyn SurfaceContext,
    /// Where the layout is written down.
    pub tracer: &'a Tracer,
}

/// Everything one prompt is answered from.
///
/// They are settled together here because nothing between settling them and the first step can
/// change any of them.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnOpening {
    /// The system messages every request of the turn opens with.
    pub stable_prefix: Vec<Message>,
    /// The conversation, fitted to what the model can be shown of it.
    pub history_messages: Vec<Message>,
    /// The session listing as an earlier turn in `history_messages` sent it, when
    /// this turn relies on that copy instead of sending its own.
    pub listing_in_history: Option<Message>,
    /// What a resumed turn had already done, replayed after the prompt.
    pub within_turn_suffix: Vec<Message>,
    /// Surface-owned notes claimed by this opening, excluding restored history.
    pub claimed_context_notes: Vec<Message>,
    /// What this turn may do without asking, as it stands at the start.
    pub local_grants: SessionGrants,
    /// What the model this turn is routed to can do.
    pub capabilities: Capabilities,
    /// The prompt, in the form a request carries it.
    pub current_user_message: Message,
    /// The check of the agent's notes, as they stood when the turn opened, when it keeps any.
    pub project_notes: Option<crate::project_notes::NotesCheck>,
}

impl TurnOpening {
    /// Lays out the turn that answers `job`.
    ///
    /// Stopping is one answer here, so the two endings cannot drift apart.
    ///
    /// # Errors
    ///
    /// [`Cancelled`] when the person stopped the turn before it had anything
    /// to send. Nothing has been recorded at that point, so the caller writes
    /// the stop down itself.
    pub async fn open(
        runtime: &TurnOpeningRuntime<'_>,
        config: &RuntimeConfig,
        job: &QueuedPrompt,
        context: TraceContext,
    ) -> Result<Self, Cancelled> {
        let mut within_turn_suffix = Vec::new();
        if let Some(resuming) = &job.recovery {
            append_execution_memory_messages_with_steering(
                &mut within_turn_suffix,
                &resuming.checkpoint.execution,
                restored_steering_message,
            );
        }

        let prompt_bytes = job.prompt.len();
        let model = job.route.model.as_str();
        trace_event!(
            runtime.tracer,
            AGENT_TRACE_SCOPE,
            "prompt_start",
            context,
            "prompt_bytes={prompt_bytes} model={model}"
        );

        let capabilities = Self::resolve_capabilities(runtime, config, job)?;
        if config.cancel.is_cancelled() {
            return Err(CancelledError);
        }
        let mut fixed = Vec::new();
        runtime.surface.append_fixed(&mut fixed).await;
        let mut current = Vec::new();
        runtime.surface.append_current(&mut current).await;
        let claimed_context_notes: Vec<_> = current
            .iter()
            .filter(|message| matches!(message, Message::ContextNote { .. }))
            .cloned()
            .collect();
        if config.cancel.is_cancelled() {
            runtime.surface.return_unadmitted_context(&claimed_context_notes);
            return Err(CancelledError);
        }
        let texts = |messages: &[Message]| {
            messages
                .iter()
                .filter_map(|message| match message {
                    Message::System { content } => Some(content.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let observed = trogonai_harness_types::context_note::CapturedRuntimeContext {
            fixed: texts(&fixed),
            current: texts(&current),
        };
        fn execution_of(
            turn: &trogonai_harness_types::HistoryTurn,
        ) -> Option<&trogonai_harness_types::execution::ExecutionMemory> {
            match turn {
                trogonai_harness_types::HistoryTurn::Assistant(turn) => Some(&turn.execution),
                trogonai_harness_types::HistoryTurn::Interrupted(turn) => Some(&turn.execution),
                trogonai_harness_types::HistoryTurn::CompactedSummary(_) => None,
            }
        }
        let frozen = job
            .history
            .iter()
            .filter_map(execution_of)
            .find_map(|execution| execution.initial_runtime_context.as_ref())
            .or_else(|| {
                job.recovery
                    .as_ref()
                    .and_then(|recovery| recovery.checkpoint.execution.initial_runtime_context.as_ref())
            })
            .cloned()
            .unwrap_or_else(|| observed.clone());
        let last_update = job
            .recovery
            .as_ref()
            .into_iter()
            .flat_map(|recovery| &recovery.checkpoint.execution.context_notes)
            .chain(
                job.history
                    .iter()
                    .rev()
                    .filter_map(execution_of)
                    .flat_map(|execution| execution.context_notes.iter().rev()),
            )
            .find_map(|note| match &note.note.kind {
                trogonai_harness_types::context_note::ContextNoteKind::RuntimeContext(snapshot) => {
                    Some(snapshot.clone())
                }
                _ => None,
            })
            .unwrap_or_else(|| frozen.clone());
        let mut stable_prefix = config.preamble.stable_prefix();
        stable_prefix.extend(frozen.fixed.iter().chain(&frozen.current).cloned().map(Message::system));
        if !frozen.fixed.is_empty() || !frozen.current.is_empty() {
            if !within_turn_suffix
                .iter()
                .any(|message| matches!(message, Message::ContextSnapshot { .. }))
            {
                within_turn_suffix.insert(0, Message::ContextSnapshot { snapshot: frozen });
            }
            if observed != last_update {
                within_turn_suffix.push(Message::ContextNote {
                    note: trogonai_harness_types::context_note::ContextNote {
                        kind: trogonai_harness_types::context_note::ContextNoteKind::RuntimeContext(observed),
                        sources: Vec::new(),
                        text: String::new(),
                    },
                });
            }
        }
        for message in current {
            if matches!(message, Message::ContextNote { .. }) {
                within_turn_suffix.push(message);
            }
        }
        if !config.preamble.explicit_skills_section.is_empty() && !job.skill_bindings.is_empty()
            && !within_turn_suffix.iter().any(|message| matches!(message, Message::ContextNote { note } if matches!(note.kind, trogonai_harness_types::context_note::ContextNoteKind::SkillUsed { .. }))) {
            within_turn_suffix.push(Message::ContextNote { note: trogonai_harness_types::context_note::ContextNote {
                kind: trogonai_harness_types::context_note::ContextNoteKind::SkillUsed { recovery_text: Some(config.preamble.explicit_skills_section.clone()) }, sources: Vec::new(),
                text: format!("Named skills used in this turn: {}", job.skill_bindings.iter().map(|binding| binding.name().as_str()).collect::<Vec<_>>().join(", ")),
            }});
        }

        append_turn_guidance(&config.preamble.turn_guidance, &mut within_turn_suffix);
        // A turn whose named skills are already attached needs no pointer to others.
        if job.skill_bindings.is_empty() || config.preamble.explicit_skills_section.is_empty() {
            append_turn_guidance(
                &trogonai_harness_skills::turn_hint(&config.preamble.skills_section, &job.prompt),
                &mut within_turn_suffix,
            );
        }
        let history_messages = Self::project_history(runtime, job, &capabilities, &stable_prefix, context);
        // The listing is the same every turn of a session: an earlier turn still in
        // history already shows it, and history replays exactly what was sent so the
        // provider's cached prefix still matches. A shed that drops it puts it back.
        let mut listing_in_history = None;
        if let Some(note) = config.session_history_note.as_deref() {
            listing_in_history = history_messages
                .iter()
                .find(|message| is_guidance(message, note))
                .cloned();
            if listing_in_history.is_none() {
                append_turn_guidance(note, &mut within_turn_suffix);
            }
        }
        let project_notes = if let Some(notes) = &config.project_notes {
            let check = crate::project_notes::NotesCheck::start(notes.clone()).await;
            append_turn_guidance(&check.opening_note(), &mut within_turn_suffix);
            Some(check)
        } else {
            None
        };

        let recovered_skill_text = job.recovery.as_ref().and_then(|recovery| {
            recovery
                .checkpoint
                .execution
                .context_notes
                .iter()
                .find_map(|note| match &note.note.kind {
                    trogonai_harness_types::context_note::ContextNoteKind::SkillUsed { recovery_text } => {
                        recovery_text.as_deref()
                    }
                    _ => None,
                })
        });
        let skill_text = recovered_skill_text.unwrap_or(&config.preamble.explicit_skills_section);
        Ok(Self {
            stable_prefix,
            history_messages,
            listing_in_history,
            within_turn_suffix,
            claimed_context_notes,
            local_grants: job.grants.clone(),
            capabilities,
            project_notes,
            current_user_message: Message::User {
                content: if skill_text.is_empty() {
                    job.prompt.clone()
                } else {
                    format!(
                        "{}\n\n{}",
                        job.prompt,
                        trogonai_harness_types::context_note::escape_context_tags(skill_text)
                    )
                },
                images: job.images.clone(),
            },
        })
    }

    /// What the model can do, looked up only as far as this turn needs.
    fn resolve_capabilities(
        runtime: &TurnOpeningRuntime<'_>,
        config: &RuntimeConfig,
        job: &QueuedPrompt,
    ) -> Result<Capabilities, Cancelled> {
        let available = runtime.capabilities.available(&job.route.model);
        let has_images = !job.images.is_empty() || !job.authorized_image_catalog.is_empty();
        if !requires_resolved_request_capabilities(
            has_images,
            &config.settings.effort,
            config.settings.fast_mode,
            &available,
        ) {
            return runtime
                .capabilities
                .resolve_for_request(&job.route.model, &config.cancel);
        }
        let resolved = runtime.capabilities.resolve(&job.route.model)?;
        if has_images {
            runtime
                .capabilities
                .note_image_admission(&job.route.model, resolved.image_input_support());
        }
        Ok(resolved)
    }

    /// The conversation, fitted to the request and written down either way.
    fn project_history(
        runtime: &TurnOpeningRuntime<'_>,
        job: &QueuedPrompt,
        capabilities: &Capabilities,
        stable_prefix: &[Message],
        context: TraceContext,
    ) -> Vec<Message> {
        let history_turns = job.history.len();
        let interrupted_turns = interrupted_history_count(&job.history);
        let turn_kinds = history_turn_kinds(&job.history);
        let messages_before = stable_prefix.len();
        trace_event!(
            runtime.tracer,
            HISTORY_TRACE_SCOPE,
            "projection_start",
            context,
            "history_turns={history_turns} gateway_messages_before={messages_before} \
             interrupted_turns={interrupted_turns} history_turn_kinds={turn_kinds}"
        );

        let mut history_messages = Vec::new();
        append_history_messages_budgeted_with_steering(
            &mut history_messages,
            &job.history,
            HistoryBudget::of_tokens(history_context_budget_tokens(capabilities)),
            restored_steering_message,
        );

        let projected_roles = message_roles(&history_messages);
        let added = history_messages.len();
        let total = stable_prefix.len() + added;
        let partial_closures = partial_text_interrupted_closures(&job.history);
        trace_event!(
            runtime.tracer,
            HISTORY_TRACE_SCOPE,
            "projection_end",
            context,
            "history_turns={history_turns} gateway_messages={total} \
             added_gateway_messages={added} interrupted_turns={interrupted_turns} \
             history_turn_kinds={turn_kinds} projected_message_roles={projected_roles} \
             partial_interrupted_closures={partial_closures}"
        );
        history_messages
    }
}

/// Attaches the policy's turn guidance to this turn, once.
///
/// It rides as a context note so a provider receives it inside the user
/// message, beside the request it governs. A resumed turn already carries the
/// note from its checkpoint, and a second copy would only cost tokens.
fn append_turn_guidance(guidance: &str, within_turn_suffix: &mut Vec<Message>) {
    if guidance.is_empty() {
        return;
    }
    if !carries_guidance(within_turn_suffix, guidance) {
        within_turn_suffix.push(Message::ContextNote {
            note: ContextNote {
                kind: ContextNoteKind::RuntimeGuidance,
                sources: Vec::new(),
                text: guidance.to_owned(),
            },
        });
    }
}

fn carries_guidance(messages: &[Message], guidance: &str) -> bool {
    messages.iter().any(|message| is_guidance(message, guidance))
}

fn is_guidance(message: &Message, guidance: &str) -> bool {
    matches!(
        message,
        Message::ContextNote { note }
            if note.kind == ContextNoteKind::RuntimeGuidance && note.text == guidance
    )
}

#[cfg(test)]
mod tests;
