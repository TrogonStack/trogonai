use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use nkeys::KeyPair;
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, ReadFrom, ReadStreamRequest, ReadStreamResponse,
    StreamAppend, StreamEvent, StreamPosition, StreamRead, StreamWritePrecondition,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuthorizationAttemptId, AuthorizationAttemptRef, CleanupObligationKind, ConnectionId,
    CredentialResourceParent, GrantedAuthority, ProjectResourceParent, ProviderScope, ScopeEvidence,
    StageDiscardTerminalOutcome, StagePromotionBinding, StagePromotionProtection, access_expiry,
    credential_resource_parent,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialKind, CredentialLifecycle, CredentialPurpose, PromoteTokenBundle, StageTokenBundle, TokenBundle,
};

use super::ports::{
    AttemptStageFacts, CommittedActivation, StageAuthority, StageCaller, StageClaimState, StageMaterial,
    StageMaterialPromotion, StageTarget, StageTerminalAttempt,
};
use super::service::{CloseEvidence, StageCustodyService};
use super::state::{StagedCredentialOutcome, StagedLifecycle};
use super::store::StageStore;
use super::wire::{get_staged, resolve_failure};
use super::{StageError, live_secret_ref_for_connection, staged_secret_ref_for_attempt};
use crate::broker_credential_history::CredentialHistoryStore;
use trogonai_secrets_exchange_proto::v1alpha1::{
    GetStagedTokenBundleRequest, ResolveFailureCategory, get_staged_token_bundle_response,
};

#[derive(Clone, Default)]
struct TestStore {
    reads: Arc<AtomicUsize>,
    streams: Arc<Mutex<HashMap<String, Vec<StreamEvent>>>>,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
enum TestStoreError {
    #[error("stream moved")]
    Conflict,
    #[error("stream is missing")]
    Missing,
}

impl StreamRead<str> for TestStore {
    type Error = TestStoreError;

    async fn read_stream(&self, request: ReadStreamRequest<'_, str>) -> Result<ReadStreamResponse, Self::Error> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        let streams = self.streams.lock().unwrap_or_else(PoisonError::into_inner);
        let events = streams.get(request.stream_id).cloned().unwrap_or_default();
        let current_position = events.last().map(|event| event.stream_position);
        let events = match request.from {
            ReadFrom::Beginning => events,
            ReadFrom::Position(position) => events
                .into_iter()
                .filter(|event| event.stream_position >= position)
                .collect(),
        };
        Ok(ReadStreamResponse {
            current_position,
            events,
        })
    }
}

impl StreamAppend<str> for TestStore {
    type Error = TestStoreError;

    async fn append_stream(&self, request: AppendStreamRequest<'_, str>) -> Result<AppendStreamResponse, Self::Error> {
        let mut streams = self.streams.lock().unwrap_or_else(PoisonError::into_inner);
        let events = streams.entry(request.stream_id.to_owned()).or_default();
        let current = events.last().map(|event| event.stream_position);
        let allowed = match request.stream_write_precondition {
            StreamWritePrecondition::Any => true,
            StreamWritePrecondition::StreamExists => current.is_some(),
            StreamWritePrecondition::NoStream => current.is_none(),
            StreamWritePrecondition::At(position) => current == Some(position),
        };
        if !allowed {
            return Err(TestStoreError::Conflict);
        }
        let mut position = current.map_or(0, StreamPosition::as_u64);
        for event in request.events {
            position += 1;
            events.push(StreamEvent {
                stream_id: request.stream_id.to_owned(),
                event,
                stream_position: StreamPosition::try_new(position).map_err(|_| TestStoreError::Conflict)?,
                recorded_at: Default::default(),
            });
        }
        let stream_position = events
            .last()
            .map(|event| event.stream_position)
            .ok_or(TestStoreError::Missing)?;
        Ok(AppendStreamResponse { stream_position })
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        match error {
            TestStoreError::Conflict => AppendFailure::WriteConflict,
            TestStoreError::Missing => AppendFailure::Fatal,
        }
    }
}

fn project() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: "project-1".to_owned(),
        }),
    }
}

