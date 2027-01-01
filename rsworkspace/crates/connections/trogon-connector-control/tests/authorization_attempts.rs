#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::str::FromStr as _;
use std::sync::{Arc, Mutex};

use async_nats::jetstream::{self, kv};
use buffa::MessageName as _;
use trogon_decider::Evolve as _;
use trogon_decider_runtime::{CommandId, EventEncode as _, EventType as _};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::authorization_attempts::state::v1alpha1 as state_v1;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_connections_proto::connections::state::v1alpha1::Connection;
use trogonai_connections_proto::connections::v1alpha1 as connections_v1;
use trogonai_connections_proto::control::v1alpha1 as control_v1;
use trogonai_connections_proto::resources::v1alpha1 as resources_v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;

use trogon_connector_control::authorization_attempts::{
    self, AttemptStore, AttemptTransition, AuthorizationAttemptState, AuthorizationAttemptStore,
    AuthorizationAttemptStoreError, BeginAuthorization, BrowserProof, CancelConnectPrerequisites, ConsentAction,
    ConsentAuthorizer, ConsentConnection, ConsentContext, ConsentCustody, ConsentError, ConsentMutationClaim,
    ConsentMutationCreate, ConsentMutationKey, ConsentMutationPhase, ConsentMutationStore, ConsentRedirect,
    ConsentService, InMemoryConsentMutations, KvConsentMutations, ResolvedStartConnect, StartConnectPrerequisites,
};

fn parent() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: "project".to_owned(),
        }
        .into(),
    }
}

fn release() -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
        definition_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: vec![3; 32],
        }
        .into(),
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "connector".to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn app() -> types::ProviderAppRef {
    types::ProviderAppRef {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        resource_parent: types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Project(Box::new(parent()))),
        }
        .into(),
    }
}

fn owner() -> types::ConnectionOwner {
    types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
            project_id: parent().project_id,
        }))),
    }
}

fn target() -> attempts_v1::AuthorizationTarget {
    attempts_v1::AuthorizationTarget {
        connection_id: types::ConnectionId {
            value: "connection".to_owned(),
        }
        .into(),
        owner: owner().into(),
        connector_release: release().into(),
        provider_app: app().into(),
        reconnect: None.into(),
        resource_parent: parent().into(),
        own_grant: None.into(),
    }
}

fn authority(required: &[&str], optional: &[&str]) -> attempts_v1::RequestedAuthority {
    attempts_v1::RequestedAuthority {
        required_scopes: required
            .iter()
            .map(|scope| types::ProviderScope {
                value: (*scope).to_owned(),
            })
            .collect(),
        optional_scopes: optional
            .iter()
            .map(|scope| types::ProviderScope {
                value: (*scope).to_owned(),
            })
            .collect(),
    }
}

fn request(required: &[&str], optional: &[&str]) -> attempts_v1::AuthorizationRequest {
    attempts_v1::AuthorizationRequest {
        authority: authority(required, optional).into(),
        resource: None.into(),
        redirect_uri: attempts_v1::RedirectUri {
            value: "https://console.example.invalid/oauth/callback".to_owned(),
        }
        .into(),
        expected_issuer: types::Issuer {
            value: "https://issuer.example.invalid".to_owned(),
        }
        .into(),
        response_issuer_required: false,
        discovery: None.into(),
    }
}

fn callback() -> attempts_v1::CallbackBinding {
    attempts_v1::CallbackBinding {
        state_nonce_id: attempts_v1::StateNonceId {
            value: "nonce".to_owned(),
        }
        .into(),
        state_signing_version: attempts_v1::StateSigningKeyVersion { value: 1 }.into(),
        browser_binding_digest: attempts_v1::BrowserBindingDigest { value: vec![7; 32] }.into(),
        initiator_binding: attempts_v1::SessionInitiatorBinding {
            key_version: 1,
            digest: vec![8; 32],
        }
        .into(),
    }
}

fn capsule_ref() -> SecretRef {
    SecretRef { id: "a".repeat(43) }
}

fn expiry() -> buffa_types::google::protobuf::Timestamp {
    buffa_types::google::protobuf::Timestamp {
        seconds: 2_000_000_000,
        nanos: 0,
        ..Default::default()
    }
}

fn begin_command() -> attempts_v1::BeginAuthorization {
    attempts_v1::BeginAuthorization {
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt".to_owned(),
        }
        .into(),
        target: target().into(),
        request: request(&["read"], &["write"]).into(),
        callback: callback().into(),
        capsule_ref: capsule_ref().into(),
        expires_at: expiry().into(),
        resource_parent: parent().into(),
    }
}

fn begin() -> (
    AuthorizationAttemptState,
    Vec<authorization_attempts::AuthorizationAttemptEvent>,
) {
    let result = trogon_decider_testing::evaluate_decision(
        AuthorizationAttemptState::default(),
        &BeginAuthorization::try_from(begin_command()).expect("valid command"),
    )
    .expect("begin decision");
    (result.0, result.1.into_vec())
}

fn claim() -> AttemptTransition {
    AttemptTransition::try_from(claim_command()).expect("callback claim")
}

fn claim_command() -> attempts_v1::ClaimOAuthCallback {
    attempts_v1::ClaimOAuthCallback {
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt".to_owned(),
        }
        .into(),
        state_nonce_id: callback().state_nonce_id,
        state_signing_version: callback().state_signing_version,
        browser_binding_digest: callback().browser_binding_digest,
        response_issuer: None.into(),
        initiator_binding: callback().initiator_binding,
        resource_parent: parent().into(),
    }
}

