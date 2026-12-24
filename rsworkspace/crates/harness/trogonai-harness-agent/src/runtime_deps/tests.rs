use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::Mutex;

use trogonai_harness_session::TurnAuthority;
use trogonai_harness_session::durable::DurableBytes;
use trogonai_harness_session::durable_state::{ProviderAttempts, RecoveryCheckpointDisposition, RecoveryToolState};
use trogonai_harness_types::UserTurn;
use trogonai_harness_types::execution::ExecutionMemory;
use trogonai_harness_types::{ModelRecoveryAction, ModelRecoveryCause, ProviderId};

use super::*;

fn checkpoint() -> RecoveryCheckpoint {
    RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(4).expect("a turn"),
        user: UserTurn::new("keep going"),
        assistant_source: DurableBytes::new("as far as it got"),
        execution: ExecutionMemory::default(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::ContinuingResponse,
        tool_state: RecoveryToolState::Uncertain,
        authority: TurnAuthority::new(
            ProviderId::Gateway,
            ModelId::new("anthropic/claude-sonnet-4").expect("a model"),
        ),
        requested_fast_mode: true,
        fast_mode: false,
        attempts: ProviderAttempts::restored(NonZeroUsize::new(3).expect("three"), 1, true)
            .expect("a budget that adds up"),
    }
}

struct FullDisk;

#[async_trait(?Send)]
impl RecoveryCheckpointStore for FullDisk {
    async fn set(&self, _checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKeptError> {
        Err(CheckpointNotKeptError::new("no room left"))
    }
}

#[derive(Default)]
struct SystemOnly {
    written: Mutex<Vec<String>>,
}

#[async_trait(?Send)]
impl NoticeSink for SystemOnly {
    async fn push_system(&self, text: &str) {
        self.written
            .lock()
            .expect("a sink no test poisoned")
            .push(text.to_owned());
    }
}

#[derive(Default)]
struct Deduplicating {
    system: Mutex<Vec<String>>,
    context: Mutex<Vec<String>>,
}

#[async_trait(?Send)]
impl NoticeSink for Deduplicating {
    async fn push_system(&self, text: &str) {
        self.system
            .lock()
            .expect("a sink no test poisoned")
            .push(text.to_owned());
    }

    async fn push_context(&self, text: &str) {
        self.context
            .lock()
            .expect("a sink no test poisoned")
            .push(text.to_owned());
    }
}

#[test]
fn a_checkpoint_that_was_not_kept_says_why() {
    let refusal = futures_executor::block_on(FullDisk.set(checkpoint())).expect_err("a full disk keeps nothing");
    assert_eq!(refusal.reason, "no room left");
    assert_eq!(
        refusal.to_string(),
        "the recovery checkpoint was not kept: no room left"
    );
}

#[test]
fn a_host_with_nowhere_to_deduplicate_still_gets_the_notice() {
    let sink = SystemOnly::default();
    futures_executor::block_on(sink.push_context("the context is nearly full"));
    assert_eq!(
        sink.written.lock().expect("a sink no test poisoned").as_slice(),
        ["the context is nearly full"]
    );
}

#[test]
fn a_host_with_somewhere_to_deduplicate_gets_it_there_instead() {
    let sink = Deduplicating::default();
    futures_executor::block_on(sink.push_context("the context is nearly full"));
    futures_executor::block_on(sink.push_system("rerouting"));
    assert_eq!(
        sink.context.lock().expect("a sink no test poisoned").as_slice(),
        ["the context is nearly full"]
    );
    assert_eq!(
        sink.system.lock().expect("a sink no test poisoned").as_slice(),
        ["rerouting"]
    );
}

#[test]
fn a_neutral_accent_is_the_absence_of_one() {
    let styles = DiffMarkerStyles::default();
    assert!(styles.added.is_empty() && styles.removed.is_empty());
}

#[test]
fn every_emission_carries_text_whoever_wrote_it() {
    assert_eq!(TextEmission::Operational("rerouting".to_owned()).text(), "rerouting");
    assert_eq!(TextEmission::AssistantRendered("**hi**".to_owned()).text(), "**hi**");
}

#[test]
fn a_first_report_names_no_reason_a_retry_would_be_unsafe() {
    let request = RouteRecoveryRequest::new(
        ModelId::new("a").expect("a model"),
        ModelId::new("b").expect("a model"),
        true,
        true,
        FinishReason::ProviderError,
        0,
    );
    assert!(request.unsafe_no_retry_reason.is_none());
    assert!(request.provider_failure_detail.is_none());
}
