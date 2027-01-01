use crate::broker::custody_admission::ScopedCustodyCredentialHistory;
use crate::provider_app_client_authentication::{AuthoritativeProviderAppCredentials, ProviderAppCredentialSource};
use buffa_types::google::protobuf::Timestamp;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use trogon_decider::Evolve as _;
use trogon_decider_runtime::EventDecode as _;
use trogon_decider_runtime::{Event, EventEncode, EventId, EventType};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ProviderAppId, ProviderAppParent, ProviderAppRef, provider_app_parent,
};
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialEstablished, CredentialMaterialRotated, CredentialSubject, credential_subject,
};

use buffa::MessageField;
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, CommandError, CommandExecution, DecisionError, ReadFrom,
    ReadStreamRequest, ReadStreamResponse, StreamAppend, StreamEvent, StreamPosition, StreamRead,
    StreamWritePrecondition,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuthorizationAttemptId, AuthorizationAttemptRef, CleanupObligationKind, ConnectionHealthReason,
    ConnectionId, CredentialOperationId, CredentialResourceParent, GrantedAuthority, ProjectResourceParent,
    ProviderScope, ScopeEvidence, StagePromotionBinding, StagePromotionProtection, access_expiry,
    credential_resource_parent,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::{
    CommitRefresh, CredentialInvalidated, CredentialKind, CredentialLifecycle, CredentialPurpose,
    CredentialRefreshCommitted, CredentialRefreshDispatched, CredentialRefreshOutcomeUnknown,
    CredentialRefreshRejected, CredentialRevoked, DispatchRefresh, InvalidateCredential, PromoteTokenBundle,
    RecordRefreshOutcomeUnknown, RedispatchEvidence, RefreshRedispatch, RefreshRejectionReason, RefreshTrigger,
    RejectRefresh, RevokeCredential, TokenBundle,
};

use crate::broker_material::{
    AuthorityWidened, RecoveryJournal, RefreshDispatch, RefreshJournal, RefreshRejectedRecord, RefreshRejection,
};

use super::*;

#[tokio::test]
async fn app_credentials_follow_their_project_or_platform_history() {
    let store = TestStore::default();
    let source = AuthoritativeProviderAppCredentials::new(ScopedCustodyCredentialHistory::new(store.clone()));
    let secret = secret_ref();
    let namespaces = [
        (parent(), provider_app_parent::Scope::Project(Box::new(project())), 3),
        (
            CredentialResourceParent {
                scope: Some(credential_resource_parent::Scope::Platform(Box::default())),
            },
            provider_app_parent::Scope::Platform(Box::default()),
            5,
        ),
    ];
    for (parent, scope, new_version) in namespaces {
        let app = ProviderAppRef {
            provider_app_id: MessageField::some(ProviderAppId {
                value: "app-1".to_owned(),
            }),
            resource_parent: MessageField::some(ProviderAppParent { scope: Some(scope) }),
        };
        let stream_id = credential_history_stream_id(&parent, &secret).expect("stream id");
        let version = |version| SecretVersionRef {
            secret: MessageField::some(secret.clone()),
            version,
        };
        let events = [
            CredentialHistoryEvent::from(CredentialEstablished {
                secret_ref: MessageField::some(secret.clone()),
                kind: CredentialKind::ClientSecret.into(),
                subject: MessageField::some(CredentialSubject {
                    subject: Some(credential_subject::Subject::ProviderApp(Box::new(app.clone()))),
                }),
                secret_version_ref: MessageField::some(version(1)),
                resource_parent: MessageField::some(parent.clone()),
            }),
            CredentialHistoryEvent::from(CredentialMaterialRotated {
                secret_ref: MessageField::some(secret.clone()),
                secret_version_ref: MessageField::some(version(new_version)),
                resource_parent: MessageField::some(parent.clone()),
            }),
        ]
        .map(|event| Event {
            id: EventId::new(uuid::Uuid::now_v7()),
            r#type: event.event_type().expect("event type").to_owned(),
            content: event.encode().expect("event content"),
            headers: Default::default(),
        });
        store
            .append_stream(AppendStreamRequest {
                stream_id: &stream_id,
                events: events.to_vec(),
                stream_write_precondition: StreamWritePrecondition::NoStream,
            })
            .await
            .expect("append app history");
        let credential = source
            .load(&app, &secret)
            .await
            .expect("valid history")
            .expect("app credential");
        assert_eq!(credential.current_version, version(new_version));
        assert_eq!(credential.resource_parent, parent);
        assert_eq!(credential.purpose, CredentialPurpose::Live);
        assert_eq!(credential.lifecycle, CredentialLifecycle::Active);

        let mut foreign_app = app.clone();
        foreign_app.provider_app_id = MessageField::some(ProviderAppId {
            value: "app-2".to_owned(),
        });
        assert!(
            source
                .load(&foreign_app, &secret)
                .await
                .expect("valid history")
                .is_none()
        );
        let revoke = RevokeCredentialCommand::new(
            &parent,
            RevokeCredential {
                secret_ref: MessageField::some(secret.clone()),
                resource_parent: MessageField::some(parent.clone()),
            },
        )
        .expect("valid command");
        CommandExecution::new(&store, &revoke)
            .execute()
            .await
            .expect("revoke app credential");
        let revoked = source
            .load(&app, &secret)
            .await
            .expect("valid history")
            .expect("app credential");
        assert_eq!(revoked.lifecycle, CredentialLifecycle::Revoked);
    }
}

