use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_permissions::classification::ReviewOrigin;
use trogonai_harness_types::{Credential, ModelId};

use crate::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt, QueuedRecovery};

use super::*;
use std::num::{NonZeroU64, NonZeroUsize};
use trogonai_harness_session::{
    DurableBytes, ProviderAttempts, RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState, TurnAuthority,
};
use trogonai_harness_types::ProviderId;
use trogonai_harness_types::UserTurn;
use trogonai_harness_types::execution::ExecutionMemory;
use trogonai_harness_types::recovery::{ModelRecoveryAction, ModelRecoveryCause};

#[derive(Default)]
struct Cleared(Mutex<usize>);

#[async_trait(?Send)]
impl RecoveryCheckpointStore for Cleared {
    async fn set(
        &self,
        _checkpoint: trogonai_harness_session::RecoveryCheckpoint,
    ) -> Result<(), crate::runtime_deps::CheckpointNotKeptError> {
        Ok(())
    }

    async fn clear(&self) -> Result<(), crate::runtime_deps::CheckpointNotKeptError> {
        *self.0.lock().expect("unpoisoned") += 1;
        Ok(())
    }
}

#[derive(Default)]
struct Restored(Mutex<Vec<String>>);

#[async_trait(?Send)]
impl FailedPromptRestorer for Restored {
    async fn restore_failed_prompt(&self, prompt: &str) {
        self.0.lock().expect("unpoisoned").push(prompt.to_owned());
    }
}

fn queued(prompt: &str) -> QueuedPrompt {
    let route = PromptRoute {
        model: ModelId::new("rust-model").expect("model"),
        authorization: Credential::new("secret").expect("credential").into(),
        credential_source: None,
    };
    QueuedPrompt::new(
        prompt,
        route,
        PermissionSnapshot {
            mode: PermissionMode::Auto,
        },
    )
}

#[test]
fn cancel_clears_when_a_store_is_present() {
    let store = Cleared::default();
    block_on(clear_recovery_checkpoint_on_user_cancel(Some(&store)));
    assert_eq!(*store.0.lock().expect("unpoisoned"), 1);
}

fn recovery_job() -> QueuedRecovery {
    QueuedRecovery {
        checkpoint: RecoveryCheckpoint {
            disposition: RecoveryCheckpointDisposition::Continuable,
            turn_id: NonZeroU64::new(41).expect("a turn is never zero"),
            user: UserTurn::new("unfinished prompt"),
            assistant_source: DurableBytes::default(),
            execution: ExecutionMemory::default(),
            cause: ModelRecoveryCause::NetworkInterrupted,
            action: ModelRecoveryAction::Paused,
            tool_state: RecoveryToolState::default(),
            authority: TurnAuthority::new(
                ProviderId::Gateway,
                ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id"),
            ),
            requested_fast_mode: false,
            fast_mode: false,
            attempts: ProviderAttempts::new(NonZeroUsize::new(3).expect("a provider is allowed at least one attempt")),
        },
        source_already_presented: false,
    }
}

#[test]
fn restore_skips_recovery_jobs_even_for_root_turns() {
    let restorer = Restored::default();
    let mut job = queued("resume me");
    job.recovery = Some(recovery_job());
    block_on(restore_prompt_after_terminal_failure(
        Some(&restorer),
        &job,
        ReviewOrigin::Root,
    ));
    assert!(restorer.0.lock().expect("unpoisoned").is_empty());
}

#[test]
fn restore_skips_subagent_recovery_and_empty_prompts() {
    let restorer = Restored::default();
    block_on(restore_prompt_after_terminal_failure(
        Some(&restorer),
        &queued("  "),
        ReviewOrigin::Root,
    ));
    block_on(restore_prompt_after_terminal_failure(
        Some(&restorer),
        &queued("keep"),
        ReviewOrigin::Subagent,
    ));
    assert!(restorer.0.lock().expect("unpoisoned").is_empty());

    block_on(restore_prompt_after_terminal_failure(
        Some(&restorer),
        &queued("  hello  "),
        ReviewOrigin::Root,
    ));
    assert_eq!(&*restorer.0.lock().expect("unpoisoned"), &["hello".to_owned()]);
}
