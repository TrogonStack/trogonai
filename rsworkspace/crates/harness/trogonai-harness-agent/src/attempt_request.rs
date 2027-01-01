//! What one attempt of a step actually sends.

use std::num::NonZeroU32;

use trogonai_harness_contracts::provider::{
    AttemptOwner, ProviderOptions, ProviderRequest, RequestOptions, VerifiedAttachments, VisionMode,
};
use trogonai_harness_contracts::tool::ToolSpec;
use trogonai_harness_gateway::capabilities::Capabilities;
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::memory::{ToolResultMemory, provider_image_notice};
use trogonai_harness_types::{Message, ModelId, ProviderId, ProviderSelection, project_provider_replay};

use crate::checkpoint::recovery_instruction;
use crate::gateway_step::{StepToolExposure, ToolExposureInput};
use crate::image_location_notes::{FileReadAccess, note_attachment_locations};
use crate::loop_state::{SettledAttempt, StepOpening, TurnLoopState};
use crate::parallel_execution::only_reads;
use crate::prompt_context::GatewayRequestMessages;
use crate::prompt_queue::QueuedPrompt;
use crate::recovery::Strategy;
use crate::repeated_reads::collapse_repeated_reads_with_policy;
use crate::request_image_budget::{
    RequestImageLimits, image_block_cut, request_image_count, request_image_sizes, withhold_image_count,
    withhold_images_past_limit, withhold_oldest_images,
};
use crate::request_shape::request_max_output_tokens;
use crate::runtime_config::RuntimeConfig;
use crate::vision::VisionRoute;
use crate::vision::projection::{RequestProjectionError, RequestProjectionInput, project_request};

/// What a step knows when it lays out the request one attempt will send.
///
/// They are gathered because every one of them is settled before the attempt opens and none of
/// them is chosen separately from the rest.
pub struct AttemptRequestInput<'a> {
    /// What this runtime was set up to do.
    pub config: &'a RuntimeConfig,
    /// The prompt the turn is answering.
    pub job: &'a QueuedPrompt,
    /// Where the turn stands, which is where this attempt starts from.
    pub state: &'a TurnLoopState,
    /// What the model this request goes to can do.
    pub capabilities: &'a Capabilities,
    /// What the step this attempt belongs to was opened with.
    pub opening: StepOpening,
    /// The conversation as the request would carry it, before projection.
    pub messages: GatewayRequestMessages,
    /// What the turn had written down when the attempt being resumed stopped.
    pub checkpoint_assistant_source: &'a str,
    /// Whether a Vision tool is registered at all.
    pub vision_tool_registered: bool,
    /// The tools the step is prepared to advertise.
    pub offered_tools: Vec<ToolSpec>,
    /// The tools the turn can run, which say which calls only read.
    pub registry: &'a Registry,
}

/// One attempt's request, settled.
///
/// They are one value here, and [`AttemptRequest::settled_by`] is that copy.
#[derive(Debug, Clone, PartialEq)]
pub struct AttemptRequest {
    provider: ProviderId,
    messages: Vec<Message>,
    image_history_end: usize,
    recovery_source_messages: Vec<Message>,
    route: VisionRoute,
    mode: VisionMode,
    exposure: StepToolExposure,
    provider_options: ProviderOptions,
    max_output_tokens: Option<NonZeroU32>,
}