fn start_exchange() -> AttemptTransition {
    AttemptTransition::try_from(attempts_v1::StartCodeExchange {
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt".to_owned(),
        }
        .into(),
        exchange_origin: attempts_v1::ExchangeOrigin {
            host: "issuer.example.invalid".to_owned(),
            port: 443,
        }
        .into(),
        resource_parent: parent().into(),
    })
    .expect("valid command")
}

fn fingerprint(byte: u8) -> types::ProviderAccountFingerprint {
    types::ProviderAccountFingerprint {
        value: vec![byte; 32],
        generation: 1,
    }
}

fn captured(granted: &[&str]) -> attempts_v1::CapturedAuthority {
    attempts_v1::CapturedAuthority {
        staged_bundle_ref: trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef {
            secret: capsule_ref().into(),
            version: 1,
        }
        .into(),
        provider_account: types::ProviderAccount {
            subject_kind: types::ProviderSubjectKind::User.into(),
            fingerprint: fingerprint(9).into(),
            ..Default::default()
        }
        .into(),
        granted_authority: types::GrantedAuthority {
            scopes: granted
                .iter()
                .map(|scope| types::ProviderScope {
                    value: (*scope).to_owned(),
                })
                .collect(),
            resource_refs: Vec::new(),
            evidence: types::ScopeEvidence::ProviderReported.into(),
        }
        .into(),
        resource_parent: parent().into(),
    }
}

fn capture(granted: &[&str]) -> AttemptTransition {
    AttemptTransition::try_from(attempts_v1::CaptureGrantedAuthority {
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt".to_owned(),
        }
        .into(),
        captured: captured(granted).into(),
        resource_parent: parent().into(),
    })
    .expect("valid command")
}

fn complete(generation: u64) -> AttemptTransition {
    AttemptTransition::try_from(attempts_v1::CompleteAuthorization {
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt".to_owned(),
        }
        .into(),
        authorization_generation: generation,
        resource_parent: parent().into(),
    })
    .expect("valid command")
}

#[test]
fn decider_walks_the_consent_lifecycle() {
    let (state, events) = begin();
    let original = std::ptr::from_ref(state.present().expect("begun"));
    assert_eq!(events.len(), 1);
    assert_eq!(
        state.phase(),
        Some(attempts_v1::AuthorizationAttemptPhase::AwaitingConsent)
    );

    let (state, _) = trogon_decider_testing::evaluate_decision(state, &claim()).expect("claim");
    assert_eq!(
        state.phase(),
        Some(attempts_v1::AuthorizationAttemptPhase::CallbackClaimed)
    );

    let (state, events) = trogon_decider_testing::evaluate_decision(state, &start_exchange()).expect("exchange");
    assert_eq!(state.phase(), Some(attempts_v1::AuthorizationAttemptPhase::Exchanging));
    let encoded = events.first().encode().expect("encode");
    let text = String::from_utf8_lossy(&encoded);
    assert!(!text.contains("code-sentinel"));
    assert!(!text.contains("verifier-sentinel"));
    assert!(!text.contains("authorization_url"));

    let (state, _) = trogon_decider_testing::evaluate_decision(state, &capture(&["read", "write"])).expect("capture");
    assert!(state.present().expect("present").captured.is_set());
    assert!(trogon_decider_testing::terminal_reason(&state).is_none());
    let (state, _) = trogon_decider_testing::evaluate_decision(state, &complete(1)).expect("complete");
    assert_eq!(state.phase(), Some(attempts_v1::AuthorizationAttemptPhase::Completed));
    assert_eq!(
        trogon_decider_testing::terminal_reason(&state),
        Some(authorization_attempts::AuthorizationAttemptTerminalReason::Completed)
    );
    let attempt = state.present().expect("present");
    assert_eq!(std::ptr::from_ref(attempt), original);
    assert_eq!(attempt.authorization_generation, Some(1));
}

#[test]
fn persisted_events_carry_no_oauth_material() {
    let (state, mut events) = begin();
    let (state, claim_events) = trogon_decider_testing::evaluate_decision(state, &claim()).expect("claim");
    events.extend(claim_events.into_vec());
    let (state, exchange_events) =
        trogon_decider_testing::evaluate_decision(state, &start_exchange()).expect("exchange");
    events.extend(exchange_events.into_vec());
    let (state, capture_events) =
        trogon_decider_testing::evaluate_decision(state, &capture(&["read", "write"])).expect("capture");
    events.extend(capture_events.into_vec());
    let (_, complete_events) = trogon_decider_testing::evaluate_decision(state, &complete(1)).expect("complete");
    events.extend(complete_events.into_vec());

    fn assert_no_material(value: &serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, value) in map {
                    let normalized = key.to_ascii_lowercase();
                    assert!(!normalized.contains("code"), "unexpected code member {key}");
                    assert!(!normalized.contains("verifier"), "unexpected verifier member {key}");
                    assert!(
                        !normalized.contains("authorizationurl"),
                        "unexpected redirect member {key}"
                    );
                    assert!(!normalized.contains("token"), "unexpected token member {key}");
                    assert_ne!(normalized, "state", "unexpected state member {key}");
                    assert_no_material(value);
                }
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    assert_no_material(value);
                }
            }
            _ => {}
        }
    }

    for event in &events {
        let value = serde_json::to_value(&event.0).expect("event json");
        assert_no_material(&value);
    }
}