#[derive(Clone, Default)]
struct TestStore {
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

fn secret_ref() -> SecretRef {
    SecretRef { id: "a".repeat(43) }
}

fn staged_ref() -> SecretRef {
    SecretRef { id: "b".repeat(43) }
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

fn attempt_ref() -> AuthorizationAttemptRef {
    AuthorizationAttemptRef {
        attempt_id: MessageField::some(AuthorizationAttemptId {
            value: "attempt-1".to_owned(),
        }),
        resource_parent: MessageField::some(project()),
    }
}

fn operation_id(value: &str) -> CredentialOperationId {
    CredentialOperationId {
        value: value.to_owned(),
    }
}

fn bundle(secret_ref: &SecretRef, version: u64, scopes: &[&str]) -> TokenBundle {
    TokenBundle {
        secret_version_ref: MessageField::some(SecretVersionRef {
            secret: MessageField::some(secret_ref.clone()),
            version,
        }),
        refresh_token_expires_at: MessageField::default(),
        granted_authority: MessageField::some(GrantedAuthority {
            scopes: scopes
                .iter()
                .map(|scope| ProviderScope {
                    value: (*scope).to_owned(),
                })
                .collect(),
            resource_refs: Vec::new(),
            evidence: ScopeEvidence::ProviderReported.into(),
        }),
        access_expiry: MessageField::some(AccessExpiry {
            evidence: Some(access_expiry::Evidence::Unknown(Box::default())),
        }),
    }
}

fn protection() -> StagePromotionProtection {
    StagePromotionProtection {
        binding: MessageField::some(StagePromotionBinding {
            attempt_ref: MessageField::some(attempt_ref()),
            staged_bundle_ref: MessageField::some(SecretVersionRef {
                secret: MessageField::some(staged_ref()),
                version: 1,
            }),
            connection_id: MessageField::some(connection_id()),
            authorization_generation: 1,
        }),
        stage_stream_revision: 1,
    }
}

fn promote_command() -> PromoteTokenBundle {
    PromoteTokenBundle {
        secret_ref: MessageField::some(secret_ref()),
        connection_id: MessageField::some(connection_id()),
        attempt_ref: MessageField::some(attempt_ref()),
        staged_secret_ref: MessageField::some(staged_ref()),
        bundle_generation: 1,
        bundle: MessageField::some(bundle(&secret_ref(), 1, &["read", "write"])),
        resource_parent: MessageField::some(parent()),
        promotion_protection: MessageField::some(protection()),
    }
}

fn history_store() -> CredentialHistoryStore<TestStore> {
    CredentialHistoryStore::new(TestStore::default(), parent())
}

fn stream_id() -> String {
    credential_history_stream_id(&parent(), &secret_ref()).expect("stream id")
}

async fn promote(store: &CredentialHistoryStore<TestStore>) {
    let command = PromoteTokenSet::new(&parent(), promote_command()).expect("valid command");
    CommandExecution::new(store.inner(), &command)
        .execute()
        .await
        .expect("append promotion");
}

fn dispatch_command(operation: &str, fence: u64) -> DispatchRefreshCommand {
    DispatchRefreshCommand::new(&parent(), dispatch_input(operation, fence)).expect("valid dispatch")
}

fn dispatch_input(operation: &str, fence: u64) -> DispatchRefresh {
    DispatchRefresh {
        secret_ref: MessageField::some(secret_ref()),
        operation_id: MessageField::some(operation_id(operation)),
        expected_bundle_generation: 1,
        fence,
        trigger: RefreshTrigger::Proactive.into(),
        redispatch: MessageField::default(),
        resource_parent: MessageField::some(parent()),
        sender_expires_at: MessageField::some(sender_expiry_timestamp()),
    }
}

fn sender_expiry() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(4_000_000_000)
}

fn sender_expiry_timestamp() -> Timestamp {
    Timestamp {
        seconds: 4_000_000_000,
        ..Default::default()
    }
}

async fn dispatch(store: &CredentialHistoryStore<TestStore>, operation: &str, fence: u64) {
    CommandExecution::new(store.inner(), &dispatch_command(operation, fence))
        .execute()
        .await
        .expect("append dispatch");
}

#[tokio::test]
async fn promotes_a_live_token_set_and_dispatches_one_refresh() {
    let store = history_store();
    promote(&store).await;
    dispatch(&store, "refresh-1", 2).await;

    let snapshot = store.load(&secret_ref()).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.kind.as_known(), Some(CredentialKind::OauthTokenSet));
    assert_eq!(credential.purpose.as_known(), Some(CredentialPurpose::Live));
    assert_eq!(credential.lifecycle.as_known(), Some(CredentialLifecycle::Active));
    assert_eq!(credential.bundle_generation, Some(1));
    assert_eq!(credential.last_fence, Some(2));
    let unsettled = credential.unsettled_refresh.as_option().expect("unsettled");
    assert_eq!(unsettled.operation_id.as_option(), Some(&operation_id("refresh-1")));
    assert!(!unsettled.outcome_unknown);
}