impl AttemptRequest {
    /// Lays out the request this attempt sends.
    ///
    /// A resumed attempt opens with the instruction that says what happened to
    /// the attempt before it, and that instruction goes in before the images
    /// are projected rather than after, because the projection is a view of the
    /// whole request and an instruction added afterwards would not be in it.
    ///
    /// # Errors
    ///
    /// [`RequestProjectionError`] when the turn has images to show and no
    /// catalog naming them, or when the text-only view cannot be built.
    pub fn prepare(input: AttemptRequestInput<'_>) -> Result<Self, RequestProjectionError> {
        let AttemptRequestInput {
            config,
            job,
            state,
            capabilities,
            opening,
            messages,
            checkpoint_assistant_source,
            vision_tool_registered,
            offered_tools,
            registry,
        } = input;
        let current_user_message_index = messages.current_user_message_index();
        let (mut recovery_source_messages, statuses) = messages.into_parts();
        project_unavailable_tool_images(&mut recovery_source_messages, config.settings.result_limit.max_bytes);
        if let Some(strategy) = state.recovery.strategy
            && let Some(instruction) = recovery_instruction(
                state.recovery.cause,
                strategy,
                state.latest_recovery_diagnostic.as_ref(),
                checkpoint_assistant_source,
            )
        {
            let note = trogonai_harness_types::context_note::ContextNote {
                kind: trogonai_harness_types::context_note::ContextNoteKind::RuntimeGuidance,
                sources: Vec::new(),
                text: instruction.content().unwrap_or_default().to_owned(),
            };
            let last_user = recovery_source_messages
                .iter()
                .rposition(|message| matches!(message, Message::User { .. }))
                .unwrap_or(current_user_message_index);
            let carrier = recovery_source_messages
                .iter()
                .enumerate()
                .rev()
                .find_map(|(index, message)| {
                    (index > last_user
                        && index > current_user_message_index
                        && matches!(message, Message::ToolResult { .. }))
                    .then_some(index)
                })
                .unwrap_or(current_user_message_index);
            // Harness text rides beside a tool's output, never inside it: text
            // in a tool result reads as the tool's own, at the tool's trust.
            match recovery_source_messages.get_mut(carrier) {
                Some(Message::ToolResult { .. }) => {
                    recovery_source_messages.insert(carrier + 1, Message::user(note.render()));
                }
                Some(Message::User { content, .. }) => {
                    content.push_str("\n\n");
                    content.push_str(&note.render());
                }
                _ => recovery_source_messages.push(Message::user(note.render())),
            }
        }

        let projected = project_request(RequestProjectionInput {
            messages: &recovery_source_messages,
            current_user_message_index,
            authorized_image_catalog: job.authorized_image_catalog.attachments(),
            prompt_has_attachments: !job.images.is_empty(),
            images_pending: !state.pending_image_ids.is_empty(),
            provider_image_support: capabilities.image_input_support(),
            tool_result_text_limit: config.settings.result_limit.max_bytes,
            vision_tool_registered,
            forbids_tool_calls: opening.forbids_tool_calls(),
        })?;

        let exposure = StepToolExposure::decide(
            offered_tools,
            &state.selected_dynamic_tools,
            ToolExposureInput {
                forbids_tool_calls: opening.forbids_tool_calls(),
                recovery: state.recovery.strategy,
                first_call: &state.first_call_tool_choice,
                vision: projected.mode(),
            },
        )
        .presented(config.request_policy.tools);

        trogonai_harness_gateway::premium_latency::admit(
            config.settings.service_tier,
            job.provider,
            job.route.model.as_str(),
            capabilities.features().premium_latency,
            &config.settings.routing,
        )?;

        let reading = FileReadAccess::of(exposure.tools());
        let current_user_ordinal = matches!(
            recovery_source_messages.get(current_user_message_index),
            Some(Message::User { .. })
        )
        .then(|| {
            recovery_source_messages[..current_user_message_index]
                .iter()
                .filter(|message| matches!(message, Message::User { .. }))
                .count()
        });
        let route = projected.route();
        let mode = projected.mode();
        let mut messages = note_attachment_locations(projected.into_messages(), reading);
        collapse_repeated_reads_with_policy(
            &mut messages,
            |call| only_reads(registry, call),
            config.request_policy.duplicate_reads,
        );
        for message in &mut messages {
            let Message::Assistant { tool_calls, .. } = message else {
                continue;
            };
            for call in tool_calls {
                if matches!(call.provenance, trogonai_harness_types::chat::Provenance::Local)
                    && call.arguments_are_wellformed()
                    && let Some(rendered) = registry
                        .get(&call.name)
                        .and_then(|tool| tool.replay_arguments(&call.arguments_json))
                {
                    call.arguments_json = rendered;
                }
            }
        }
        let image_history_end = current_user_ordinal
            .and_then(|ordinal| {
                messages
                    .iter()
                    .enumerate()
                    .filter(|(_, message)| matches!(message, Message::User { .. }))
                    .map(|(index, _)| index)
                    .nth(ordinal)
            })
            .unwrap_or(0);
        Ok(Self {
            provider: job.provider,
            route,
            mode,
            messages,
            image_history_end,
            recovery_source_messages,
            exposure,
            provider_options: ProviderOptions {
                responses: config.responses,
                statuses,
                prompt_cache_key: config
                    .prompt_cache_key
                    .clone()
                    .filter(|_| !config.request_policy.disable_prompt_caching),
                tool_errors: config.tool_errors,
                tool_descriptions: config.tool_descriptions,
                service_tier: config.settings.service_tier,
                // The gateway always takes the request. A configured route
                // takes it only when its protocol places cache breakpoints.
                prompt_caching: !config.request_policy.disable_prompt_caching
                    && match job.provider {
                        trogonai_harness_types::ProviderId::Gateway => true,
                        trogonai_harness_types::ProviderId::Configured(_) => capabilities.features().explicit_caching,
                        _ => false,
                    },
                routing: config.settings.routing.for_provider(job.provider),
                ..capabilities.provider_options(
                    state.length_resend.effort(&config.settings.effort),
                    state.recovery.route_fast_mode,
                )
            },
            max_output_tokens: request_max_output_tokens(capabilities),
        })
    }