fn parent() -> CredentialResourceParent {
    CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Project(Box::new(project()))),
    }
}

fn connection_id() -> ConnectionId {
    ConnectionId {
        value: "connection-1".to_owned(),
    }
}

fn attempt_id() -> AuthorizationAttemptId {
    AuthorizationAttemptId {
        value: "attempt-1".to_owned(),
    }
}

fn attempt_ref() -> AuthorizationAttemptRef {
    AuthorizationAttemptRef {
        attempt_id: MessageField::some(attempt_id()),
        resource_parent: MessageField::some(project()),
    }
}

fn staged_ref() -> SecretRef {
    staged_secret_ref_for_attempt(&attempt_id())
}

fn live_ref() -> SecretRef {
    live_secret_ref_for_connection(&project(), &connection_id())
}

fn bundle(secret_ref: &SecretRef, version: u64) -> TokenBundle {
    TokenBundle {
        secret_version_ref: MessageField::some(SecretVersionRef {
            secret: MessageField::some(secret_ref.clone()),
            version,
        }),
        refresh_token_expires_at: MessageField::default(),
        granted_authority: MessageField::some(GrantedAuthority {
            scopes: vec![ProviderScope {
                value: "read".to_owned(),
            }],
            resource_refs: Vec::new(),
            evidence: ScopeEvidence::ProviderReported.into(),
        }),
        access_expiry: MessageField::some(AccessExpiry {
            evidence: Some(access_expiry::Evidence::Unknown(Box::default())),
        }),
    }
}

fn stage_command() -> StageTokenBundle {
    StageTokenBundle {
        secret_ref: MessageField::some(staged_ref()),
        attempt_ref: MessageField::some(attempt_ref()),
        connection_id: MessageField::some(connection_id()),
        bundle: MessageField::some(bundle(&staged_ref(), 1)),
        expires_at: MessageField::some(Timestamp {
            seconds: 1_000,
            nanos: 0,
            ..Default::default()
        }),
        resource_parent: MessageField::some(parent()),
    }
}

fn binding(generation: u64) -> StagePromotionBinding {
    StagePromotionBinding {
        attempt_ref: MessageField::some(attempt_ref()),
        staged_bundle_ref: MessageField::some(SecretVersionRef {
            secret: MessageField::some(staged_ref()),
            version: 1,
        }),
        connection_id: MessageField::some(connection_id()),
        authorization_generation: generation,
    }
}

fn caller(tenant: &str) -> StageCaller {
    let subject = format!("{tenant}.secrets.v1.service.connections.SecretExchangeService.GetStagedTokenBundle");
    StageCaller::from_subject(&subject, super::StageMethod::GetStagedTokenBundle).expect("caller")
}

#[derive(Clone)]
struct FakeAuthority {
    facts: AttemptStageFacts,
    activation: Option<CommittedActivation>,
}

impl StageAuthority for FakeAuthority {
    async fn admit(
        &self,
        _caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<AttemptStageFacts, StageError> {
        if &self.facts.attempt_ref != attempt_ref {
            return Err(StageError::Denied);
        }
        Ok(self.facts.clone())
    }

    async fn activation(
        &self,
        protection: &StagePromotionProtection,
    ) -> Result<Option<CommittedActivation>, StageError> {
        Ok(self
            .activation
            .clone()
            .filter(|activation| &activation.protection == protection))
    }
}

#[derive(Clone, Default)]
struct FakeMaterial {
    fail_promote: bool,
    fail_destroy: bool,
}

impl StageMaterial for FakeMaterial {
    async fn promote(
        &self,
        request: StageMaterialPromotion,
    ) -> Result<super::ports::PromotedStageMaterial, StageError> {
        if self.fail_promote {
            return Err(StageError::Unavailable("material unavailable".to_owned()));
        }
        let version = request
            .expected_live_version
            .map_or(1, |reference| reference.version + 1);
        Ok(super::ports::PromotedStageMaterial {
            live_bundle_ref: SecretVersionRef {
                secret: MessageField::some(request.live_secret_ref),
                version,
            },
        })
    }

