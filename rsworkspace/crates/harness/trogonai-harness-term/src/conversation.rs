//! Canonical conversation and per-turn host context for terminal requests.

use std::path::Path;

use trogonai_harness_agent::context_contract::{
    ContextTurnId, ContextTurnLease, InitialContextInput, Interactivity, StaticContextInput, TransientContextInput,
};
use trogonai_harness_contracts::provider::{ProviderRequest, RequestOptions, ToolChoice, VerifiedAttachments};
use trogonai_harness_images::VerifiedSnapshot;
use trogonai_harness_session::history_messages::{HistoryBudget, append_history_messages_budgeted_with_steering};
use trogonai_harness_types::history::{AssistantHistoryTurn, InterruptedHistoryTurn, InterruptedTerminalReason};
use trogonai_harness_types::{
    FinishedPrompt, HistoryTurn, Message, ModelId, ProviderCompletion, ProviderId, ProviderSelection, ProviderUsage,
    TurnSummary, UserTurn,
};

use crate::Runtime;
use crate::rendering::feedback::{MAX_NOTICE_BYTES, block};
use crate::turn::SubmittedPrompt;

pub(crate) struct PreparedTurn {
    pub request: ProviderRequest,
    pub user: UserTurn,
    pub context: ContextTurnLease,
}

impl Runtime {
    pub(crate) async fn prepare_turn(&self, model: &ModelId, prompt: SubmittedPrompt) -> Result<PreparedTurn, String> {
        let (attachments, snapshots) = prompt.images.into_parts();
        {
            let mut held = self.host_store.images.borrow_mut();
            for (attachment, snapshot) in attachments.iter().zip(snapshots) {
                let digest = attachment
                    .snapshot_sha256
                    .as_ref()
                    .ok_or_else(|| "the submitted image has no verified digest".to_owned())?;
                held.insert(digest.clone(), snapshot.bytes().to_vec());
            }
        }
        let user = UserTurn::new(prompt.text).with_images(attachments);
        let (history, owner) = {
            let state = self.session_state.borrow();
            let owner = state
                .persistence
                .active_session_id()
                .ok_or_else(|| "the prompt has no active session".to_owned())?
                .as_str()
                .to_owned();
            (state.session.snapshot_context_history(), owner)
        };
        let sequence = self
            .next_context_turn
            .get()
            .checked_add(1)
            .ok_or_else(|| "the session exhausted its context turn identities".to_owned())?;
        self.next_context_turn.set(sequence);
        let turn = ContextTurnId::scoped(&owner, sequence);
        let context = self.context.begin_context_turn(turn);
        let limits = trogonai_harness_config::context_limits::Limits::default();
        let snapshot = self
            .context
            .gather_default_snapshot(&InitialContextInput {
                turn,
                workspace_root: Path::new(&self.workspace_root),
                access_scope: None,
                targets: &[],
                omissions: &[],
                omission_summary: None,
                context_limits: &limits,
                bounded_reconstruction: false,
            })
            .await;
        for notice in &snapshot.notices {
            let claimed = self.session_state.borrow_mut().session.claim_context_notice(notice);
            if claimed {
                self.write_transcript_block(&block(&format!("context: {notice}"), MAX_NOTICE_BYTES))?;
            }
        }
        let mut messages = Vec::new();
        self.context
            .append_default_static(
                &StaticContextInput {
                    project_context: snapshot
                        .contribution
                        .as_ref()
                        .map_or("", |contribution| contribution.content.as_str()),
                    delivery: snapshot.delivery,
                },
                &mut messages,
            )
            .map_err(|error| error.to_string())?;
        self.context
            .append_default_transient(
                &TransientContextInput {
                    workspace_root: Path::new(&self.workspace_root),
                    host_workspace: None,
                    access_scope: None,
                    interactivity: Interactivity::Interactive,
                    permission_mode: self.turns.permission(),
                    tracker: None,
                    history: &history,
                    stale_shell_handles: false,
                },
                &mut messages,
            )
            .await;
        append_history_messages_budgeted_with_steering(
            &mut messages,
            &history,
            HistoryBudget::of_tokens(trogonai_harness_agent::prompt_context::DEFAULT_HISTORY_CONTEXT_BUDGET_TOKENS),
            trogonai_harness_agent::runtime_execution_memory::restored_steering_message,
        );
        messages.push(Message::User {
            content: user.text.clone(),
            images: user.images.clone(),
        });
        let mut verified = VerifiedAttachments::none();
        {
            let held = self.host_store.images.borrow();
            for message in &messages {
                if let Message::User { images, .. } = message {
                    for attachment in images {
                        let snapshot = attachment.snapshot_sha256.as_ref()
                            .and_then(|digest| held.get(digest))
                            .ok_or_else(|| "an image in this conversation is unavailable; start a fresh session or restore its snapshot".to_owned())?;
                        let snapshot = VerifiedSnapshot::verify(attachment, snapshot.clone())
                            .map_err(|error| error.to_string())?;
                        verified.hold(attachment.clone(), snapshot);
                    }
                }
            }
        }
        let source = ProviderSelection {
            provider: ProviderId::Gateway,
            model: model.clone(),
        };
        let messages = trogonai_harness_types::chat::project_provider_replay(&messages, &source).unwrap_or(messages);
        let images = verified.on(&messages);
        Ok(PreparedTurn {
            request: ProviderRequest {
                model: model.clone(),
                messages,
                tools: Vec::new(),
                selected_dynamic: Vec::new(),
                tool_choice: ToolChoice::Auto,
                options: RequestOptions::default(),
                images,
            },
            user,
            context,
        })
    }