#[test]
fn callback_binding_and_exchange_fence_are_enforced() {
    let (state, _) = begin();
    let mut wrong = claim_command();
    wrong.browser_binding_digest = attempts_v1::BrowserBindingDigest { value: vec![1; 32] }.into();
    let wrong = AttemptTransition::try_from(wrong).expect("well-formed claim with different digest");
    assert_eq!(
        trogon_decider_testing::evaluate_decision(state.clone(), &wrong).unwrap_err(),
        trogon_decider::DecisionError::Rejected(
            authorization_attempts::AuthorizationAttemptCommandError::CallbackRejected
        )
    );

    let (state, _) = trogon_decider_testing::evaluate_decision(state, &claim()).expect("claim");
    let (state, _) = trogon_decider_testing::evaluate_decision(state, &start_exchange()).expect("exchange");
    let cancel = AttemptTransition::try_from(attempts_v1::CancelAuthorization {
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt".to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    })
    .expect("valid command");
    assert_eq!(
        trogon_decider_testing::evaluate_decision(state, &cancel).unwrap_err(),
        trogon_decider::DecisionError::Rejected(authorization_attempts::AuthorizationAttemptCommandError::ExchangeSent)
    );
}

#[test]
fn expiry_distinguishes_an_ended_attempt_from_an_exchange_in_flight() {
    let (state, _) = begin();
    let attempt_id = state.present().expect("present").attempt_id.clone();
    let expire = AttemptTransition::try_from(attempts_v1::ExpireAuthorization {
        attempt_id: attempt_id.clone(),
        resource_parent: parent().into(),
    })
    .expect("valid command");
    let (expired, _) =
        trogon_decider_testing::evaluate_decision(state.clone(), &expire).expect("expire before exchange");
    assert!(matches!(
        trogon_decider_testing::evaluate_decision(expired, &expire),
        Err(trogon_decider::DecisionError::Terminal {
            reason: authorization_attempts::AuthorizationAttemptTerminalReason::Expired,
            ..
        })
    ));

    let (claimed, _) = trogon_decider_testing::evaluate_decision(state, &claim()).expect("claim");
    let (sent, _) = trogon_decider_testing::evaluate_decision(claimed, &start_exchange()).expect("exchange");
    let unknown = AttemptTransition::try_from(attempts_v1::RecordExchangeUnknown {
        attempt_id,
        resource_parent: parent().into(),
    })
    .expect("valid command");
    let (pending, _) =
        trogon_decider_testing::evaluate_decision(sent, &unknown).expect("record unknown exchange result");
    assert_eq!(
        trogon_decider_testing::evaluate_decision(pending, &expire).unwrap_err(),
        trogon_decider::DecisionError::Rejected(authorization_attempts::AuthorizationAttemptCommandError::ExchangeSent)
    );
}

#[test]
fn capture_decides_scope_and_account_failures() {
    let (state, _) = begin();
    let (state, _) = trogon_decider_testing::evaluate_decision(state, &claim()).expect("claim");
    let (state, _) = trogon_decider_testing::evaluate_decision(state, &start_exchange()).expect("exchange");
    let (failed, events) =
        trogon_decider_testing::evaluate_decision(state, &capture(&["write"])).expect("capture decides failure");
    assert_eq!(failed.phase(), Some(attempts_v1::AuthorizationAttemptPhase::Failed));
    assert_eq!(
        trogon_decider_testing::terminal_reason(&failed),
        Some(authorization_attempts::AuthorizationAttemptTerminalReason::Failed)
    );
    let event = events.first();
    assert_eq!(
        event.event_type().expect("event type"),
        attempts_v1::AuthorizationFailed::FULL_NAME
    );
    let failure = failed.present().expect("present").failure.as_option().expect("failure");
    assert_eq!(
        failure.reason.as_known(),
        Some(attempts_v1::AuthorizationFailureReason::RequiredScopeNotGranted)
    );
    assert_eq!(failure.cleanup_obligations.len(), 1);
    assert_eq!(
        failure.cleanup_obligations[0].as_known(),
        Some(types::CleanupObligationKind::DiscardedBundle)
    );

    let mut reconnect_target = target();
    reconnect_target.reconnect = attempts_v1::Reconnect {
        expected_authorization_generation: 1,
        expected_fingerprint: fingerprint(1).into(),
    }
    .into();
    let mut begin_reconnect = begin_command();
    begin_reconnect.target = reconnect_target.into();
    let (state, _) = trogon_decider_testing::evaluate_decision(
        AuthorizationAttemptState::default(),
        &BeginAuthorization::try_from(begin_reconnect).expect("valid command"),
    )
    .expect("begin reconnect");
    let (state, _) = trogon_decider_testing::evaluate_decision(state, &claim()).expect("claim");
    let (state, _) = trogon_decider_testing::evaluate_decision(state, &start_exchange()).expect("exchange");
    let (failed, _) = trogon_decider_testing::evaluate_decision(state, &capture(&["read", "write"]))
        .expect("capture decides mismatch");
    let failure = failed.present().expect("present").failure.as_option().expect("failure");
    assert_eq!(
        failure.reason.as_known(),
        Some(attempts_v1::AuthorizationFailureReason::AccountMismatch)
    );
}

#[tokio::test]
async fn jetstream_store_uses_protected_history_and_recovers_commands() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events = js
        .create_stream(jetstream::stream::Config {
            name: "ATTEMPT_EVENTS".to_owned(),
            subjects: vec!["connections.authorization_attempts.events.v1alpha1.>".to_owned()],
            storage: jetstream::stream::StorageType::File,
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("events stream");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "ATTEMPT_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshots");
    let store = AuthorizationAttemptStore::new(
        js,
        events,
        snapshots,
        "connections.authorization_attempts.events.v1alpha1",
        &parent(),
    )
    .expect("protected store");

    let command_id = CommandId::from_str("00000000-0000-4000-8000-000000000001").expect("command id");
    let begin = BeginAuthorization::try_from(begin_command()).expect("valid command");
    let foreign_parent = types::ProjectResourceParent {
        project_id: ProjectId {
            value: "another-project".to_owned(),
        }
        .into(),
    };
    let mut foreign_begin = begin_command();
    foreign_begin.resource_parent = foreign_parent.clone().into();
    let foreign_target = foreign_begin.target.as_option_mut().expect("target");
    foreign_target.resource_parent = foreign_parent.clone().into();
    foreign_target.owner = types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
            project_id: foreign_parent.project_id.clone(),
        }))),
    }
    .into();
    foreign_target
        .provider_app
        .as_option_mut()
        .expect("app")
        .resource_parent = types::ProviderAppParent {
        scope: Some(types::provider_app_parent::Scope::Project(Box::new(
            foreign_parent.clone(),
        ))),
    }
    .into();
    let foreign_begin = BeginAuthorization::try_from(foreign_begin).expect("foreign request");
    trogon_decider_testing::evaluate_decision(AuthorizationAttemptState::default(), &foreign_begin)
        .expect("foreign command is valid in its own project");
    assert!(matches!(
        store.begin(command_id, &foreign_begin).await,
        Err(AuthorizationAttemptStoreError::IdentityMismatch)
    ));
    let revision = store.begin(command_id, &begin).await.expect("begin");
    assert_eq!(
        store.begin(command_id, &begin).await.expect("idempotent begin"),
        revision
    );
    let (state, loaded_revision) = store.load("attempt").await.expect("load");
    assert_eq!(loaded_revision, Some(revision));
    assert!(matches!(
        store.load_attempt(&foreign_parent, "attempt").await,
        Err(AuthorizationAttemptStoreError::IdentityMismatch)
    ));
    assert!(matches!(
        store
            .recover_attempt_command(&foreign_parent, "attempt", command_id)
            .await,
        Err(AuthorizationAttemptStoreError::IdentityMismatch)
    ));
    assert_eq!(
        state.phase(),
        Some(attempts_v1::AuthorizationAttemptPhase::AwaitingConsent)
    );

    let claim_id = CommandId::from_str("00000000-0000-4000-8000-000000000002").expect("claim id");
    let mut foreign_claim = claim_command();
    foreign_claim.resource_parent = foreign_parent.into();
    assert!(matches!(
        store
            .transition(
                claim_id,
                &AttemptTransition::try_from(foreign_claim).expect("valid command"),
                revision
            )
            .await,
        Err(AuthorizationAttemptStoreError::IdentityMismatch)
    ));
    let claimed = store.transition(claim_id, &claim(), revision).await.expect("claim");
    assert!(claimed > revision);
    assert_eq!(
        store
            .transition(claim_id, &claim(), revision)
            .await
            .expect("idempotent claim"),
        claimed
    );
    assert_eq!(
        store.recover("attempt", claim_id).await.expect("recover"),
        Some(claimed)
    );
    assert!(matches!(
        store.begin(claim_id, &begin).await,
        Err(AuthorizationAttemptStoreError::Conflict)
    ));
    assert!(matches!(
        store.transition(claim_id, &claim(), claimed).await,
        Err(AuthorizationAttemptStoreError::Conflict)
    ));

    let stale = CommandId::from_str("00000000-0000-4000-8000-000000000003").expect("stale id");
    assert!(store.transition(stale, &start_exchange(), revision).await.is_err());

    let mut different = begin_command();
    different.callback = attempts_v1::CallbackBinding {
        state_nonce_id: attempts_v1::StateNonceId {
            value: "other".to_owned(),
        }
        .into(),
        ..callback()
    }
    .into();
    assert!(matches!(
        store
            .begin(
                command_id,
                &BeginAuthorization::try_from(different).expect("valid command")
            )
            .await,
        Err(AuthorizationAttemptStoreError::Conflict)
    ));
}