#[tokio::test]
async fn recording_an_unknown_refresh_reuses_the_credential_and_operation() {
    let store = history_store();
    promote(&store).await;
    dispatch(&store, "refresh-1", 2).await;
    let state = store.load(&secret_ref()).await.expect("load").state;
    let credential = state.present().expect("credential");
    let original = std::ptr::from_ref(credential);
    let operation = credential.unsettled_refresh.operation_id.value.as_ptr();
    let event = CredentialHistoryEvent::from(CredentialRefreshOutcomeUnknown {
        secret_ref: MessageField::some(secret_ref()),
        operation_id: MessageField::some(operation_id("refresh-1")),
        expected_bundle_generation: 1,
        fence: 2,
        resource_parent: MessageField::some(parent()),
    });
    let state = state.evolve(&event).expect("record unknown outcome");
    let credential = state.present().expect("credential");
    assert!(credential.unsettled_refresh.outcome_unknown);
    assert_eq!(std::ptr::from_ref(credential), original);
    assert_eq!(credential.unsettled_refresh.operation_id.value.as_ptr(), operation);
}

#[tokio::test]
async fn refuses_a_second_dispatch_and_a_non_monotonic_fence() {
    let store = history_store();
    promote(&store).await;
    dispatch(&store, "refresh-1", 2).await;

    let error = CommandExecution::new(store.inner(), &dispatch_command("refresh-2", 3))
        .execute()
        .await
        .expect_err("second dispatch must be refused");
    assert!(matches!(
        error,
        CommandError::Decision(DecisionError::Rejected(CredentialHistoryCommandError::RefreshPending))
    ));

    let error = CommandExecution::new(store.inner(), &dispatch_command("refresh-2", 2))
        .execute()
        .await
        .expect_err("stale fence must be refused");
    assert!(matches!(
        error,
        CommandError::Decision(DecisionError::Rejected(CredentialHistoryCommandError::StaleFence))
    ));
}

#[tokio::test]
async fn journal_preserves_the_dispatch_deciders_rejection() {
    let store = history_store();
    promote(&store).await;
    dispatch(&store, "refresh-1", 2).await;
    let error = store
        .append_dispatched(RefreshDispatch {
            secret_ref: secret_ref(),
            operation_id: operation_id("refresh-2"),
            expected_bundle_generation: 1,
            fence: 2,
            trigger: RefreshTrigger::Proactive,
            sender_expires_at: sender_expiry(),
        })
        .await
        .expect_err("the fence already belongs to another operation");
    assert!(matches!(
        error,
        CredentialJournalError::Command(CredentialHistoryCommandError::StaleFence)
    ));
}

#[tokio::test]
async fn outcome_unknown_holds_the_family_until_a_matching_commit() {
    let store = history_store();
    promote(&store).await;
    dispatch(&store, "refresh-1", 2).await;

    let unknown = RecordRefreshOutcomeUnknownCommand::new(
        &parent(),
        RecordRefreshOutcomeUnknown {
            secret_ref: MessageField::some(secret_ref()),
            operation_id: MessageField::some(operation_id("refresh-1")),
            expected_bundle_generation: 1,
            fence: 2,
            sender_expiry_observed_at: MessageField::default(),
            resource_parent: MessageField::some(parent()),
        },
    )
    .expect("valid command");
    CommandExecution::new(store.inner(), &unknown)
        .execute()
        .await
        .expect("append outcome unknown");

    let snapshot = store.load(&secret_ref()).await.expect("load");
    let unsettled = snapshot
        .present()
        .and_then(|credential| credential.unsettled_refresh.as_option())
        .expect("unsettled");
    assert!(unsettled.outcome_unknown);

    let commit = CommitRefresh {
        secret_ref: MessageField::some(secret_ref()),
        operation_id: MessageField::some(operation_id("refresh-1")),
        bundle_generation: 2,
        bundle: MessageField::some(bundle(&secret_ref(), 2, &["read"])),
        resource_parent: MessageField::some(parent()),
        recovery_settlement: true,
    };
    let mut ordinary = commit.clone();
    ordinary.recovery_settlement = false;
    let ordinary = CommitRefreshCommand::new(&parent(), ordinary).expect("ordinary commit");
    assert!(matches!(
        CommandExecution::new(store.inner(), &ordinary).execute().await,
        Err(CommandError::Decision(DecisionError::Rejected(
            CredentialHistoryCommandError::RefreshPending
        )))
    ));
    for version in [1, 3] {
        let mut non_successor = commit.clone();
        non_successor.bundle = MessageField::some(bundle(&secret_ref(), version, &["read"]));
        let non_successor = CommitRefreshCommand::new(&parent(), non_successor).expect("valid bundle");
        assert!(
            matches!(
                CommandExecution::new(store.inner(), &non_successor).execute().await,
                Err(CommandError::Decision(DecisionError::Rejected(
                    CredentialHistoryCommandError::VersionMismatch
                )))
            ),
            "refresh settlement must require the exact successor store version"
        );
    }
    let commit = CommitRefreshCommand::new(&parent(), commit).expect("valid commit");
    CommandExecution::new(store.inner(), &commit)
        .execute()
        .await
        .expect("append commit");

    let snapshot = store.load(&secret_ref()).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.bundle_generation, Some(2));
    assert!(credential.unsettled_refresh.is_unset());
    assert_eq!(
        credential.current_version.as_option(),
        Some(&SecretVersionRef {
            secret: MessageField::some(secret_ref()),
            version: 2,
        })
    );
    assert!(matches!(
        store
            .append_dispatched(RefreshDispatch {
                secret_ref: secret_ref(),
                operation_id: operation_id("refresh-1"),
                expected_bundle_generation: 2,
                fence: 3,
                trigger: RefreshTrigger::Proactive,
                sender_expires_at: sender_expiry(),
            })
            .await,
        Err(CredentialJournalError::DispatchAlreadyRecorded)
    ));
}