    async fn destroy(&self, _staged_bundle_ref: &SecretVersionRef) -> Result<(), StageError> {
        if self.fail_destroy {
            return Err(StageError::Unavailable("destroy unavailable".to_owned()));
        }
        Ok(())
    }
}

fn fresh_facts() -> AttemptStageFacts {
    AttemptStageFacts {
        attempt_ref: attempt_ref(),
        target: StageTarget::Fresh {
            connection_id: connection_id(),
        },
        captured_staged_ref: Some(SecretVersionRef {
            secret: MessageField::some(staged_ref()),
            version: 1,
        }),
        claim: StageClaimState::Held,
        terminal: None,
    }
}

fn service(
    authority: FakeAuthority,
    material: FakeMaterial,
) -> StageCustodyService<TestStore, FakeAuthority, FakeMaterial> {
    let history = CredentialHistoryStore::new(TestStore::default(), parent());
    StageCustodyService::new(StageStore::new(history), authority, material)
}

fn fresh_service() -> StageCustodyService<TestStore, FakeAuthority, FakeMaterial> {
    service(
        FakeAuthority {
            facts: fresh_facts(),
            activation: None,
        },
        FakeMaterial::default(),
    )
}

fn tenant() -> String {
    KeyPair::new_account().public_key()
}

#[tokio::test]
async fn invalid_stage_is_rejected_before_reading_the_stream() {
    let service = fresh_service();
    let mut invalid = stage_command();
    invalid.bundle = MessageField::some(bundle(&staged_ref(), 2));

    assert!(matches!(
        service.stage_token_bundle(invalid).await,
        Err(StageError::Invalid(_))
    ));
    let store = service.store().history().inner();
    assert_eq!(store.reads.load(Ordering::Relaxed), 0);
    assert!(store.streams.lock().unwrap_or_else(PoisonError::into_inner).is_empty());
}

#[test]
fn replay_still_rejects_a_staged_bundle_with_an_invalid_initial_version() {
    use trogon_decider::Evolve as _;
    use trogonai_secrets_credentials_proto::v1alpha1::CredentialBundleStaged;

    let raw = stage_command();
    let event = CredentialBundleStaged {
        secret_ref: raw.secret_ref,
        attempt_ref: raw.attempt_ref,
        connection_id: raw.connection_id,
        bundle: MessageField::some(bundle(&staged_ref(), 2)),
        expires_at: raw.expires_at,
        resource_parent: raw.resource_parent,
    };
    assert!(matches!(
        super::StagedCredentialState::default().evolve(&event.into()),
        Err(super::StageCommandError::Invalid(_))
    ));
}

#[tokio::test]
async fn protection_must_match_the_staged_connection_at_decision_and_replay() {
    use trogon_decider::Evolve as _;
    use trogon_decider_runtime::{CommandError, CommandExecution, DecisionError};
    use trogonai_secrets_credentials_proto::v1alpha1::{CredentialStagePromotionProtected, ProtectStagePromotion};

    let service = fresh_service();
    service.stage_token_bundle(stage_command()).await.expect("stage");
    let snapshot = service.store().load_by_secret_ref(&staged_ref()).await.expect("load");
    let mut different = binding(1);
    different.connection_id = MessageField::some(ConnectionId {
        value: "other".to_owned(),
    });
    let raw = ProtectStagePromotion {
        secret_ref: MessageField::some(staged_ref()),
        resource_parent: MessageField::some(parent()),
        binding: MessageField::some(different),
    };
    let command = super::ProtectStagePromotionCommand::new(&parent(), raw.clone()).expect("well-formed binding");
    let event = CredentialStagePromotionProtected {
        secret_ref: raw.secret_ref,
        resource_parent: raw.resource_parent,
        binding: raw.binding,
    };
    assert!(matches!(
        CommandExecution::new(service.store().history().inner(), &command)
            .execute()
            .await,
        Err(CommandError::Decision(DecisionError::Rejected(
            super::StageCommandError::ScopeMismatch
        )))
    ));
    assert!(matches!(
        snapshot.state.evolve(&event.into()),
        Err(super::StageCommandError::ScopeMismatch)
    ));
}

#[tokio::test]
async fn staging_is_idempotent_and_metadata_issues_the_live_target() {
    let service = fresh_service();
    let caller = caller(&tenant());

    let first = service.stage_token_bundle(stage_command()).await.expect("stage");
    assert_eq!(first.staged_bundle_ref.secret.as_option(), Some(&staged_ref()));
    assert_eq!(first.staged_bundle_ref.version, 1);
    assert_eq!(first.stage_stream_revision, 1);

    let repeated = service.stage_token_bundle(stage_command()).await.expect("repeat");
    assert_eq!(repeated, first);

    let metadata = service
        .staged(&caller, &attempt_ref(), None)
        .await
        .expect("metadata")
        .expect("present");
    assert_eq!(metadata.staged_bundle_ref, first.staged_bundle_ref);
    assert_eq!(metadata.live_secret_ref, live_ref());
    assert_eq!(metadata.live_bundle_generation, 1);

    let missing = service
        .staged(
            &caller,
            &AuthorizationAttemptRef {
                attempt_id: MessageField::some(AuthorizationAttemptId {
                    value: "unknown".to_owned(),
                }),
                resource_parent: MessageField::some(project()),
            },
            None,
        )
        .await;
    assert!(matches!(missing, Err(StageError::Denied)));
}

#[tokio::test]
async fn protection_is_exact_and_idempotent() {
    let service = fresh_service();
    let caller = caller(&tenant());
    service.stage_token_bundle(stage_command()).await.expect("stage");

    let protection = service.protect(&caller, binding(1)).await.expect("protect");
    assert_eq!(protection.stage_stream_revision, 2);
    assert_eq!(protection.binding.as_option(), Some(&binding(1)));

    let repeated = service.protect(&caller, binding(1)).await.expect("repeat protection");
    assert_eq!(repeated, protection);

    let different = service.protect(&caller, binding(2)).await;
    assert!(matches!(different, Err(StageError::Refused(_))));
}

#[tokio::test]
async fn a_protected_stage_cannot_be_discarded() {
    let service = fresh_service();
    let caller = caller(&tenant());
    service.stage_token_bundle(stage_command()).await.expect("stage");
    let protection = service.protect(&caller, binding(1)).await.expect("protect");

    let discard = service
        .discard(
            &caller,
            &attempt_ref(),
            &SecretVersionRef {
                secret: MessageField::some(staged_ref()),
                version: 1,
            },
            9,
            StageDiscardTerminalOutcome::Failed,
        )
        .await;
    assert!(matches!(discard, Err(StageError::Refused(_))));

    let close = service
        .close(
            &caller,
            &attempt_ref(),
            &SecretVersionRef {
                secret: MessageField::some(staged_ref()),
                version: 1,
            },
            CloseEvidence::Promotion(protection),
        )
        .await;
    assert!(matches!(close, Err(StageError::Refused(_))));
}

#[tokio::test]
async fn an_unprotected_terminal_stage_discards_and_retries_exactly() {
    let mut facts = fresh_facts();
    facts.claim = StageClaimState::Missing;
    facts.terminal = Some(StageTerminalAttempt {
        revision: 7,
        outcome: StageDiscardTerminalOutcome::Failed,
    });
    let service = service(
        FakeAuthority {
            facts,
            activation: None,
        },
        FakeMaterial::default(),
    );
    let caller = caller(&tenant());
    service.stage_token_bundle(stage_command()).await.expect("stage");

    let staged_ref = SecretVersionRef {
        secret: MessageField::some(staged_ref()),
        version: 1,
    };
    let closed = service
        .discard(
            &caller,
            &attempt_ref(),
            &staged_ref,
            7,
            StageDiscardTerminalOutcome::Failed,
        )
        .await
        .expect("discard");
    assert_eq!(closed.stage_stream_revision, 2);

    let repeated = service
        .discard(
            &caller,
            &attempt_ref(),
            &staged_ref,
            7,
            StageDiscardTerminalOutcome::Failed,
        )
        .await
        .expect("repeat discard");
    assert_eq!(repeated, closed);

    let protect = service.protect(&caller, binding(1)).await;
    assert!(matches!(protect, Err(StageError::Refused(_))));
}

#[tokio::test]
async fn fresh_promotion_uses_custody_issued_target_and_closes_the_stage() {
    let protection_binding = binding(1);
    let mut authority = FakeAuthority {
        facts: fresh_facts(),
        activation: None,
    };
    let service = service(authority.clone(), FakeMaterial::default());
    let caller = caller(&tenant());
    service.stage_token_bundle(stage_command()).await.expect("stage");
    let protection = service
        .protect(&caller, protection_binding.clone())
        .await
        .expect("protect");
    authority.facts.claim = StageClaimState::Bound;
    authority.activation = Some(CommittedActivation {
        connection_id: connection_id(),
        attempt_id: attempt_id(),
        authorization_generation: 1,
        protection: protection.clone(),
        live_secret_ref: live_ref(),
    });
    let service = StageCustodyService::new(service.store().clone(), authority.clone(), FakeMaterial::default());

    let ack = service.promote(&caller, protection.clone()).await.expect("promote");
    assert_eq!(ack.live_bundle_ref.secret.as_option(), Some(&live_ref()));
    assert_eq!(ack.live_bundle_generation, 1);
    assert_eq!(ack.live_stream_revision, 1);

    let repeated = service.promote(&caller, protection).await.expect("repeat promote");
    assert_eq!(repeated, ack);

    let snapshot = service
        .store()
        .load_by_secret_ref(&staged_ref())
        .await
        .expect("stage snapshot");
    let staged = snapshot.present().expect("present");
    assert_eq!(staged.lifecycle, StagedLifecycle::Destroyed);
    assert_eq!(staged.promoted_to.as_ref(), Some(&live_ref()));
    assert!(staged.cleanup_debt.is_empty());
}

#[tokio::test]
async fn exact_promotion_retry_survives_terminal_attempt_cleanup() {
    let protection_binding = binding(1);
    let mut authority = FakeAuthority {
        facts: fresh_facts(),
        activation: None,
    };
    let service = service(authority.clone(), FakeMaterial::default());
    let caller = caller(&tenant());
    service.stage_token_bundle(stage_command()).await.expect("stage");
    let protection = service.protect(&caller, protection_binding).await.expect("protect");
    authority.facts.claim = StageClaimState::Bound;
    authority.activation = Some(CommittedActivation {
        connection_id: connection_id(),
        attempt_id: attempt_id(),
        authorization_generation: 1,
        protection: protection.clone(),
        live_secret_ref: live_ref(),
    });
    let service = StageCustodyService::new(service.store().clone(), authority.clone(), FakeMaterial::default());
    let ack = service.promote(&caller, protection.clone()).await.expect("promote");

    authority.facts.claim = StageClaimState::Missing;
    authority.facts.terminal = Some(StageTerminalAttempt {
        revision: 9,
        outcome: StageDiscardTerminalOutcome::Failed,
    });
    authority.activation = None;
    let service = StageCustodyService::new(service.store().clone(), authority.clone(), FakeMaterial::default());

    let repeated = service.promote(&caller, protection).await.expect("exact retry");
    assert_eq!(repeated, ack);
}

#[tokio::test]
async fn reconnect_promotion_advances_the_existing_live_generation() {
    let existing_live = SecretRef { id: "c".repeat(43) };
    let mut facts = fresh_facts();
    facts.target = StageTarget::Reconnect {
        connection_id: connection_id(),
        live_secret_ref: existing_live.clone(),
        authorization_generation: 2,
    };
    facts.claim = StageClaimState::Bound;
    let mut authority = FakeAuthority {
        facts,
        activation: None,
    };
    let service = service(authority.clone(), FakeMaterial::default());
    let caller = caller(&tenant());
    service.stage_token_bundle(stage_command()).await.expect("stage");
    let protection = service.protect(&caller, binding(2)).await.expect("protect");
    authority.activation = Some(CommittedActivation {
        connection_id: connection_id(),
        attempt_id: attempt_id(),
        authorization_generation: 2,
        protection: protection.clone(),
        live_secret_ref: existing_live.clone(),
    });
    let service = StageCustodyService::new(service.store().clone(), authority.clone(), FakeMaterial::default());

    let seed_attempt_id = AuthorizationAttemptId {
        value: "seed-attempt".to_owned(),
    };
    let seed_stage = staged_secret_ref_for_attempt(&seed_attempt_id);
    let seed_attempt = AuthorizationAttemptRef {
        attempt_id: MessageField::some(seed_attempt_id),
        resource_parent: MessageField::some(project()),
    };
    let seed = PromoteTokenBundle {
        secret_ref: MessageField::some(existing_live.clone()),
        connection_id: MessageField::some(connection_id()),
        attempt_ref: MessageField::some(seed_attempt.clone()),
        staged_secret_ref: MessageField::some(seed_stage.clone()),
        bundle_generation: 1,
        bundle: MessageField::some(bundle(&existing_live, 1)),
        resource_parent: MessageField::some(parent()),
        promotion_protection: MessageField::some(StagePromotionProtection {
            binding: MessageField::some(StagePromotionBinding {
                attempt_ref: MessageField::some(seed_attempt),
                staged_bundle_ref: MessageField::some(SecretVersionRef {
                    secret: MessageField::some(seed_stage),
                    version: 1,
                }),
                connection_id: MessageField::some(connection_id()),
                authorization_generation: 1,
            }),
            stage_stream_revision: 1,
        }),
    };
    service
        .store()
        .append_live_promotion(
            seed,
            None,
            super::store::command_id(super::store::PROMOTE_COMMAND_NAMESPACE, &[b"seed"]).expect("command id"),
        )
        .await
        .expect("seed live");

    let ack = service.promote(&caller, protection).await.expect("reconnect promote");
    assert_eq!(ack.live_bundle_ref.secret.as_option(), Some(&existing_live));
    assert_eq!(ack.live_bundle_ref.version, 2);
    assert_eq!(ack.live_bundle_generation, 2);
    assert_eq!(ack.live_stream_revision, 2);
}

#[tokio::test]
async fn close_requires_the_exact_terminal_observation() {
    let mut facts = fresh_facts();
    facts.claim = StageClaimState::Missing;
    facts.terminal = Some(StageTerminalAttempt {
        revision: 7,
        outcome: StageDiscardTerminalOutcome::Expired,
    });
    let service = service(
        FakeAuthority {
            facts,
            activation: None,
        },
        FakeMaterial::default(),
    );
    let caller = caller(&tenant());
    service.stage_token_bundle(stage_command()).await.expect("stage");
    let staged_ref = SecretVersionRef {
        secret: MessageField::some(staged_ref()),
        version: 1,
    };

    let wrong_revision = service
        .discard(
            &caller,
            &attempt_ref(),
            &staged_ref,
            6,
            StageDiscardTerminalOutcome::Expired,
        )
        .await;
    assert!(matches!(wrong_revision, Err(StageError::Refused(_))));

    let wrong_outcome = service
        .discard(
            &caller,
            &attempt_ref(),
            &staged_ref,
            7,
            StageDiscardTerminalOutcome::Failed,
        )
        .await;
    assert!(matches!(wrong_outcome, Err(StageError::Refused(_))));
}

#[tokio::test]
async fn failed_material_destroy_records_cleanup_debt() {
    let protection_binding = binding(1);
    let mut authority = FakeAuthority {
        facts: fresh_facts(),
        activation: None,
    };
    let service = service(
        authority.clone(),
        FakeMaterial {
            fail_promote: false,
            fail_destroy: true,
        },
    );
    let caller = caller(&tenant());
    service.stage_token_bundle(stage_command()).await.expect("stage");
    let protection = service.protect(&caller, protection_binding).await.expect("protect");
    authority.facts.claim = StageClaimState::Bound;
    authority.activation = Some(CommittedActivation {
        connection_id: connection_id(),
        attempt_id: attempt_id(),
        authorization_generation: 1,
        protection: protection.clone(),
        live_secret_ref: live_ref(),
    });
    let service = StageCustodyService::new(
        service.store().clone(),
        authority.clone(),
        FakeMaterial {
            fail_promote: false,
            fail_destroy: true,
        },
    );
    let ack = service.promote(&caller, protection.clone()).await.expect("promote");

    let snapshot = service
        .store()
        .load_by_secret_ref(&staged_ref())
        .await
        .expect("stage snapshot");
    let staged = snapshot.present().expect("present");
    assert_eq!(staged.lifecycle, StagedLifecycle::Retired);
    assert!(trogon_decider_testing::terminal_outcome(&snapshot.state).is_none());
    assert!(
        staged
            .cleanup_debt
            .contains(&CleanupObligationKind::MaterialUndestroyed)
    );

    let service = StageCustodyService::new(service.store().clone(), authority, FakeMaterial::default());
    let repeated = service
        .promote(&caller, protection)
        .await
        .expect("retry promotion cleanup");
    assert_eq!(repeated, ack);
    let snapshot = service
        .store()
        .load_by_secret_ref(&staged_ref())
        .await
        .expect("stage snapshot");
    assert_eq!(
        trogon_decider_testing::terminal_outcome(&snapshot.state),
        Some(StagedCredentialOutcome::Destroyed)
    );
    let staged = snapshot.present().expect("promoted stage");
    assert_eq!(staged.lifecycle, StagedLifecycle::Destroyed);
    assert!(staged.cleanup_debt.is_empty());
}

#[tokio::test]
async fn wire_get_staged_returns_metadata_or_typed_failure() {
    let service = fresh_service();
    let caller = caller(&tenant());
    service.stage_token_bundle(stage_command()).await.expect("stage");
    let response = get_staged(
        &service,
        &caller,
        GetStagedTokenBundleRequest {
            attempt_ref: MessageField::some(attempt_ref()),
            staged_bundle_ref: MessageField::default(),
        },
    )
    .await;
    let Some(get_staged_token_bundle_response::Result::Stage(stage)) = response.result else {
        panic!("expected staged metadata");
    };
    assert_eq!(stage.live_secret_ref.as_option(), Some(&live_ref()));
    assert_eq!(stage.live_bundle_generation, 1);

    let failure = resolve_failure(&StageError::Denied);
    assert_eq!(failure.category.as_known(), Some(ResolveFailureCategory::Denied));
}

#[test]
fn staged_ref_derivation_is_stable_and_base64url() {
    let first = staged_secret_ref_for_attempt(&attempt_id());
    let second = staged_secret_ref_for_attempt(&attempt_id());
    assert_eq!(first, second);
    assert_eq!(first.id.len(), 43);
    assert!(
        first
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    );
    assert_ne!(first, live_secret_ref_for_connection(&project(), &connection_id()));
}

#[test]
fn staged_and_live_kinds_are_the_expected_contract_values() {
    assert_eq!(CredentialKind::OauthTokenSet as i32, 13);
    assert_eq!(CredentialPurpose::Staged as i32, 2);
    assert_eq!(CredentialLifecycle::Staged as i32, 1);
}