#[tokio::test]
async fn unprotected_history_is_refused() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events = js
        .create_stream(jetstream::stream::Config {
            name: "UNPROTECTED_ATTEMPTS".to_owned(),
            subjects: vec!["attempts.>".to_owned()],
            ..Default::default()
        })
        .await
        .expect("events stream");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "UNPROTECTED_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshots");
    assert!(matches!(
        AuthorizationAttemptStore::new(js, events, snapshots, "attempts", &parent()),
        Err(AuthorizationAttemptStoreError::Unprotected(_))
    ));
}

#[tokio::test]
async fn kv_mutation_claims_are_atomic_and_durable() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: "CONSENT_MUTATIONS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("mutation bucket");
    let store = KvConsentMutations::new(bucket);
    let key = ConsentMutationKey {
        tenant: "tenant".to_owned(),
        principal: "person".to_owned(),
        action: ConsentAction::StartConnect,
        parent: "project".to_owned(),
        request_id: "00000000-0000-4000-8000-000000000010".to_owned(),
    };
    let claim = ConsentMutationClaim::new(
        ConsentAction::StartConnect,
        "project".to_owned(),
        "attempt".to_owned(),
        Some("connection".to_owned()),
        [4; 32],
        "00000000-0000-4000-8000-000000000010".to_owned(),
        expiry().seconds - 600,
    );
    assert_eq!(
        store.create(&key, &claim).await.expect("create"),
        ConsentMutationCreate::Created(1)
    );
    assert_eq!(
        store.create(&key, &claim).await.expect("duplicate"),
        ConsentMutationCreate::AlreadyExists
    );
    let mut committed = claim;
    committed.phase = ConsentMutationPhase::Committed;
    committed.response = Some(vec![1, 2, 3]);
    assert!(!store.compare_and_swap(&key, 9, &committed).await.expect("stale"));
    assert!(store.compare_and_swap(&key, 1, &committed).await.expect("commit"));
    let loaded = store.load(&key).await.expect("load").expect("record");
    assert_eq!(loaded.claim, committed);
    assert_eq!(loaded.revision, 2);
}