    pub(crate) fn commit_completed_turn(
        &self,
        user: UserTurn,
        assistant: String,
        model: ModelId,
        completion: &ProviderCompletion,
    ) -> Result<(), String> {
        let mut turn = AssistantHistoryTurn::new(user, assistant);
        if let Some(parts) = &completion.provider_state_json {
            if parts.len() > trogonai_harness_types::chat::ProviderReplay::MAX_BYTES {
                return Err("the provider replay exceeds the session byte limit".to_owned());
            }
            turn = turn.replaying(trogonai_harness_types::chat::ProviderReplay {
                source: ProviderSelection {
                    provider: ProviderId::Gateway,
                    model,
                },
                parts_json: parts.clone(),
            });
        }
        self.commit_terminal_turn(HistoryTurn::Assistant(Box::new(turn)), completion.usage)
    }

    pub(crate) fn commit_interrupted_turn(
        &self,
        user: UserTurn,
        assistant: String,
        reason: InterruptedTerminalReason,
    ) -> Result<(), String> {
        let mut interrupted = InterruptedHistoryTurn::cancelled(user);
        interrupted.assistant = (!assistant.is_empty()).then_some(assistant);
        interrupted.terminal_reason = reason;
        self.commit_terminal_turn(
            HistoryTurn::Interrupted(Box::new(interrupted)),
            ProviderUsage::default(),
        )
    }

    pub(crate) fn commit_terminal_turn(&self, turn: HistoryTurn, usage: ProviderUsage) -> Result<(), String> {
        let previous = self.session_state.borrow().usage;
        self.session_state.borrow_mut().usage.observe(usage);
        self.append_finished(&FinishedPrompt::new(turn)).map_err(|error| {
            self.session_state.borrow_mut().usage = previous;
            let _ = self.write_transcript_block(&block(
                &format!("session could not be saved: {error}"),
                MAX_NOTICE_BYTES,
            ));
            error
        })
    }
}

impl Runtime {
    pub(crate) fn verified_agent_images(
        &self,
        messages: &[Message],
        user: &UserTurn,
    ) -> Result<VerifiedAttachments, String> {
        let mut verified = VerifiedAttachments::none();
        let held = self.host_store.images.borrow();
        for image in messages
            .iter()
            .filter_map(|message| match message {
                Message::User { images, .. } => Some(images.as_slice()),
                _ => None,
            })
            .flatten()
            .chain(user.images.iter())
        {
            let bytes = image
                .snapshot_sha256
                .as_ref()
                .and_then(|digest| held.get(digest))
                .ok_or_else(|| "an image in this conversation is unavailable".to_owned())?;
            let snapshot = VerifiedSnapshot::verify(image, bytes.clone()).map_err(|error| error.to_string())?;
            verified.hold(image.clone(), snapshot);
        }
        Ok(verified)
    }
}

impl Runtime {
    pub(crate) fn commit_agent_finished(&self, finished: &FinishedPrompt, usage: ProviderUsage) -> Result<(), String> {
        let previous = self.session_state.borrow().usage;
        self.session_state.borrow_mut().usage.observe(usage);
        let (finished, summary) = summarized(finished);
        self.append_finished(&finished).inspect_err(|_| {
            self.session_state.borrow_mut().usage = previous;
        })?;
        if let Some(summary) = summary {
            self.rendering.borrow_mut().show_summary(summary);
        }
        Ok(())
    }
}

/// `finished` with what it cost kept on the turn history stores.
fn summarized(finished: &FinishedPrompt) -> (FinishedPrompt, Option<TurnSummary>) {
    let mut finished = finished.clone();
    let summary = finished.summary.or_else(|| finished.turn.summary());
    if let Some(mut stored) = summary {
        // The durable turn codec stores whole milliseconds. Journal appends require
        // the decoded record to equal the original turn, including both durations.
        let millis = |time: std::time::Duration| {
            std::time::Duration::from_millis(u64::try_from(time.as_millis()).unwrap_or(u64::MAX))
        };
        stored.duration = millis(stored.duration);
        stored.thinking = millis(stored.thinking);
        finished.turn.set_summary(stored);
    }
    (finished, summary)
}

#[cfg(test)]
mod tests;