#[tokio::test]
async fn recovery_unknown_requires_the_exact_generation_after_sender_expiry() {
    let store = history_store();
    promote(&store).await;
    dispatch(&store, "refresh-1", 2).await;

    let command = |observed_at, expected_bundle_generation, fence| {
        RecordRefreshOutcomeUnknownCommand::new(
            &parent(),
            RecordRefreshOutcomeUnknown {
                secret_ref: MessageField::some(secret_ref()),
                operation_id: MessageField::some(operation_id("refresh-1")),
                expected_bundle_generation,
                fence,
                sender_expiry_observed_at: MessageField::some(observed_at),
                resource_parent: MessageField::some(parent()),
            },
        )
        .expect("valid command")
    };
    let before_expiry = Timestamp {
        seconds: 3_999_999_999,
        ..Default::default()
    };
    assert!(matches!(
        CommandExecution::new(store.inner(), &command(before_expiry, 1, 2))
            .execute()
            .await,
        Err(CommandError::Decision(DecisionError::Rejected(
            CredentialHistoryCommandError::SenderActive
        )))
    ));
    assert!(matches!(
        CommandExecution::new(store.inner(), &command(sender_expiry_timestamp(), 1, 3))
            .execute()
            .await,
        Err(CommandError::Decision(DecisionError::Rejected(
            CredentialHistoryCommandError::OperationMismatch
        )))
    ));

    CommandExecution::new(store.inner(), &command(sender_expiry_timestamp(), 1, 2))
        .execute()
        .await
        .expect("exact expired sender outcome");
    let snapshot = store.load(&secret_ref()).await.expect("load");
    assert!(
        snapshot
            .present()
            .and_then(|credential| credential.unsettled_refresh.as_option())
            .is_some_and(|unsettled| unsettled.outcome_unknown)
    );
}

#[tokio::test]
async fn invalid_grant_rejection_atomically_invalidates() {
    let store = history_store();
    promote(&store).await;
    dispatch(&store, "refresh-1", 2).await;

    let command = RejectRefreshCommand::new(
        &parent(),
        RejectRefresh {
            secret_ref: MessageField::some(secret_ref()),
            operation_id: MessageField::some(operation_id("refresh-1")),
            reason: RefreshRejectionReason::InvalidGrant.into(),
            provider_error: None,
            retry_after: MessageField::default(),
            resource_parent: MessageField::some(parent()),
        },
    )
    .expect("valid command");
    CommandExecution::new(store.inner(), &command)
        .execute()
        .await
        .expect("append rejection");

    let snapshot = store.load(&secret_ref()).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.lifecycle.as_known(), Some(CredentialLifecycle::Unusable));
    assert_eq!(
        credential
            .invalidation_reason
            .as_ref()
            .and_then(|reason| reason.as_known()),
        Some(ConnectionHealthReason::InvalidGrant)
    );
    assert!(credential.unsettled_refresh.is_unset());
    let events = store
        .inner()
        .read_stream(ReadStreamRequest {
            stream_id: &stream_id(),
            from: ReadFrom::Beginning,
        })
        .await
        .expect("read")
        .events;
    assert_eq!(events.len(), 4, "promotion, dispatch, rejection, invalidation");
}

#[tokio::test]
async fn authority_widened_records_cleanup_debt_in_the_same_append() {
    let store = history_store();
    promote(&store).await;
    dispatch(&store, "refresh-1", 2).await;

    let command = InvalidateCredentialCommand::new(
        &parent(),
        InvalidateCredential {
            secret_ref: MessageField::some(secret_ref()),
            reason: ConnectionHealthReason::AuthorityWidened.into(),
            resource_parent: MessageField::some(parent()),
        },
    )
    .expect("valid command");
    CommandExecution::new(store.inner(), &command)
        .execute()
        .await
        .expect("append invalidation");

    let snapshot = store.load(&secret_ref()).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.lifecycle.as_known(), Some(CredentialLifecycle::Unusable));
    assert_eq!(
        credential.open_cleanup_debt,
        vec![buffa::EnumValue::from(CleanupObligationKind::ProviderRevokeResidual)]
    );
    let events = store
        .inner()
        .read_stream(ReadStreamRequest {
            stream_id: &stream_id(),
            from: ReadFrom::Beginning,
        })
        .await
        .expect("read")
        .events;
    assert_eq!(events.len(), 4, "promotion, dispatch, invalidation, cleanup debt");
}

#[tokio::test]
async fn revoke_clears_an_unsettled_refresh() {
    let store = history_store();
    promote(&store).await;
    dispatch(&store, "refresh-1", 2).await;

    let command = RevokeCredentialCommand::new(
        &parent(),
        RevokeCredential {
            secret_ref: MessageField::some(secret_ref()),
            resource_parent: MessageField::some(parent()),
        },
    )
    .expect("valid command");
    CommandExecution::new(store.inner(), &command)
        .execute()
        .await
        .expect("append revoke");

    let snapshot = store.load(&secret_ref()).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.lifecycle.as_known(), Some(CredentialLifecycle::Revoked));
    assert!(credential.unsettled_refresh.is_unset());
}