    /// The messages the request carries.
    #[must_use]
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub(crate) fn hook_messages(
        &self,
        hook: &dyn crate::model_call_hook::ModelCallHook,
    ) -> std::borrow::Cow<'_, [Message]> {
        if hook.typed_statuses() {
            self.provider_options.statuses.restore(&self.messages)
        } else {
            std::borrow::Cow::Borrowed(&self.messages)
        }
    }

    /// How the request is showing the model its images.
    #[must_use]
    pub const fn route(&self) -> VisionRoute {
        self.route
    }

    /// What the request asks of the Vision tool.
    #[must_use]
    pub const fn mode(&self) -> VisionMode {
        self.mode
    }

    /// What the request advertises, and what it asks the model to do with it.
    #[must_use]
    pub const fn exposure(&self) -> &StepToolExposure {
        &self.exposure
    }

    /// Names historical Responses calls a hook imported without results.
    pub(crate) fn set_imported_calls(&mut self, calls: Vec<trogonai_harness_types::ToolCallId>) {
        self.provider_options.imported_calls = calls;
    }

    /// The controls the request carries.
    #[must_use]
    pub const fn provider_options(&self) -> &ProviderOptions {
        &self.provider_options
    }

    /// How much the request lets the model write.
    #[must_use]
    pub const fn max_output_tokens(&self) -> Option<NonZeroU32> {
        self.max_output_tokens
    }

    /// The request as the provider is asked it, made with `model` and `images`.
    ///
    /// The bytes an image sends are not the projection's to decide: the projection settles what
    /// the messages say about an image, and whoever holds the verified snapshots says what it
    /// shows.
    ///
    /// The agent owns the retries. Every failed attempt here is counted, traced
    /// and recovered by the loop that sent it, so a transport retrying
    /// underneath would spend a request the turn never accounted for.
    #[must_use]
    pub fn sent_as(&self, model: ModelId, images: &VerifiedAttachments) -> ProviderRequest {
        let mut messages = project_provider_replay(
            &self.messages,
            &ProviderSelection {
                provider: self.provider,
                model: model.clone(),
            },
        )
        .map(|mut messages| {
            messages.retain(|message| match message {
                Message::Assistant {
                    content,
                    tool_calls,
                    provider_replay: None,
                    ..
                } => !content.as_deref().unwrap_or_default().is_empty() || !tool_calls.is_empty(),
                _ => true,
            });
            messages
        })
        .unwrap_or_else(|| self.messages.clone());
        project_model_shell_results(&mut messages);
        let images = images.on(&messages);
        ProviderRequest {
            model,
            messages,
            tools: self.exposure.tools().to_vec(),
            selected_dynamic: self.exposure.dynamic().to_vec(),
            tool_choice: self.exposure.choice().clone(),
            options: RequestOptions {
                max_output_tokens: self.max_output_tokens.map(NonZeroU32::get),
                vision: self.mode,
                response_format: None,
                deadline: None,
                retries: AttemptOwner::Agent,
                provider: self.provider_options.clone(),
            },
            images,
        }
    }

    /// Leaves the oldest images out of this request until the body `model`
    /// would be sent with `images` fits `limits`.
    ///
    /// Every pass leaves out at least one more image, so the loop ends. Only
    /// the request changes: the messages a recovery is rebuilt from keep every
    /// image, so history is never told an image was left out.
    pub fn fit_images(
        &mut self,
        model: &ModelId,
        images: &VerifiedAttachments,
        limits: RequestImageLimits,
        tool_text_limit: usize,
    ) -> FittedRequest {
        self.fit_images_built_by(images, limits, tool_text_limit, |request, attachments| {
            trogonai_harness_gateway::request_body(&request.sent_as(model.clone(), attachments)).ok()
        })
    }

    fn fit_images_built_by(
        &mut self,
        images: &VerifiedAttachments,
        limits: RequestImageLimits,
        tool_text_limit: usize,
        mut build: impl FnMut(&Self, &VerifiedAttachments) -> Option<String>,
    ) -> FittedRequest {
        let original_sizes = request_image_sizes(&self.messages, images);
        if let Some(withheld) = withhold_images_past_limit(&self.messages, images, limits, tool_text_limit) {
            self.messages = withheld.into_messages();
        }
        loop {
            let Some(body) = build(self, images) else {
                return FittedRequest {
                    body: None,
                    images_sent: request_image_count(&self.messages),
                };
            };
            let Some(withheld) = withhold_oldest_images(&self.messages, images, body.len(), limits, tool_text_limit)
            else {
                let cut = original_sizes.len().saturating_sub(request_image_count(&self.messages));
                let rounded = image_block_cut(&original_sizes, cut, limits);
                let extra = rounded.saturating_sub(cut);
                let available = self
                    .messages
                    .get(..self.image_history_end)
                    .map_or(0, request_image_count);
                if extra > 0
                    && extra <= available
                    && let Some(projected) = withhold_image_count(&self.messages, extra, tool_text_limit)
                {
                    let previous = std::mem::replace(&mut self.messages, projected.into_messages());
                    if let Some(rounded_body) = build(self, images)
                        && rounded_body.len() <= limits.max_request_bytes.bytes()
                    {
                        return FittedRequest {
                            body: Some(rounded_body),
                            images_sent: request_image_count(&self.messages),
                        };
                    }
                    self.messages = previous;
                }
                return FittedRequest {
                    body: Some(body),
                    images_sent: request_image_count(&self.messages),
                };
            };
            self.messages = withheld.into_messages();
        }
    }

    /// What the step reads back once `model` has answered this request.
    ///
    /// The recovery this attempt was carrying out travels with the answer
    /// because a later step asks what the answer was continuing, and by then
    /// the turn has already moved on to whatever it is recovering from next.
    #[must_use]
    pub fn settled_by(self, model: ModelId, recovery: Option<Strategy>) -> SettledAttempt {
        SettledAttempt {
            request_messages: self.messages,
            recovery_source_messages: self.recovery_source_messages,
            model,
            vision_route: self.route,
            vision_mode: self.mode,
            recovery_strategy: recovery,
        }
    }
}

