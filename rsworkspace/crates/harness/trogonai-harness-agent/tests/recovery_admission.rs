//! Noncontinuable checkpoints cannot reopen an execution loop.

#![allow(clippy::unwrap_used)]

use std::num::{NonZeroU64, NonZeroUsize};
use trogonai_harness_agent::loop_state::{TurnLoopStart, TurnLoopStartError, TurnLoopState};
use trogonai_harness_agent::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt, QueuedRecovery};
use trogonai_harness_agent::runtime_config::{GatewayTarget, RuntimeConfig};
use trogonai_harness_host::trace::TraceContext;
use trogonai_harness_session::{
    DurableBytes, ProviderAttempts, RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState, TurnAuthority,
};
use trogonai_harness_types::{CredentialAccountId, CredentialAuthority, CredentialSource};
use trogonai_harness_types::{ModelId, ModelRecoveryAction, ModelRecoveryCause, ProviderId, UserTurn};

fn recovery_job() -> QueuedPrompt {
    let model = ModelId::new("rust/fixture1").unwrap();
    let mut job = QueuedPrompt::new(
        "continue",
        PromptRoute {
            model: model.clone(),
            authorization: trogonai_harness_types::gateway::Credential::new("fixture-secret")
                .unwrap()
                .into(),
            credential_source: None,
        },
        PermissionSnapshot {
            mode: trogonai_harness_contracts::PermissionMode::Ask,
        },
    );
    job.recovery = Some(QueuedRecovery {
        source_already_presented: false,
        checkpoint: RecoveryCheckpoint {
            disposition: RecoveryCheckpointDisposition::HistoryOnly,
            turn_id: NonZeroU64::new(1).unwrap(),
            user: UserTurn::new("original request"),
            assistant_source: DurableBytes::new("saved partial reply"),
            execution: Default::default(),
            cause: ModelRecoveryCause::NetworkInterrupted,
            action: ModelRecoveryAction::ContinuingResponse,
            tool_state: RecoveryToolState::default(),
            authority: TurnAuthority::new(ProviderId::Gateway, model),
            requested_fast_mode: false,
            fast_mode: false,
            attempts: ProviderAttempts::new(NonZeroUsize::new(3).unwrap()),
        },
    });
    job
}

#[test]
fn history_only_recovery_is_refused_before_a_loop_can_be_opened() {
    let job = recovery_job();
    let config = RuntimeConfig::new(
        GatewayTarget::new(trogonai_harness_gateway::ChatUrl::default(), 3),
        trogonai_harness_host::CancelToken::new(),
    );
    let result = TurnLoopState::begin(TurnLoopStart {
        config: &config,
        job: &job,
        context_enabled: false,
        turn_context: TraceContext::default(),
        stable_prefix: &[],
        history_messages: &[],
        project_notes: None,
    });
    assert!(
        matches!(result, Err(TurnLoopStartError::NoncontinuableRecovery)),
        "a noncontinuable checkpoint admitted a new execution loop"
    );
}

#[test]
fn recovery_account_guard_rejects_changed_missing_or_different_source_witnesses() {
    let mut job = recovery_job();
    let checkpoint = &mut job.recovery.as_mut().unwrap().checkpoint;
    checkpoint.disposition = RecoveryCheckpointDisposition::Continuable;
    let original = CredentialAccountId::parse("fixture-original-account").unwrap();
    let other = CredentialAccountId::parse("fixture-other-account").unwrap();
    let source = CredentialSource::ChatgptSubscription;
    checkpoint.authority.credential_source = Some(source);
    checkpoint.authority.credential_identity = CredentialAuthority::derive(source, Some(&original));
    checkpoint.attempts = ProviderAttempts::restored(NonZeroUsize::new(3).unwrap(), 1, false).unwrap();
    let rejects = |source, account| {
        trogonai_harness_agent::checkpoint::should_reject_recovery_authority(checkpoint, source, account)
    };
    assert!(!rejects(Some(source), Some(&original)));
    assert!(rejects(Some(source), Some(&other)));
    assert!(rejects(Some(source), None));
    assert!(rejects(None, Some(&original)));
    assert!(rejects(Some(CredentialSource::GrokSubscription), Some(&original)));
}

#[test]
fn captured_configured_checkpoint_authority_roundtrips_its_source_witness() {
    struct Binding;
    impl trogonai_harness_types::provider::ConfiguredProviderRegistry for Binding {
        fn binding_identity(&self, _: &str) -> Option<[u8; 32]> {
            Some([7; 32])
        }
    }
    let mut job = recovery_job();
    let checkpoint = &mut job.recovery.as_mut().unwrap().checkpoint;
    checkpoint.disposition = RecoveryCheckpointDisposition::Continuable;
    checkpoint.authority.provider = ProviderId::parse("fixture").unwrap().bind(&Binding).unwrap();
    checkpoint.authority.credential_source = Some(trogonai_harness_types::CredentialSource::Configured);
    checkpoint.authority.credential_identity =
        trogonai_harness_types::CredentialAuthority::derive(trogonai_harness_types::CredentialSource::Configured, None);
    let mut wire = trogonai_harness_session::recovery_checkpoint_json(checkpoint);
    assert_eq!(wire["version"], 3);
    assert_eq!(
        trogonai_harness_session::parse_recovery_checkpoint(&wire).unwrap(),
        *checkpoint
    );
    wire["version"] = 2.into();
    assert!(trogonai_harness_session::parse_recovery_checkpoint(&wire).is_err());
    assert!(
        trogonai_harness_session::parse_turn_authority(&trogonai_harness_session::turn_authority_json(
            &checkpoint.authority
        ))
        .is_err()
    );
    wire["version"] = 3.into();
    wire["authority"]["credential_identity"] = serde_json::Value::Null;
    assert!(trogonai_harness_session::parse_recovery_checkpoint(&wire).is_err());
    wire = trogonai_harness_session::recovery_checkpoint_json(checkpoint);
    wire["authority"]["provider"] = serde_json::json!({"name":"fixture"});
    assert!(trogonai_harness_session::parse_recovery_checkpoint(&wire).is_err());
    wire = trogonai_harness_session::recovery_checkpoint_json(checkpoint);
    wire["authority"]["provider"] = "gateway".into();
    assert!(trogonai_harness_session::parse_recovery_checkpoint(&wire).is_err());
    wire = trogonai_harness_session::recovery_checkpoint_json(checkpoint);
    wire["authority"]["credential_source"] = "host_managed".into();
    assert!(trogonai_harness_session::parse_recovery_checkpoint(&wire).is_err());
}
