//! What the turn does once permission denials stop being an accident.
//!
//! A denied tool call is ordinary: the model tries something, a rule says no,
//! and the model tries a safer route. Three complete rounds of that with no
//! success in between is no longer the model exploring, it is the model looping,
//! and the turn stops asking the provider for another idea it cannot run.

use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::denial_reason;
use trogonai_harness_permissions::{RootContextError, RootUserContext};
use trogonai_harness_text::ModelScalar;
use trogonai_harness_tooling::tracked_mutations::TrackedTool;
use trogonai_harness_types::execution::ExecutionMemory;
use trogonai_harness_types::{Message, ToolCall, ToolStatus};

use crate::finalization::PromptOutcome;
use crate::runtime_config::StepBudget;

use crate::constants::MAX_AUTOMATIC_NON_ALLOW_RESPONSE_GROUPS;
pub use crate::constants::{PERMISSION_RECOVERY_FALLBACK, PERMISSION_RECOVERY_FINAL_GUIDANCE};

/// How a turn that has run out of safe alternatives should end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionRecoveryPlan {
    /// Recovery has not been exhausted; the model may keep trying tools.
    ContinueWithTools,
    /// Let the model answer once more, without calling tools.
    FinalModelResponse,
    /// There is no step left to answer with, so the turn answers itself.
    LocalFallback,
}

/// How the turn should end, given what it has already tried.
///
/// A last model response still costs a step, so a turn that has none left says
/// the fallback itself rather than asking for a response it cannot afford.
#[must_use]
pub fn permission_recovery_plan(
    messages: &[Message],
    step_limit: MaxAgentSteps,
    completed_steps: usize,
) -> PermissionRecoveryPlan {
    if !automatic_recovery_exhausted(messages) {
        return PermissionRecoveryPlan::ContinueWithTools;
    }
    if step_limit.allows_step(completed_steps) {
        PermissionRecoveryPlan::FinalModelResponse
    } else {
        PermissionRecoveryPlan::LocalFallback
    }
}

/// What a turn with no step left says, and what the trace calls the ending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExhaustedTurn<'a> {
    /// The line the person reads and the history keeps.
    pub notice: &'a str,
    /// How the trace names the ending.
    pub trace_outcome: PromptOutcome,
}

impl<'a> ExhaustedTurn<'a> {
    /// The ending of a turn whose permission recovery found no safe alternative.
    #[must_use]
    pub const fn permission_recovery() -> Self {
        Self {
            notice: PERMISSION_RECOVERY_FALLBACK,
            trace_outcome: PromptOutcome::PermissionRecoveryFallback,
        }
    }

    /// The ending of a subagent turn whose report fell due and was not given.
    #[must_use]
    pub const fn report_due() -> Self {
        Self {
            notice: crate::constants::REPORT_DUE_FALLBACK,
            trace_outcome: PromptOutcome::ReportDue,
        }
    }

    /// The ending of a turn whose replies used every token its budget allows,
    /// told with `notice`.
    #[must_use]
    pub const fn token_limit(notice: &'a str) -> Self {
        Self {
            notice,
            trace_outcome: PromptOutcome::TokenLimit,
        }
    }

    /// The ending of a turn that spent every step `budget` allows.
    #[must_use]
    pub fn step_limit(budget: &'a StepBudget) -> Self {
        Self {
            notice: &budget.notice,
            trace_outcome: PromptOutcome::StepLimit,
        }
    }
}

/// The report-due notice, followed by the files the turn changed.
///
/// A child that gave no report has still left its work on disk; naming
/// where tells whoever delegated it what to look at. Writes and edits come
/// from the turn's file evidence; deletes, renames and copies, which that
/// evidence does not record, from the calls that made them.
#[must_use]
pub fn report_due_notice(execution: &ExecutionMemory) -> String {
    let written = execution
        .files
        .iter()
        .filter(|evidence| evidence.status.succeeded() && crate::execution_memory::is_mutation(evidence.action));
    let mut paths: Vec<String> = written.map(|evidence| evidence.path.clone()).collect();
    for step in &execution.tool_steps {
        for call in &step.tool_calls {
            let Some(tool) = TrackedTool::of(&call.name) else {
                continue;
            };
            if !step
                .tool_results
                .iter()
                .any(|result| result.call == call.id && result.status.succeeded())
            {
                continue;
            }
            let Ok(serde_json::Value::Object(arguments)) = serde_json::from_str(&call.arguments_json) else {
                continue;
            };
            // A copy leaves its source as it was; only the destination changed.
            let keys: &[&str] = match tool {
                TrackedTool::Delete => &["path"],
                TrackedTool::Rename => &["old_path", "new_path"],
                TrackedTool::Copy => &["destination"],
            };
            for key in keys {
                if let Some(path) = arguments.get(*key).and_then(serde_json::Value::as_str) {
                    paths.push(path.to_owned());
                }
            }
        }
    }
    let mut changed: Vec<String> = Vec::new();
    for path in paths {
        if !changed.contains(&path) {
            changed.push(path);
        }
    }
    let mut notice = crate::constants::REPORT_DUE_FALLBACK.to_owned();
    if changed.is_empty() {
        return notice;
    }
    let named = changed
        .iter()
        .take(crate::constants::MAX_NAMED_CHANGED_FILES)
        .map(|path| ModelScalar::encode(path).to_string())
        .collect::<Vec<_>>()
        .join(", ");
    notice.push_str(" Files it changed: ");
    notice.push_str(&named);
    let rest = changed.len().saturating_sub(crate::constants::MAX_NAMED_CHANGED_FILES);
    if rest > 0 {
        notice.push_str(&format!(", and {rest} more"));
    }
    notice.push('.');
    notice
}