#[test]
fn rejects_a_command_from_another_resource_parent() {
    let mut command = dispatch_input("refresh-1", 2);
    command.resource_parent = MessageField::some(CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Platform(Box::default())),
    });
    assert!(matches!(
        DispatchRefreshCommand::new(&parent(), command),
        Err(CredentialHistoryCommandError::ScopeMismatch)
    ));
}

#[test]
fn dispatch_requires_a_specified_trigger_and_recovery_evidence_at_construction() {
    let mut command = dispatch_input("refresh-1", 2);
    command.trigger = RefreshTrigger::Unspecified.into();
    assert!(matches!(
        DispatchRefreshCommand::new(&parent(), command),
        Err(CredentialHistoryCommandError::Invalid(_))
    ));
    let mut recovery = dispatch_input("refresh-2", 3);
    recovery.trigger = RefreshTrigger::Recovery.into();
    assert!(matches!(
        DispatchRefreshCommand::new(&parent(), recovery),
        Err(CredentialHistoryCommandError::Invalid(_))
    ));
}

#[tokio::test]
async fn reconnect_promotes_the_next_generation_over_an_unusable_token_set() {
    let store = history_store();
    promote(&store).await;
    dispatch(&store, "refresh-1", 2).await;

    let invalidate = InvalidateCredentialCommand::new(
        &parent(),
        InvalidateCredential {
            secret_ref: MessageField::some(secret_ref()),
            reason: ConnectionHealthReason::RefreshOutcomeLost.into(),
            resource_parent: MessageField::some(parent()),
        },
    )
    .expect("valid command");
    CommandExecution::new(store.inner(), &invalidate)
        .execute()
        .await
        .expect("invalidate");

    let mut reconnect = promote_command();
    reconnect.bundle_generation = 2;
    reconnect.bundle = MessageField::some(bundle(&secret_ref(), 2, &["read"]));
    let reconnect = ReconnectTokenSet::new(&parent(), reconnect).expect("valid command");
    CommandExecution::new(store.inner(), &reconnect)
        .execute()
        .await
        .expect("reconnect");

    let snapshot = store.load(&secret_ref()).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.lifecycle.as_known(), Some(CredentialLifecycle::Active));
    assert_eq!(credential.bundle_generation, Some(2));
    assert!(credential.invalidation_reason.is_none());
    assert!(credential.unsettled_refresh.is_unset());
    assert_eq!(
        credential.current_version.as_option(),
        Some(&SecretVersionRef {
            secret: MessageField::some(secret_ref()),
            version: 2,
        })
    );
}

#[tokio::test]
async fn replays_an_outcome_unknown_commit_written_before_sender_expiry() {
    let history = history_store();
    promote(&history).await;
    let events = [
        (
            CredentialHistoryEvent::from(CredentialRefreshDispatched {
                secret_ref: MessageField::some(secret_ref()),
                operation_id: MessageField::some(operation_id("refresh-1")),
                expected_bundle_generation: 1,
                fence: 2,
                trigger: RefreshTrigger::Proactive.into(),
                resource_parent: MessageField::some(parent()),
                ..Default::default()
            }),
            &[][..],
        ),
        (
            CredentialHistoryEvent::from(CredentialRefreshOutcomeUnknown {
                secret_ref: MessageField::some(secret_ref()),
                operation_id: MessageField::some(operation_id("refresh-1")),
                resource_parent: MessageField::some(parent()),
                ..Default::default()
            }),
            &[0x20, 0x00, 0x28, 0x00][..],
        ),
        (
            CredentialHistoryEvent::from(CredentialRefreshCommitted {
                secret_ref: MessageField::some(secret_ref()),
                operation_id: MessageField::some(operation_id("refresh-1")),
                bundle_generation: 2,
                bundle: MessageField::some(bundle(&secret_ref(), 2, &["read"])),
                resource_parent: MessageField::some(parent()),
                ..Default::default()
            }),
            &[0x30, 0x00][..],
        ),
    ]
    .map(|(event, added_fields)| {
        let payload = event.encode().expect("encode event");
        Event {
            id: EventId::new(uuid::Uuid::now_v7()),
            r#type: event.event_type().expect("event type").to_owned(),
            // Older writers omitted the newly added fields from their wire payload.
            content: payload.strip_suffix(added_fields).expect("added fields").to_vec(),
            headers: Default::default(),
        }
    });
    history
        .inner()
        .append_stream(AppendStreamRequest {
            stream_id: &stream_id(),
            events: events.to_vec(),
            stream_write_precondition: StreamWritePrecondition::StreamExists,
        })
        .await
        .expect("append legacy history");

    let snapshot = history.load(&secret_ref()).await.expect("replay legacy history");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.bundle_generation, Some(2));
    assert!(credential.unsettled_refresh.is_unset());
}

