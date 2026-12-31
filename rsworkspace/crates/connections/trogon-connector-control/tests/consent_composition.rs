#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod common;

use std::str::FromStr as _;

use buffa::Message as _;
use common::*;
use trogon_connector_control::authorization_attempts::{
    AttemptStore, ConsentAction, ConsentContext, ConsentMutationClaim, ConsentMutationPhase, ConsentMutationStore,
    ConsentService, InMemoryConsentMutations,
};
use trogon_connector_control::connection_control::{ConnectionConsentApi, ConnectionControlError};
use trogon_connector_control::consent_control::ConsentControl;
use trogon_connector_control::consent_redirect::PinnedConsentRedirect;
use trogon_decider_runtime::CommandId;
use trogonai_connections_proto::control::v1alpha1 as control_v1;

type TestConsentControl = ConsentControl<
    common::MemoryStore,
    TestCustody,
    InMemoryConsentMutations,
    AllowAll,
    PinnedConsentRedirect<
        FixtureCatalog,
        trogon_connector_control::consent_redirect::PinnedAuthorizationMetadata,
        TestSigner,
    >,
    trogon_connector_control::consent_control::TrustedConsentResolver<
        FixtureCatalog,
        common::MemoryStore,
        FixtureTrust,
        trogon_connector_control::consent_redirect::PinnedAuthorizationMetadata,
    >,
>;

fn control(store: common::MemoryStore, mutations: InMemoryConsentMutations, principal: &str) -> TestConsentControl {
    let catalog = FixtureCatalog::with_release_app();
    let redirect = PinnedConsentRedirect::new(catalog.clone(), metadata(), TestSigner);
    let resolver = resolver(
        catalog,
        store.clone(),
        FixtureTrust {
            context: trusted(principal),
        },
    );
    ConsentControl::new(store, TestCustody, mutations, AllowAll, redirect, resolver).with_clock(|| 1_000)
}

#[tokio::test]
async fn approved_start_connect_returns_a_transient_redirect_and_persists_only_the_receipt() {
    let store = common::MemoryStore::new();
    let mutations = InMemoryConsentMutations::new();
    let control = control(store.clone(), mutations.clone(), PRINCIPAL);
    let context = admin_context(PRINCIPAL);

    let started = control
        .start_connect(context.clone(), start_request(REQUEST_ID))
        .await
        .expect("approved start");

    let redirect = started.consent.redirect.as_option().expect("transient redirect");
    assert!(redirect.authorization_url.starts_with(AUTHORIZE));
    assert!(redirect.authorization_url.contains("code_challenge="));
    assert!(redirect.authorization_url.contains("state=state."));
    assert!(started.consent.status.is_set());

    let key = mutation_key(
        &ConsentContext {
            tenant: TENANT.to_owned(),
            principal: PRINCIPAL.to_owned(),
        },
        ConsentAction::StartConnect,
        REQUEST_ID,
    );
    let stored = mutations.load(&key).await.expect("load").expect("claim");
    assert_eq!(stored.claim.phase, ConsentMutationPhase::Committed);
    let persisted = stored.claim.response.expect("stored response");
    let decoded = control_v1::ConsentStart::decode_from_slice(&persisted).expect("decode response");
    assert!(decoded.redirect.is_unset());
    assert!(!String::from_utf8_lossy(&persisted).contains(AUTHORIZE));
    assert!(!String::from_utf8_lossy(&persisted).contains("state=state."));

    let replay = control
        .start_connect(context.clone(), start_request(REQUEST_ID))
        .await
        .expect("replay");
    assert!(replay.consent.redirect.is_unset());

    let receipt = control
        .get_consent_receipt(
            context,
            control_v1::GetControlRequestRequest {
                parent: parent().into(),
                request_id: control_v1::ControlRequestId {
                    value: REQUEST_ID.to_owned(),
                }
                .into(),
                action: control_v1::ControlAction::StartConnect.into(),
            },
        )
        .await
        .expect("receipt");
    assert_eq!(
        receipt.receipt.as_option().expect("receipt").phase.as_known(),
        Some(control_v1::ControlRequestPhase::Committed)
    );
}