#[derive(Clone)]
struct TestStore {
    attempts: AuthorizationAttemptStore,
    connections: Arc<Mutex<HashMap<String, (Connection, u64)>>>,
}

impl AttemptStore for TestStore {
    type Error = ConsentError;

    async fn load_attempt(
        &self,
        parent: &types::ProjectResourceParent,
        attempt_id: &str,
    ) -> Result<(AuthorizationAttemptState, Option<u64>), Self::Error> {
        self.attempts
            .load_attempt(parent, attempt_id)
            .await
            .map_err(|error| ConsentError::Unavailable(error.to_string()))
    }

    async fn begin_attempt(&self, command_id: CommandId, command: BeginAuthorization) -> Result<u64, Self::Error> {
        self.attempts
            .begin_attempt(command_id, command)
            .await
            .map_err(|error| ConsentError::Unavailable(error.to_string()))
    }

    async fn transition_attempt(
        &self,
        command_id: CommandId,
        command: AttemptTransition,
        expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        self.attempts
            .transition_attempt(command_id, command, expected_revision)
            .await
            .map_err(|error| ConsentError::Unavailable(error.to_string()))
    }

    async fn recover_attempt_command(
        &self,
        parent: &types::ProjectResourceParent,
        attempt_id: &str,
        command_id: CommandId,
    ) -> Result<Option<u64>, Self::Error> {
        self.attempts
            .recover_attempt_command(parent, attempt_id, command_id)
            .await
            .map_err(|error| ConsentError::Unavailable(error.to_string()))
    }
}

impl ConsentConnection for TestStore {
    type Error = ConsentError;

    async fn reserve_connection(
        &self,
        _command_id: CommandId,
        command: connections_v1::ReserveConnection,
    ) -> Result<u64, Self::Error> {
        let id = command
            .connection_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        let mut connections = self.connections.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if connections.contains_key(&id) {
            return Err(ConsentError::IdempotencyConflict);
        }
        let connection = Connection {
            id: command.connection_id,
            owner: command.owner,
            lifecycle: connections_v1::ConnectionLifecycle::Pending.into(),
            connector_release_ref: command.connector_release_ref,
            provider_app_ref: command.provider_app_ref,
            resource_parent: command.resource_parent,
            ..Default::default()
        };
        connections.insert(id, (connection, 1));
        Ok(1)
    }

    async fn load_connection(
        &self,
        _parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> Result<Option<(Connection, u64)>, Self::Error> {
        Ok(self
            .connections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(connection_id)
            .cloned())
    }

    async fn abort_connection(
        &self,
        _command_id: CommandId,
        command: connections_v1::AbortConnection,
        expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        let id = command
            .connection_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        let mut connections = self.connections.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let (connection, revision) = connections.get_mut(&id).ok_or(ConsentError::ResourceNotAvailable)?;
        if *revision != expected_revision {
            return Err(ConsentError::RevisionConflict);
        }
        connection.lifecycle = connections_v1::ConnectionLifecycle::Aborted.into();
        *revision = revision.saturating_add(1);
        Ok(*revision)
    }
}

struct AllowAll;

impl ConsentAuthorizer for AllowAll {
    fn authorize(
        &self,
        _context: &ConsentContext,
        _action: ConsentAction,
        _parent: &types::ProjectResourceParent,
        _owner: Option<&types::ConnectionOwner>,
    ) -> Result<(), ConsentError> {
        Ok(())
    }
}

struct TestCustody;

impl ConsentCustody for TestCustody {
    type Error = ConsentError;

    async fn open_capsule(
        &self,
        _request: exchange_v1::OpenTransactionCapsuleRequest,
    ) -> Result<exchange_v1::TransactionCapsule, Self::Error> {
        Ok(exchange_v1::TransactionCapsule {
            capsule_ref: capsule_ref().into(),
            code_challenge: "c".repeat(43),
            code_challenge_method: "S256".to_owned(),
        })
    }
}

struct TestRedirect;

impl ConsentRedirect for TestRedirect {
    type Error = ConsentError;

