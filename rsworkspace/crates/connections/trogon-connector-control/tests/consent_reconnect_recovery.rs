#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod common;

use std::str::FromStr as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use common::*;
use sha2::Digest as _;
use trogon_connector_control::authorization_attempts::{
    ConsentAction, ConsentCapsuleCleanup, ConsentCapsulePreparation, ConsentError, ConsentMutationClaim,
    ConsentMutationPhase, ConsentMutationStore, ConsentService, InMemoryConsentMutations,
};
use trogon_decider_runtime::CommandId;
use trogonai_proto::connections::control::v1alpha1 as control_v1;

type TestService = ConsentService<common::MemoryStore, TestCustody, InMemoryConsentMutations, AllowAll, TestRedirect>;

fn service(store: common::MemoryStore, mutations: InMemoryConsentMutations) -> TestService {
    ConsentService::new(store, TestCustody, mutations, AllowAll, TestRedirect).with_clock(|| 1_000)
}

fn service_at(store: common::MemoryStore, mutations: InMemoryConsentMutations, now: Arc<AtomicI64>) -> TestService {
    ConsentService::new(store, TestCustody, mutations, AllowAll, TestRedirect)
        .with_clock(move || now.load(Ordering::SeqCst))
}

fn request_digest(request: &control_v1::ReconnectRequest) -> [u8; 32] {
    fn canonical(value: &serde_json::Value) -> String {
        match value {
            serde_json::Value::Null => "null".to_owned(),
            serde_json::Value::Bool(value) => value.to_string(),
            serde_json::Value::Number(value) => value.to_string(),
            serde_json::Value::String(value) => serde_json::to_string(value).unwrap_or_default(),
            serde_json::Value::Array(values) => {
                format!("[{}]", values.iter().map(canonical).collect::<Vec<_>>().join(","))
            }
            serde_json::Value::Object(values) => {
                let sorted = values.iter().collect::<std::collections::BTreeMap<_, _>>();
                let values = sorted
                    .into_iter()
                    .map(|(key, value)| {
                        format!(
                            "{}:{}",
                            serde_json::to_string(key).unwrap_or_default(),
                            canonical(value)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                format!("{{{values}}}")
            }
        }
    }
    let value = serde_json::to_value(request).expect("serialize reconnect");
    sha2::Sha256::digest(canonical(&value).as_bytes()).into()
}

fn reconnect_claim(
    context: &trogon_connector_control::authorization_attempts::ConsentContext,
    request_id: &str,
    request: &control_v1::ReconnectRequest,
    phase: ConsentMutationPhase,
) -> (
    trogon_connector_control::authorization_attempts::ConsentMutationKey,
    ConsentMutationClaim,
) {
    let key = mutation_key(context, ConsentAction::Reconnect, request_id);
    let attempt_id = stable_id(&key, b"connector.authorization_attempt.v1");
    let command_id = CommandId::derive(
        &CommandId::from_str(request_id).expect("uuid").as_uuid(),
        key.storage_key().as_bytes(),
    );
    let mut claim = ConsentMutationClaim::new(
        ConsentAction::Reconnect,
        PROJECT.to_owned(),
        attempt_id,
        Some(CONNECTION.to_owned()),
        request_digest(request),
        command_id.to_string(),
        1_000,
    );
    claim.phase = phase;
    (key, claim)
}

fn context() -> trogon_connector_control::authorization_attempts::ConsentContext {
    trogon_connector_control::authorization_attempts::ConsentContext {
        tenant: TENANT.to_owned(),
        principal: PRINCIPAL.to_owned(),
    }
}

#[tokio::test]
async fn a_reserved_reconnect_that_never_opened_a_capsule_reexecutes() {
    let store = common::MemoryStore::new();
    store.connections.insert(connection(), 4);
    let mutations = InMemoryConsentMutations::new();
    let context = context();
    let request = reconnect_request(RECONNECT_REQUEST_ID, 4);
    let (key, claim) = reconnect_claim(&context, RECONNECT_REQUEST_ID, &request, ConsentMutationPhase::Claimed);
    let slot_key = reconnect_slot_key(&context);
    assert!(matches!(
        mutations.create(&key, &claim).await.expect("mutation"),
        trogon_connector_control::authorization_attempts::ConsentMutationCreate::Created(1)
    ));
    assert!(matches!(
        mutations.create(&slot_key, &claim).await.expect("slot"),
        trogon_connector_control::authorization_attempts::ConsentMutationCreate::Created(1)
    ));
    let service = service(store.clone(), mutations.clone());

    let started = service
        .reconnect(&context, request, resolved_reconnect())
        .await
        .expect("recover unstarted preparation");

    assert!(!started.replay);
    assert!(started.consent.redirect.is_set());
    let attempt_id = stable_id(&key, b"connector.authorization_attempt.v1");
    assert!(store.attempts.contains(&attempt_id));
    let stored = mutations.load(&key).await.expect("load").expect("claim");
    assert_eq!(stored.claim.phase, ConsentMutationPhase::Committed);
    let slot = mutations.load(&slot_key).await.expect("load").expect("slot");
    assert!(matches!(
        slot.claim.capsule,
        Some(ConsentCapsulePreparation::Opened { .. })
    ));
}

#[tokio::test]
async fn an_unconfirmed_capsule_holds_the_slot_until_it_expires() {
    let now = Arc::new(AtomicI64::new(1_000));
    let store = common::MemoryStore::new();
    store.connections.insert(connection(), 4);
    let mutations = InMemoryConsentMutations::new();
    let context = context();
    let request = reconnect_request(RECONNECT_REQUEST_ID, 4);
    let (key, mut claim) = reconnect_claim(
        &context,
        RECONNECT_REQUEST_ID,
        &request,
        ConsentMutationPhase::OutcomeUnknown,
    );
    claim.capsule = Some(ConsentCapsulePreparation::Opening { expires_at: 1_600 });
    let slot_key = reconnect_slot_key(&context);
    mutations.create(&key, &claim).await.expect("mutation");
    mutations.create(&slot_key, &claim).await.expect("slot");
    let service = service_at(store.clone(), mutations.clone(), now.clone());

    let error = service
        .reconnect(&context, request.clone(), resolved_reconnect())
        .await
        .expect_err("unproved capsule");
    assert!(matches!(error, ConsentError::OutcomeUnknown));
    let held = mutations.load(&slot_key).await.expect("load").expect("slot");
    assert!(matches!(
        held.claim.capsule,
        Some(ConsentCapsulePreparation::Opening { expires_at: 1_600 })
    ));
    assert!(
        !store
            .attempts
            .contains(&stable_id(&key, b"connector.authorization_attempt.v1"))
    );

    now.store(1_700, Ordering::SeqCst);
    let started = service
        .reconnect(&context, request, resolved_reconnect())
        .await
        .expect("expired capsule recovery");
    assert!(!started.replay);
    assert!(started.consent.redirect.is_set());
    let stored = mutations.load(&key).await.expect("load").expect("claim");
    assert_eq!(
        stored.claim.cleanup,
        Some(ConsentCapsuleCleanup {
            capsule_ref: None,
            not_before: 1_600,
        })
    );
    assert!(
        store
            .attempts
            .contains(&stable_id(&key, b"connector.authorization_attempt.v1"))
    );
}

#[tokio::test]
async fn a_known_capsule_is_recorded_for_cleanup_before_the_slot_is_reused() {
    let store = common::MemoryStore::new();
    store.connections.insert(connection(), 4);
    let mutations = InMemoryConsentMutations::new();
    let context = context();
    let request = reconnect_request(RECONNECT_REQUEST_ID, 4);
    let (key, mut claim) = reconnect_claim(
        &context,
        RECONNECT_REQUEST_ID,
        &request,
        ConsentMutationPhase::OutcomeUnknown,
    );
    claim.capsule = Some(ConsentCapsulePreparation::Opened {
        capsule_ref: "b".repeat(43),
        expires_at: 1_600,
    });
    let slot_key = reconnect_slot_key(&context);
    mutations.create(&key, &claim).await.expect("mutation");
    mutations.create(&slot_key, &claim).await.expect("slot");
    let service = service(store.clone(), mutations.clone());

    let started = service
        .reconnect(&context, request, resolved_reconnect())
        .await
        .expect("known capsule recovery");

    assert!(!started.replay);
    let stored = mutations.load(&key).await.expect("load").expect("claim");
    assert_eq!(
        stored.claim.cleanup,
        Some(ConsentCapsuleCleanup {
            capsule_ref: Some("b".repeat(43)),
            not_before: 1_600,
        })
    );
}

#[tokio::test]
async fn another_reconnect_cannot_steal_an_unproved_reservation() {
    let store = common::MemoryStore::new();
    store.connections.insert(connection(), 4);
    let mutations = InMemoryConsentMutations::new();
    let context = context();
    let first_request = reconnect_request(RECONNECT_REQUEST_ID, 4);
    let (_, mut first) = reconnect_claim(
        &context,
        RECONNECT_REQUEST_ID,
        &first_request,
        ConsentMutationPhase::OutcomeUnknown,
    );
    first.capsule = Some(ConsentCapsulePreparation::Opening { expires_at: 1_600 });
    let slot_key = reconnect_slot_key(&context);
    mutations.create(&slot_key, &first).await.expect("slot");
    let service = service(store.clone(), mutations.clone());
    let other_id = "00000000-0000-4000-8000-0000000000a3";

    let error = service
        .reconnect(&context, reconnect_request(other_id, 4), resolved_reconnect())
        .await
        .expect_err("reservation is held");

    assert!(matches!(error, ConsentError::AttemptInProgress));
    let held = mutations.load(&slot_key).await.expect("load").expect("slot");
    assert_eq!(held.claim.command_id, first.command_id);
    assert!(!store.attempts.contains(&stable_id(
        &mutation_key(&context, ConsentAction::Reconnect, other_id),
        b"connector.authorization_attempt.v1"
    )));
}

#[tokio::test]
async fn a_released_reservation_can_be_claimed_by_a_new_reconnect() {
    let store = common::MemoryStore::new();
    store.connections.insert(connection(), 4);
    let mutations = InMemoryConsentMutations::new();
    let context = context();
    let first_request = reconnect_request(RECONNECT_REQUEST_ID, 4);
    let (_, mut first) = reconnect_claim(
        &context,
        RECONNECT_REQUEST_ID,
        &first_request,
        ConsentMutationPhase::OutcomeUnknown,
    );
    first.released = true;
    first.cleanup = Some(ConsentCapsuleCleanup {
        capsule_ref: Some("b".repeat(43)),
        not_before: 1_600,
    });
    let slot_key = reconnect_slot_key(&context);
    mutations.create(&slot_key, &first).await.expect("slot");
    let service = service(store.clone(), mutations.clone());
    let other_id = "00000000-0000-4000-8000-0000000000a4";

    let started = service
        .reconnect(&context, reconnect_request(other_id, 4), resolved_reconnect())
        .await
        .expect("released slot");

    assert!(!started.replay);
    assert!(started.consent.redirect.is_set());
    let other_key = mutation_key(&context, ConsentAction::Reconnect, other_id);
    assert!(
        store
            .attempts
            .contains(&stable_id(&other_key, b"connector.authorization_attempt.v1"))
    );
}