/// A request once its images fit, read back by whoever sends it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FittedRequest {
    body: Option<String>,
    images_sent: usize,
}

impl FittedRequest {
    /// The serialized body the request fits in, when it could be built.
    #[must_use]
    pub fn body(&self) -> Option<&str> {
        self.body.as_deref()
    }

    /// How many images the request hands the provider.
    #[must_use]
    pub const fn images_sent(&self) -> usize {
        self.images_sent
    }
}

fn project_model_shell_results(messages: &mut [Message]) {
    let mut calls = std::collections::HashMap::new();
    for message in messages {
        match message {
            Message::Assistant { tool_calls, .. } => {
                for call in tool_calls {
                    let local_shell = trogonai_harness_types::command_tool::is_shell_tool(call.name.as_str())
                        && matches!(call.provenance, trogonai_harness_types::chat::Provenance::Local);
                    calls.insert(
                        call.id.clone(),
                        local_shell.then(|| trogonai_harness_tools::shell::rewrites_output(&call.arguments_json)),
                    );
                }
            }
            Message::ToolResult {
                tool_call_id,
                tool_name,
                content,
                ..
            } => {
                if let Some(rewrite) = calls.remove(tool_call_id).flatten()
                    && trogonai_harness_types::command_tool::is_shell_tool(tool_name.as_str())
                    && let Some(projected) = trogonai_harness_tools::shell::model_snapshot_content(content, rewrite)
                {
                    *content = projected;
                }
            }
            _ => {}
        }
    }
}

fn project_unavailable_tool_images(messages: &mut [Message], text_limit: usize) {
    for message in messages {
        let Message::ToolResult {
            content,
            memory: Some(memory),
            ..
        } = message
        else {
            continue;
        };
        if !memory.images_unavailable() {
            continue;
        }
        let notice = provider_image_notice(memory.image_unavailable_cause());
        let content_truncated = if content.starts_with(notice) {
            false
        } else {
            let notice_len = notice.len().min(text_limit);
            let keep = trogonai_harness_text::prefix_by_bytes(content, text_limit.saturating_sub(notice_len)).len();
            let truncated = keep < content.len();
            *content = format!("{}{}", &notice[..notice_len], &content[..keep]);
            truncated
        };
        *memory = memory_for_unavailable_images(memory, content_truncated);
    }
}

fn memory_for_unavailable_images(memory: &ToolResultMemory, content_truncated: bool) -> ToolResultMemory {
    let rebuilt = memory.clone().marking_images_unavailable();
    if content_truncated {
        rebuilt.marking_truncated()
    } else {
        rebuilt
    }
}

#[cfg(test)]
mod tests;