    async fn redirect(
        &self,
        attempt: &state_v1::AuthorizationAttempt,
        capsule: &exchange_v1::TransactionCapsule,
    ) -> Result<control_v1::BrowserAuthorizationRedirect, ConsentError> {
        Ok(control_v1::BrowserAuthorizationRedirect {
            authorization_url: format!(
                "https://issuer.example.invalid/authorize?challenge={}",
                capsule.code_challenge
            ),
            expires_at: attempt.expires_at.clone(),
        })
    }
}

fn control_request() -> control_v1::StartConnectRequest {
    control_v1::StartConnectRequest {
        parent: parent().into(),
        mutation: control_v1::ControlMutation {
            request_id: control_v1::ControlRequestId {
                value: "00000000-0000-4000-8000-000000000010".to_owned(),
            }
            .into(),
            issued_at: buffa_types::google::protobuf::Timestamp {
                seconds: 1_000,
                nanos: 0,
                ..Default::default()
            }
            .into(),
            expected_revision: None,
        }
        .into(),
        owner: owner().into(),
        target: control_v1::ConnectTarget {
            connector_release: release().into(),
            method: Some(control_v1::connect_target::Method::Oauth(Box::new(
                control_v1::OAuthConnectOptions {
                    optional_scopes: vec![types::ProviderScope {
                        value: "write".to_owned(),
                    }],
                },
            ))),
        }
        .into(),
    }
}

fn resolved() -> ResolvedStartConnect {
    ResolvedStartConnect {
        owner: owner(),
        release: release(),
        app: app(),
        authority: authority(&["read"], &["write"]),
        redirect_uri: request(&[], &[]).redirect_uri.into_option().expect("redirect"),
        expected_issuer: types::Issuer {
            value: "https://issuer.example.invalid".to_owned(),
        },
        response_issuer_required: false,
        discovery: None,
        resource: None,
        own_grant: None,
        browser: BrowserProof {
            state_nonce_id: callback().state_nonce_id.into_option().expect("nonce"),
            state_signing_version: callback().state_signing_version.into_option().expect("version"),
            browser_binding_digest: callback().browser_binding_digest.into_option().expect("digest"),
            initiator_binding: callback().initiator_binding.into_option().expect("initiator"),
        },
    }
}

#[tokio::test]
async fn consent_service_starts_and_cancels_without_persisting_the_redirect() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events = js
        .create_stream(jetstream::stream::Config {
            name: "CONSENT_EVENTS".to_owned(),
            subjects: vec!["consent.attempts.>".to_owned()],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("events stream");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "CONSENT_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshots");
    let attempts =
        AuthorizationAttemptStore::new(js, events, snapshots, "consent.attempts", &parent()).expect("attempt store");
    let store = TestStore {
        attempts,
        connections: Arc::new(Mutex::new(HashMap::new())),
    };
    let mutations = InMemoryConsentMutations::new();
    let service =
        ConsentService::new(store, TestCustody, mutations.clone(), AllowAll, TestRedirect).with_clock(|| 1_000);
    let context = ConsentContext {
        tenant: "tenant".to_owned(),
        principal: "person".to_owned(),
    };

    let started = service
        .start_connect(&context, control_request(), resolved())
        .await
        .expect("start");
    assert!(!started.replay);
    assert!(started.consent.redirect.is_set());
    assert_eq!(
        started.consent.status.as_option().expect("status").phase.as_known(),
        Some(attempts_v1::AuthorizationAttemptPhase::AwaitingConsent)
    );
    let key = authorization_attempts::ConsentMutationKey::new(
        &context,
        ConsentAction::StartConnect,
        &parent(),
        "00000000-0000-4000-8000-000000000010",
    );
    let stored = mutations.load(&key).await.expect("load").expect("record");
    let stored_response = stored.claim.response.expect("stored response");
    assert!(!String::from_utf8_lossy(&stored_response).contains("issuer.example.invalid/authorize"));

    let replay = service
        .start_connect(&context, control_request(), resolved())
        .await
        .expect("replay");
    assert!(replay.replay);
    assert!(!replay.consent.redirect.is_set());

    let revision = started.consent.status.as_option().expect("status").stream_revision;
    let cancel = control_v1::CancelConnectRequest {
        resource: resources_v1::AuthorizationAttemptResourceName {
            resource_parent: parent().into(),
            attempt_id: types::AuthorizationAttemptId {
                value: started
                    .consent
                    .status
                    .as_option()
                    .and_then(|status| status.resource.as_option())
                    .and_then(|resource| resource.attempt_id.as_option())
                    .map(|id| id.value.clone())
                    .expect("attempt id"),
            }
            .into(),
        }
        .into(),
        mutation: control_v1::ControlMutation {
            request_id: control_v1::ControlRequestId {
                value: "00000000-0000-4000-8000-000000000011".to_owned(),
            }
            .into(),
            issued_at: buffa_types::google::protobuf::Timestamp {
                seconds: 1_000,
                nanos: 0,
                ..Default::default()
            }
            .into(),
            expected_revision: Some(revision),
        }
        .into(),
    };
    let cancelled = service.cancel_connect(&context, cancel).await.expect("cancel");
    assert!(!cancelled.replay);
    assert_eq!(
        cancelled.response.status.as_option().expect("status").phase.as_known(),
        Some(attempts_v1::AuthorizationAttemptPhase::Cancelled)
    );
}

#[tokio::test]
async fn reconnect_keeps_the_connection_and_fences_other_attempts() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events = js
        .create_stream(jetstream::stream::Config {
            name: "RECONNECT_EVENTS".to_owned(),
            subjects: vec!["reconnect.attempts.>".to_owned()],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("events stream");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "RECONNECT_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshots");
    let mutations = js
        .create_key_value(kv::Config {
            bucket: "RECONNECT_MUTATIONS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("claims");
    let attempts =
        AuthorizationAttemptStore::new(js, events, snapshots, "reconnect.attempts", &parent()).expect("attempt store");
    let id = types::ConnectionId {
        value: "connection".to_owned(),
    };
    let digest = types::Digest {
        algorithm: "sha256".to_owned(),
        value: vec![1; 32],
    };
    let connection = Connection {
        id: id.clone().into(),
        owner: owner().into(),
        connector_release_ref: release().into(),
        provider_app_ref: app().into(),
        resource_parent: parent().into(),
        lifecycle: connections_v1::ConnectionLifecycle::Active.into(),
        configuration: connections_v1::CommittedConfiguration {
            configuration: connections_v1::ConnectionConfiguration {
                connector_release_ref: release().into(),
                provider_app_ref: app().into(),
                actor_subject_kind: types::ProviderSubjectKind::User.into(),
                requested_scopes: vec![types::ProviderScope {
                    value: "read".to_owned(),
                }],
                authentication: connections_v1::Authentication {
                    method: Some(connections_v1::authentication::Method::OauthAuthorizationGrant(
                        Box::default(),
                    )),
                }
                .into(),
                ..Default::default()
            }
            .into(),
            configuration_digest: digest.clone().into(),
            ..Default::default()
        }
        .into(),
        authorization: connections_v1::AuthorizationRecord {
            authorization_generation: 7,
            provider_account: types::ProviderAccount {
                subject_kind: types::ProviderSubjectKind::User.into(),
                fingerprint: fingerprint(1).into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let connections = Arc::new(Mutex::new(HashMap::from([(id.value.clone(), (connection.clone(), 4))])));
    let store = TestStore {
        attempts,
        connections: connections.clone(),
    };
    let service = ConsentService::new(
        store.clone(),
        TestCustody,
        KvConsentMutations::new(mutations.clone()),
        AllowAll,
        TestRedirect,
    )
    .with_clock(|| 1_000);
    let replica = ConsentService::new(
        store.clone(),
        TestCustody,
        KvConsentMutations::new(mutations),
        AllowAll,
        TestRedirect,
    )
    .with_clock(|| 1_000);
    let pinned = authorization_attempts::ResolvedReconnect {
        consent: resolved(),
        configuration_digest: digest,
    };
    let context = ConsentContext {
        tenant: "tenant".to_owned(),
        principal: "operator".to_owned(),
    };
    let other = ConsentContext {
        tenant: context.tenant.clone(),
        principal: "other-operator".to_owned(),
    };
    let first_id = "00000000-0000-4000-8000-000000000021";
    let second_id = "00000000-0000-4000-8000-000000000022";
    let new_metadata = |request_id: &str, revision| control_v1::ControlMutation {
        request_id: control_v1::ControlRequestId {
            value: request_id.to_owned(),
        }
        .into(),
        issued_at: buffa_types::google::protobuf::Timestamp {
            seconds: 1_000,
            ..Default::default()
        }
        .into(),
        expected_revision: Some(revision),
    };
    let new_request = |request_id| control_v1::ReconnectRequest {
        resource: types::ConnectionResourceName {
            connection_id: id.clone().into(),
            resource_parent: parent().into(),
        }
        .into(),
        mutation: new_metadata(request_id, 4).into(),
        expected_authorization_generation: 7,
        additional_scopes: vec![types::ProviderScope {
            value: "write".to_owned(),
        }],
    };

    let mut stale = new_request(first_id);
    stale.expected_authorization_generation = 6;
    assert!(matches!(
        service.reconnect(&context, stale, pinned.clone()).await,
        Err(ConsentError::RevisionConflict)
    ));
    let started = service
        .reconnect(&context, new_request(first_id), pinned.clone())
        .await
        .expect("reconnect");
    assert!(started.consent.redirect.is_set());
    assert_eq!(
        started.consent.receipt.as_option().expect("receipt").action.as_known(),
        Some(control_v1::ControlAction::Reconnect)
    );
    let status = started.consent.status.as_option().expect("status");
    let attempt_id = &status.resource.attempt_id.value;
    let (attempt, _) = store.load_attempt(&parent(), attempt_id).await.expect("load reconnect");
    let reconnect = attempt
        .present()
        .expect("attempt")
        .target
        .reconnect
        .as_option()
        .expect("reconnect pin");
    assert_eq!(reconnect.expected_authorization_generation, 7);
    assert_eq!(reconnect.expected_fingerprint.as_option(), Some(&fingerprint(1)));

    assert!(matches!(
        replica.reconnect(&other, new_request(second_id), pinned.clone()).await,
        Err(ConsentError::AttemptInProgress)
    ));
    assert!(
        replica
            .get_consent_receipt(&other, ConsentAction::Reconnect, &parent(), first_id)
            .await
            .expect("scoped lookup")
            .is_none()
    );
    let receipt = replica
        .get_consent_receipt(&context, ConsentAction::Reconnect, &parent(), first_id)
        .await
        .expect("lookup");
    assert_eq!(receipt.as_ref(), started.consent.receipt.as_option());

    let cancellation = control_v1::CancelConnectRequest {
        resource: status.resource.clone(),
        mutation: new_metadata("00000000-0000-4000-8000-000000000023", status.stream_revision).into(),
    };
    let cancelled = replica
        .cancel_connect(&context, cancellation.clone())
        .await
        .expect("cancel reconnect");
    let replayed_cancel = service
        .cancel_connect(&context, cancellation)
        .await
        .expect("replay cancellation");
    assert!(replayed_cancel.replay);
    assert_eq!(replayed_cancel.response, cancelled.response);
    assert_eq!(
        store
            .load_connection(&parent(), &id.value)
            .await
            .expect("load Connection"),
        Some((connection, 4))
    );
    let replay = replica
        .reconnect(&context, new_request(first_id), pinned.clone())
        .await
        .expect("replay reconnect");
    assert!(replay.replay);
    assert!(!replay.consent.redirect.is_set());
    assert_eq!(
        replay.consent.status.as_option().expect("status").phase.as_known(),
        Some(attempts_v1::AuthorizationAttemptPhase::Cancelled)
    );
    let (one, two) = tokio::join!(
        service.reconnect(
            &other,
            new_request("00000000-0000-4000-8000-000000000024"),
            pinned.clone()
        ),
        replica.reconnect(&context, new_request("00000000-0000-4000-8000-000000000025"), pinned),
    );
    assert!(matches!(
        (one, two),
        (Ok(_), Err(ConsentError::AttemptInProgress)) | (Err(ConsentError::AttemptInProgress), Ok(_))
    ));
}

#[test]
fn prerequisites_bind_owner_release_app_and_browser_proof() {
    let request = control_request();
    let prerequisites = StartConnectPrerequisites::new(
        &request,
        resolved(),
        types::ConnectionId {
            value: "connection".to_owned(),
        },
        types::AuthorizationAttemptId {
            value: "attempt".to_owned(),
        },
        expiry(),
    )
    .expect("prerequisites");
    assert_eq!(prerequisites.reserve_connection.owner, request.owner);
    assert_eq!(
        prerequisites.reserve_connection.connector_release_ref,
        request.target.as_option().expect("target").connector_release
    );
    let ready = prerequisites.with_capsule(capsule_ref()).expect("capsule");
    let (started, _) =
        trogon_decider_testing::evaluate_decision(AuthorizationAttemptState::default(), &ready.begin).expect("start");
    assert_eq!(started.present().expect("attempt").callback, callback().into());
    assert_eq!(ready.attempt.attempt_id.as_option().expect("attempt").value, "attempt");

    let (state, _) = begin();
    let cancel = control_v1::CancelConnectRequest {
        resource: resources_v1::AuthorizationAttemptResourceName {
            resource_parent: parent().into(),
            attempt_id: types::AuthorizationAttemptId {
                value: "attempt".to_owned(),
            }
            .into(),
        }
        .into(),
        mutation: control_v1::ControlMutation {
            request_id: control_v1::ControlRequestId {
                value: "00000000-0000-4000-8000-000000000012".to_owned(),
            }
            .into(),
            issued_at: expiry().into(),
            expected_revision: Some(1),
        }
        .into(),
    };
    let cancel = CancelConnectPrerequisites::new(&cancel, &state, 1, None).expect("cancel prerequisites");
    let (cancelled, _) = trogon_decider_testing::evaluate_decision(state, &cancel.cancel).expect("cancel");
    assert_eq!(
        cancelled.phase(),
        Some(attempts_v1::AuthorizationAttemptPhase::Cancelled)
    );
}

#[test]
fn replay_rejects_an_attempt_without_a_callback_binding() {
    let (_, mut events) = begin();
    let Some(attempts_v1::authorization_attempt_event::Event::Begun(begun)) = events[0].0.event.as_mut() else {
        panic!("expected authorization begun");
    };
    begun.callback = Default::default();
    assert!(matches!(
        AuthorizationAttemptState::default().evolve(&events[0]),
        Err(authorization_attempts::AuthorizationAttemptEvolveError::Invalid(_))
    ));
}

#[test]
fn authorization_commands_require_complete_inputs() {
    let mut request = begin_command();
    request.capsule_ref = Default::default();
    assert!(matches!(
        BeginAuthorization::try_from(request),
        Err(authorization_attempts::AuthorizationAttemptCommandError::Invalid(_))
    ));
    let mut claim = claim_command();
    claim.browser_binding_digest = Default::default();
    assert!(matches!(
        AttemptTransition::try_from(claim),
        Err(authorization_attempts::AuthorizationAttemptCommandError::Invalid(_))
    ));
    let start = attempts_v1::StartCodeExchange {
        attempt_id: begin_command().attempt_id,
        resource_parent: parent().into(),
        ..Default::default()
    };
    assert!(matches!(
        AttemptTransition::try_from(start),
        Err(authorization_attempts::AuthorizationAttemptCommandError::Invalid(_))
    ));
}