#[tokio::test]
async fn recovery_dispatch_supersedes_an_unknown_outcome_on_provider_evidence() {
    let store = history_store();
    promote(&store).await;
    dispatch(&store, "refresh-1", 2).await;

    let unknown = RecordRefreshOutcomeUnknownCommand::new(
        &parent(),
        RecordRefreshOutcomeUnknown {
            secret_ref: MessageField::some(secret_ref()),
            operation_id: MessageField::some(operation_id("refresh-1")),
            expected_bundle_generation: 1,
            fence: 2,
            sender_expiry_observed_at: MessageField::default(),
            resource_parent: MessageField::some(parent()),
        },
    )
    .expect("valid command");
    CommandExecution::new(store.inner(), &unknown)
        .execute()
        .await
        .expect("outcome unknown");

    let mut recovery = dispatch_input("refresh-2", 3);
    recovery.trigger = RefreshTrigger::Recovery.into();
    recovery.redispatch = MessageField::some(RefreshRedispatch {
        superseded_operation_id: MessageField::some(operation_id("refresh-1")),
        evidence: RedispatchEvidence::StableRefreshTokens.into(),
    });
    let mut replay = recovery.clone();
    replay.operation_id = MessageField::some(operation_id("refresh-1"));
    assert!(
        matches!(
            DispatchRefreshCommand::new(&parent(), replay),
            Err(CredentialHistoryCommandError::AlreadyApplied)
        ),
        "evidence-backed supersession must use a distinct operation id"
    );
    let recovery = DispatchRefreshCommand::new(&parent(), recovery).expect("valid recovery");
    CommandExecution::new(store.inner(), &recovery)
        .execute()
        .await
        .expect("recovery dispatch");

    let snapshot = store.load(&secret_ref()).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.last_fence, Some(3));
    let unsettled = credential.unsettled_refresh.as_option().expect("unsettled");
    assert_eq!(unsettled.operation_id.as_option(), Some(&operation_id("refresh-2")));
    assert!(!unsettled.outcome_unknown);
}

#[test]
fn codec_round_trips_the_emitted_events() {
    let events = [
        CredentialHistoryEvent::from(CredentialRefreshRejected {
            secret_ref: MessageField::some(secret_ref()),
            operation_id: MessageField::some(operation_id("refresh-1")),
            reason: RefreshRejectionReason::InvalidGrant.into(),
            provider_error: None,
            retry_after: MessageField::default(),
            resource_parent: MessageField::some(parent()),
        }),
        CredentialHistoryEvent::from(CredentialRefreshCommitted {
            secret_ref: MessageField::some(secret_ref()),
            operation_id: MessageField::some(operation_id("refresh-1")),
            bundle_generation: 2,
            bundle: MessageField::some(bundle(&secret_ref(), 2, &["read"])),
            resource_parent: MessageField::some(parent()),
            recovery_settlement: false,
        }),
        CredentialHistoryEvent::from(CredentialRefreshOutcomeUnknown {
            secret_ref: MessageField::some(secret_ref()),
            operation_id: MessageField::some(operation_id("refresh-1")),
            expected_bundle_generation: 1,
            fence: 2,
            resource_parent: MessageField::some(parent()),
        }),
        CredentialHistoryEvent::from(CredentialInvalidated {
            secret_ref: MessageField::some(secret_ref()),
            reason: ConnectionHealthReason::AuthorityWidened.into(),
            resource_parent: MessageField::some(parent()),
        }),
        CredentialHistoryEvent::from(CredentialRevoked {
            secret_ref: MessageField::some(secret_ref()),
            resource_parent: MessageField::some(parent()),
        }),
    ];
    for event in events {
        let event_type = event.event_type().expect("type");
        let payload = event.encode().expect("encode");
        let decoded = CredentialHistoryEvent::decode(trogon_decider_runtime::EventData::new(event_type, &payload))
            .expect("decode");
        let Some(decoded) = decoded else {
            panic!("event was skipped");
        };
        assert_eq!(decoded, event);
    }
}