#[tokio::test]
async fn a_wrong_session_has_no_persisted_or_connection_effects() {
    let store = common::MemoryStore::new();
    let mutations = InMemoryConsentMutations::new();
    let control = control(store.clone(), mutations.clone(), "intruder");

    let error = control
        .start_connect(admin_context(PRINCIPAL), start_request(REQUEST_ID))
        .await
        .expect_err("wrong session");

    assert!(matches!(error, ConnectionControlError::PermissionDenied));
    let key = mutation_key(
        &ConsentContext {
            tenant: TENANT.to_owned(),
            principal: PRINCIPAL.to_owned(),
        },
        ConsentAction::StartConnect,
        REQUEST_ID,
    );
    assert!(mutations.load(&key).await.expect("load").is_none());
    assert!(store.connections.is_empty());
    assert!(store.attempts.is_empty());
}

#[tokio::test]
async fn an_app_without_the_pinned_environment_callback_has_no_effects() {
    let store = common::MemoryStore::new();
    let mutations = InMemoryConsentMutations::new();
    let catalog = FixtureCatalog::with_release_app();
    let metadata = trogon_connector_control::consent_redirect::PinnedAuthorizationMetadata::new(
        "prod",
        [(app_ref(), "https://console.example.invalid/other-callback".to_owned())],
    )
    .expect("metadata");
    let redirect = PinnedConsentRedirect::new(catalog.clone(), metadata.clone(), TestSigner);
    let resolver = trogon_connector_control::consent_control::TrustedConsentResolver::new(
        catalog,
        store.clone(),
        FixtureTrust {
            context: trusted(PRINCIPAL),
        },
        metadata,
    );
    let control = ConsentControl::new(
        store.clone(),
        TestCustody,
        mutations.clone(),
        AllowAll,
        redirect,
        resolver,
    )
    .with_clock(|| 1_000);

    let error = control
        .start_connect(admin_context(PRINCIPAL), start_request(REQUEST_ID))
        .await
        .expect_err("unregistered callback");

    assert!(matches!(error, ConnectionControlError::ResourceNotAvailable));
    assert!(store.connections.is_empty());
    assert!(store.attempts.is_empty());
    assert!(
        mutations
            .load(&mutation_key(
                &ConsentContext {
                    tenant: TENANT.to_owned(),
                    principal: PRINCIPAL.to_owned(),
                },
                ConsentAction::StartConnect,
                REQUEST_ID,
            ))
            .await
            .expect("load")
            .is_none()
    );
}

#[tokio::test]
async fn approved_reconnect_uses_the_committed_connection_and_keeps_the_redirect_transient() {
    let store = common::MemoryStore::new();
    store.connections.insert(connection(), 4);
    let mutations = InMemoryConsentMutations::new();
    let control = control(store.clone(), mutations.clone(), PRINCIPAL);
    let context = admin_context(PRINCIPAL);

    let started = control
        .reconnect(context.clone(), reconnect_request(RECONNECT_REQUEST_ID, 4))
        .await
        .expect("approved reconnect");

    let redirect = started.consent.redirect.as_option().expect("transient redirect");
    assert!(redirect.authorization_url.starts_with(AUTHORIZE));
    let status = started.consent.status.as_option().expect("status");
    let attempt_id = status
        .resource
        .as_option()
        .and_then(|resource| resource.attempt_id.as_option())
        .map(|id| id.value.clone())
        .expect("attempt id");
    let (attempt, _) = store
        .attempts
        .load_attempt(&parent(), &attempt_id)
        .await
        .expect("load attempt");
    let attempt = attempt.present().expect("attempt");
    let reconnect = attempt
        .target
        .as_option()
        .and_then(|target| target.reconnect.as_option())
        .expect("reconnect pin");
    assert_eq!(reconnect.expected_authorization_generation, 7);

    let key = mutation_key(
        &ConsentContext {
            tenant: TENANT.to_owned(),
            principal: PRINCIPAL.to_owned(),
        },
        ConsentAction::Reconnect,
        RECONNECT_REQUEST_ID,
    );
    let stored = mutations.load(&key).await.expect("load").expect("claim");
    let persisted = stored.claim.response.expect("stored response");
    assert!(!String::from_utf8_lossy(&persisted).contains(AUTHORIZE));
    assert!(!String::from_utf8_lossy(&persisted).contains("state=state."));

    let replay = control
        .reconnect(context, reconnect_request(RECONNECT_REQUEST_ID, 4))
        .await
        .expect("replay");
    assert!(replay.consent.redirect.is_unset());
}