/// How a turn that ran out of steps should account for itself.
///
/// A turn that spent its last step recovering from a permission denial says so, because the
/// step limit is the mechanism and the blocked action is the reason, and only the reason tells
/// a person what to do next.
#[must_use]
pub fn exhausted_turn<'budget>(
    messages: &[Message],
    budget: &'budget StepBudget,
    completed_steps: usize,
) -> ExhaustedTurn<'budget> {
    if permission_recovery_plan(messages, budget.limit, completed_steps) == PermissionRecoveryPlan::LocalFallback {
        return ExhaustedTurn::permission_recovery();
    }
    ExhaustedTurn::step_limit(budget)
}

/// Whether the history shows enough consecutive denied rounds to give up.
///
/// Only a *complete* round counts: a round still missing results is the turn in
/// progress, not a refusal. One success anywhere in a round clears the tally,
/// because the model found a route that works and is no longer looping.
#[must_use]
pub fn automatic_recovery_exhausted(messages: &[Message]) -> bool {
    let mut blocked_groups: usize = 0;
    let mut index = 0;
    while index < messages.len() {
        let Message::Assistant { tool_calls, .. } = &messages[index] else {
            index += 1;
            continue;
        };
        if tool_calls.is_empty() {
            index += 1;
            continue;
        }

        let mut group_end = index + 1;
        while group_end < messages.len() && !matches!(messages[group_end], Message::Assistant { .. }) {
            group_end += 1;
        }
        let results = &messages[index + 1..group_end];

        if response_group_complete(results, tool_calls) {
            let mut has_permission_denial = false;
            let mut has_success = false;
            for message in results {
                let Message::ToolResult { content, status, .. } = message else {
                    continue;
                };
                if *status == ToolStatus::Success {
                    has_success = true;
                }
                if denial_reason(content).is_some() {
                    has_permission_denial = true;
                }
            }
            if has_permission_denial {
                blocked_groups = blocked_groups.saturating_add(1);
            } else if has_success {
                blocked_groups = 0;
            }
        }

        index = group_end;
    }
    blocked_groups >= MAX_AUTOMATIC_NON_ALLOW_RESPONSE_GROUPS
}

/// Whether every call in a round has been answered.
fn response_group_complete(results: &[Message], calls: &[ToolCall]) -> bool {
    calls.iter().all(|call| {
        results
            .iter()
            .any(|result| matches!(result, Message::ToolResult { tool_call_id, .. } if *tool_call_id == call.id))
    })
}

/// The root context a tool execution is judged against, carrying what the
/// person said while answering prompts in this turn.
///
/// Only the person's own words are carried. A model's account of the same call
/// is the thing being judged, so letting it into the context it is judged
/// against would let a turn talk itself into permission.
pub fn build_tool_execution_root_user_context(
    root_user_context: &RootUserContext,
    within_turn_suffix: &[Message],
    pending_user_suffix: &[Message],
) -> Result<RootUserContext, RootContextError> {
    let feedback: Vec<String> = within_turn_suffix
        .iter()
        .chain(pending_user_suffix)
        .filter_map(trusted_permission_feedback)
        .map(str::to_owned)
        .collect();
    root_user_context.with_permission_feedback(&feedback)
}

/// What a person said answering a permission prompt, when they said anything.
fn trusted_permission_feedback(message: &Message) -> Option<&str> {
    match message {
        Message::PermissionFeedback { content, .. } if !content.is_empty() => Some(content),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