#[tokio::test]
async fn journal_appends_write_ahead_and_settlement_to_protected_jetstream() {
    let server = JetStreamTestServer::start().await;
    let store = CredentialHistoryStore::open(server.jetstream().await, CredentialHistoryStoreConfig::new(parent()))
        .await
        .expect("open history store");
    let stream_id = credential_history_stream_id(&parent(), &secret_ref()).expect("stream id");
    let promote = PromoteTokenSet::new(&parent(), promote_command()).expect("valid command");
    CommandExecution::new(store.inner(), &promote)
        .execute()
        .await
        .expect("append promotion");

    let admission = store.admit_refresh(&secret_ref()).await.expect("admit");
    assert_eq!(admission.bundle_generation, 1);
    assert_eq!(admission.last_fence, 0);

    let dispatch = RefreshDispatch {
        secret_ref: secret_ref(),
        operation_id: operation_id("refresh-1"),
        expected_bundle_generation: 1,
        fence: 1,
        trigger: RefreshTrigger::Proactive,
        sender_expires_at: sender_expiry(),
    };
    let (first, second) = tokio::join!(
        store.append_dispatched(dispatch.clone()),
        store.append_dispatched(dispatch.clone()),
    );
    let durable = match (first, second) {
        (Ok(durable), Err(_)) | (Err(_), Ok(durable)) => durable,
        (Ok(_), Ok(_)) => panic!("both concurrent callers received provider send authority"),
        (Err(first), Err(second)) => panic!("neither caller appended the dispatch: {first}, {second}"),
    };
    assert_eq!(durable.dispatch(), &dispatch);
    assert!(
        matches!(
            store.append_dispatched(dispatch.clone()).await,
            Err(CredentialJournalError::DispatchAlreadyRecorded)
        ),
        "an exact replay must not receive provider send authority"
    );

    assert!(matches!(
        store.admit_refresh(&secret_ref()).await,
        Err(CredentialHistoryStoreError::Command(
            CredentialHistoryCommandError::RefreshPending
        ))
    ));

    store
        .append_outcome_unknown(secret_ref(), operation_id("refresh-1"))
        .await
        .expect("append unknown");
    let snapshot = store.load(&secret_ref()).await.expect("load");
    assert!(
        snapshot
            .present()
            .and_then(|credential| credential.unsettled_refresh.as_option())
            .is_some_and(|unsettled| unsettled.outcome_unknown)
    );

    RecoveryJournal::commit_recovered(
        &store,
        secret_ref(),
        operation_id("refresh-1"),
        2,
        bundle(&secret_ref(), 2, &["read"]),
    )
    .await
    .expect("append recovered commit");
    let snapshot = store.load(&secret_ref()).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.bundle_generation, Some(2));
    assert!(credential.unsettled_refresh.is_unset());
    assert!(matches!(
        store
            .append_dispatched(RefreshDispatch {
                expected_bundle_generation: 2,
                fence: 2,
                ..dispatch
            })
            .await,
        Err(CredentialJournalError::DispatchAlreadyRecorded)
    ));

    let before = store
        .inner()
        .read_stream(ReadStreamRequest {
            stream_id: &stream_id,
            from: ReadFrom::Beginning,
        })
        .await
        .expect("read")
        .events
        .len();
    store
        .append_committed(
            secret_ref(),
            operation_id("refresh-1"),
            2,
            bundle(&secret_ref(), 2, &["read"]),
        )
        .await
        .expect("idempotent commit");
    for (operation, replacement) in [
        ("refresh-1", bundle(&secret_ref(), 2, &["other"])),
        ("different-operation", bundle(&secret_ref(), 2, &["read"])),
    ] {
        assert!(
            store
                .append_committed(secret_ref(), operation_id(operation), 2, replacement)
                .await
                .is_err(),
            "a commit replay must match both the recorded operation and replacement"
        );
    }
    let after = store
        .inner()
        .read_stream(ReadStreamRequest {
            stream_id: &stream_id,
            from: ReadFrom::Beginning,
        })
        .await
        .expect("read")
        .events
        .len();
    assert_eq!(before, after);
}

#[tokio::test]
async fn journal_appends_invalid_grant_and_authority_widened_atomically() {
    let server = JetStreamTestServer::start().await;
    let store = CredentialHistoryStore::open(server.jetstream().await, CredentialHistoryStoreConfig::new(parent()))
        .await
        .expect("open history store");
    CommandExecution::new(
        store.inner(),
        &PromoteTokenSet::new(&parent(), promote_command()).expect("valid command"),
    )
    .execute()
    .await
    .expect("append promotion");
    store
        .append_dispatched(RefreshDispatch {
            secret_ref: secret_ref(),
            operation_id: operation_id("refresh-1"),
            expected_bundle_generation: 1,
            fence: 1,
            trigger: RefreshTrigger::Proactive,
            sender_expires_at: sender_expiry(),
        })
        .await
        .expect("dispatch");

    store
        .append_rejected(RefreshRejectedRecord {
            secret_ref: secret_ref(),
            operation_id: operation_id("refresh-1"),
            rejection: RefreshRejection::InvalidGrant,
        })
        .await
        .expect("reject");
    let snapshot = store.load(&secret_ref()).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.lifecycle.as_known(), Some(CredentialLifecycle::Unusable));
    assert_eq!(
        credential
            .invalidation_reason
            .as_ref()
            .and_then(|reason| reason.as_known()),
        Some(ConnectionHealthReason::InvalidGrant)
    );

    store
        .append_dispatched(RefreshDispatch {
            secret_ref: secret_ref(),
            operation_id: operation_id("refresh-2"),
            expected_bundle_generation: 2,
            fence: 2,
            trigger: RefreshTrigger::Proactive,
            sender_expires_at: sender_expiry(),
        })
        .await
        .expect_err("unusable credential refuses dispatch");

    let other = SecretRef { id: "c".repeat(43) };
    let mut promote_other = promote_command();
    promote_other.secret_ref = MessageField::some(other.clone());
    promote_other.bundle = MessageField::some(bundle(&other, 1, &["read"]));
    CommandExecution::new(
        store.inner(),
        &PromoteTokenSet::new(&parent(), promote_other).expect("valid command"),
    )
    .execute()
    .await
    .expect("append other promotion");
    let widened = AuthorityWidened {
        secret_ref: other.clone(),
        operation_id: operation_id("refresh-other"),
        granted_authority: GrantedAuthority {
            scopes: vec![ProviderScope {
                value: "admin".to_owned(),
            }],
            evidence: ScopeEvidence::ProviderReported.into(),
            ..Default::default()
        },
    };
    assert!(store.append_authority_widened(widened.clone()).await.is_err());
    store
        .append_dispatched(RefreshDispatch {
            secret_ref: other.clone(),
            operation_id: operation_id("refresh-other"),
            expected_bundle_generation: 1,
            fence: 1,
            trigger: RefreshTrigger::Proactive,
            sender_expires_at: sender_expiry(),
        })
        .await
        .expect("dispatch other");
    assert!(
        store
            .append_authority_widened(AuthorityWidened {
                operation_id: operation_id("a-different-refresh"),
                ..widened.clone()
            })
            .await
            .is_err()
    );
    store
        .append_authority_widened(widened)
        .await
        .expect("authority widened");
    let snapshot = store.load(&other).await.expect("load");
    let credential = snapshot.present().expect("present");
    assert_eq!(credential.lifecycle.as_known(), Some(CredentialLifecycle::Unusable));
    assert!(
        credential
            .open_cleanup_debt
            .iter()
            .any(|kind| kind.as_known() == Some(CleanupObligationKind::ProviderRevokeResidual))
    );
}