#[tokio::test]
async fn consent_receipts_expose_accepted_and_uncertain_phases_before_attempt_genesis() {
    let store = common::MemoryStore::new();
    let mutations = InMemoryConsentMutations::new();
    let service =
        ConsentService::new(store, TestCustody, mutations.clone(), AllowAll, TestRedirect).with_clock(|| 1_000);
    let context = ConsentContext {
        tenant: TENANT.to_owned(),
        principal: PRINCIPAL.to_owned(),
    };
    let key = mutation_key(&context, ConsentAction::StartConnect, REQUEST_ID);
    let command_id = CommandId::derive(
        &CommandId::from_str(REQUEST_ID).expect("uuid").as_uuid(),
        key.storage_key().as_bytes(),
    );
    let claim = ConsentMutationClaim::new(
        ConsentAction::StartConnect,
        PROJECT.to_owned(),
        "attempt".to_owned(),
        Some(CONNECTION.to_owned()),
        [0; 32],
        command_id.to_string(),
        1_000,
    );
    assert!(matches!(
        mutations.create(&key, &claim).await.expect("create"),
        trogon_connector_control::authorization_attempts::ConsentMutationCreate::Created(1)
    ));

    let accepted = service
        .get_consent_receipt(&context, ConsentAction::StartConnect, &parent(), REQUEST_ID)
        .await
        .expect("receipt")
        .expect("pending receipt");
    assert_eq!(
        accepted.phase.as_known(),
        Some(control_v1::ControlRequestPhase::Accepted)
    );
    assert_eq!(
        accepted
            .connection
            .as_option()
            .and_then(|connection| connection.connection_id.as_option())
            .map(|id| id.value.as_str()),
        Some(CONNECTION)
    );

    let mut unknown = claim.clone();
    unknown.phase = ConsentMutationPhase::OutcomeUnknown;
    assert!(
        mutations
            .compare_and_swap(&key, 1, &unknown)
            .await
            .expect("mark unknown")
    );
    let uncertain = service
        .get_consent_receipt(&context, ConsentAction::StartConnect, &parent(), REQUEST_ID)
        .await
        .expect("receipt")
        .expect("uncertain receipt");
    assert_eq!(
        uncertain.phase.as_known(),
        Some(control_v1::ControlRequestPhase::OutcomeUnknown)
    );
}

#[tokio::test]
async fn pinned_metadata_rejects_unknown_apps_and_duplicate_callback_pins() {
    let duplicate = trogon_connector_control::consent_redirect::PinnedAuthorizationMetadata::new(
        "prod",
        [(app_ref(), CALLBACK.to_owned()), (app_ref(), CALLBACK.to_owned())],
    );
    assert!(duplicate.is_err());

    let metadata = metadata();
    let unknown = trogon_connector_control::consent_redirect::AuthorizationMetadataSource::authorization_metadata(
        &metadata,
        &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProviderAppRef {
            provider_app_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProviderAppId {
                value: "unknown".to_owned(),
            }
            .into(),
            resource_parent: app_parent().into(),
        },
    )
    .await;
    assert!(unknown.is_err());
}
