//! Recovery checkpoint clearing and failed-prompt restoration at turn endings.

use trogonai_harness_permissions::classification::ReviewOrigin;

use crate::prompt_queue::QueuedPrompt;
use crate::runtime_deps::{FailedPromptRestorer, RecoveryCheckpointStore};

/// Clears a durable recovery checkpoint when a person cancels the turn.
///
/// A user-cancelled turn's checkpoint dies with it; otherwise the next resume
/// would auto-continue a turn the person explicitly stopped.
pub async fn clear_recovery_checkpoint_on_user_cancel(store: Option<&dyn RecoveryCheckpointStore>) {
    if let Some(store) = store {
        let _ = store.clear().await;
    }
}

/// Hands a terminally failed root turn's prompt back to the composer.
///
/// Only genuine user turns restore: resumed recovery jobs and subagent turns
/// keep their own state.
pub async fn restore_prompt_after_terminal_failure(
    restorer: Option<&dyn FailedPromptRestorer>,
    job: &QueuedPrompt,
    origin: ReviewOrigin,
) {
    if origin != ReviewOrigin::Root || job.recovery.is_some() {
        return;
    }
    let prompt = job.prompt.trim();
    if prompt.is_empty() {
        return;
    }
    if let Some(restorer) = restorer {
        restorer.restore_failed_prompt(prompt).await;
    }
}

#[cfg(test)]
mod tests;