#[test]
fn stream_ids_are_scoped_by_parent_and_secret_ref() {
    let platform = CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Platform(Box::default())),
    };
    let project_stream = credential_history_stream_id(&parent(), &secret_ref()).expect("project stream");
    let platform_stream = credential_history_stream_id(&platform, &secret_ref()).expect("platform stream");
    assert_ne!(project_stream, platform_stream);
    assert!(project_stream.ends_with(&secret_ref().id));
    assert!(platform_stream.starts_with("platform."));
}

#[test]
fn refresh_events_carry_no_secret_material() {
    let event = CredentialHistoryEvent::from(CredentialRefreshDispatched {
        secret_ref: MessageField::some(secret_ref()),
        operation_id: MessageField::some(operation_id("refresh-1")),
        expected_bundle_generation: 1,
        fence: 1,
        trigger: RefreshTrigger::Proactive.into(),
        redispatch: MessageField::default(),
        resource_parent: MessageField::some(parent()),
        sender_expires_at: MessageField::some(sender_expiry_timestamp()),
    });
    let encoded = format!("{event:?}");
    assert!(!encoded.contains("access"));
    assert!(!encoded.contains("refresh-token"));
}

#[test]
fn refresh_rejection_reasons_map_to_wire_values() {
    let rejected = CredentialRefreshRejected {
        secret_ref: MessageField::some(secret_ref()),
        operation_id: MessageField::some(operation_id("refresh-1")),
        reason: RefreshRejectionReason::ProviderRejected.into(),
        provider_error: Some(trogonai_secrets_credentials_proto::v1alpha1::TokenEndpointError::InvalidGrant.into()),
        retry_after: MessageField::default(),
        resource_parent: MessageField::some(parent()),
    };
    let committed = CredentialRefreshCommitted {
        secret_ref: MessageField::some(secret_ref()),
        operation_id: MessageField::some(operation_id("refresh-1")),
        bundle_generation: 2,
        bundle: MessageField::some(bundle(&secret_ref(), 2, &["read"])),
        resource_parent: MessageField::some(parent()),
        recovery_settlement: false,
    };
    let unknown = CredentialRefreshOutcomeUnknown {
        secret_ref: MessageField::some(secret_ref()),
        operation_id: MessageField::some(operation_id("refresh-1")),
        expected_bundle_generation: 1,
        fence: 2,
        resource_parent: MessageField::some(parent()),
    };
    let invalidated = CredentialInvalidated {
        secret_ref: MessageField::some(secret_ref()),
        reason: ConnectionHealthReason::AuthorityWidened.into(),
        resource_parent: MessageField::some(parent()),
    };
    let revoked = CredentialRevoked {
        secret_ref: MessageField::some(secret_ref()),
        resource_parent: MessageField::some(parent()),
    };
    for event in [
        CredentialHistoryEvent::from(rejected),
        CredentialHistoryEvent::from(committed),
        CredentialHistoryEvent::from(unknown),
        CredentialHistoryEvent::from(invalidated),
        CredentialHistoryEvent::from(revoked),
    ] {
        let encoded = trogon_decider_runtime::EventEncode::encode(&event).expect("encode");
        assert!(!encoded.is_empty());
    }
}

#[tokio::test]
async fn replay_rejects_an_invalid_sender_expiry_before_another_decision() {
    let store = history_store();
    promote(&store).await;
    let state = store.load(&secret_ref()).await.expect("load").state;
    let event = CredentialHistoryEvent::from(CredentialRefreshDispatched {
        secret_ref: MessageField::some(secret_ref()),
        operation_id: MessageField::some(operation_id("refresh-1")),
        expected_bundle_generation: 1,
        fence: 2,
        trigger: RefreshTrigger::Proactive.into(),
        resource_parent: MessageField::some(parent()),
        sender_expires_at: MessageField::some(Timestamp {
            nanos: -1,
            ..sender_expiry_timestamp()
        }),
        ..Default::default()
    });
    assert_eq!(
        state.evolve(&event),
        Err(CredentialHistoryEvolveError::Invalid(
            "sender expiry is invalid".to_owned()
        ))
    );
}

#[tokio::test]
async fn replay_rejects_a_commit_that_skips_the_successor_store_version() {
    let store = history_store();
    promote(&store).await;
    dispatch(&store, "refresh-1", 2).await;
    let state = store.load(&secret_ref()).await.expect("load").state;
    let event = CredentialHistoryEvent::from(CredentialRefreshCommitted {
        secret_ref: MessageField::some(secret_ref()),
        operation_id: MessageField::some(operation_id("refresh-1")),
        bundle_generation: 2,
        bundle: MessageField::some(bundle(&secret_ref(), 3, &["read"])),
        resource_parent: MessageField::some(parent()),
        recovery_settlement: false,
    });
    assert_eq!(
        state.evolve(&event),
        Err(CredentialHistoryEvolveError::InvalidTransition)
    );
}
