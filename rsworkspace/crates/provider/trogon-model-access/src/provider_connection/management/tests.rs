use std::time::{Duration, UNIX_EPOCH};

use async_nats::jetstream::stream::Config;
use nkeys::KeyPair;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_model_access_proto::provider_connections::state::v1alpha1 as state_v1;
use uuid::Uuid;

use super::*;
use crate::provider_connection::tests::{activation_for, register_command, registration};

const STREAM: &str = "PROVIDER_CONNECTION_MANAGEMENT_TEST";
const PREFIX: &str = "model-access.events.provider-connections";

async fn open(server: &JetStreamTestServer) -> ProviderConnectionManagement {
    ProviderConnectionManagement::open(server.jetstream().await, STREAM, PREFIX)
        .await
        .unwrap()
}

async fn start() -> JetStreamTestServer {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    server
        .jetstream()
        .await
        .create_stream(Config {
            name: STREAM.to_owned(),
            subjects: vec![format!("{PREFIX}.*.*")],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .unwrap();
    server
}

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn command_id(id: u128) -> CommandId {
    CommandId::new(Uuid::from_u128(id))
}

fn valid_deadline() -> SystemTime {
    SystemTime::now() + Duration::from_secs(60)
}

fn lifecycle(snapshot: &ProviderConnectionSnapshot) -> Option<v1alpha1::ProviderConnectionLifecycle> {
    let state_v1::state::State::Present(connection) = snapshot.state.state.as_ref()? else {
        return None;
    };
    connection.lifecycle.as_known()
}

#[tokio::test]
async fn persists_and_recovers_exact_lifecycle_deliveries_after_reopening() {
    let server = start().await;
    let management = open(&server).await;
    let tenant = tenant();
    let registration = registration();
    let register = register_command(&registration);
    let activate = activation_for(&registration);
    let connection = register.stream_id().clone();
    let revoke = RevokeProviderConnection::new(connection.clone());

    assert!(matches!(
        management
            .register_checked(&tenant, command_id(1), register.clone(), std::future::ready(false))
            .await,
        Err(ProviderConnectionManagementError::Denied)
    ));
    let missing = management.read(&tenant, &connection).await.unwrap();
    assert_eq!(missing.revision, None);
    assert_eq!(lifecycle(&missing), None);

    let registered = management
        .register(&tenant, command_id(1), register.clone())
        .await
        .unwrap();
    assert!(matches!(
        management
            .register_checked(&tenant, command_id(1), register.clone(), std::future::ready(false))
            .await,
        Err(ProviderConnectionManagementError::Denied)
    ));
    let pending = management.read(&tenant, &connection).await.unwrap();
    assert_eq!(pending.revision, Some(registered));
    let subject = management.history.subject(&tenant, &connection).unwrap();
    let history = management.read_history(&subject, &connection).await.unwrap();
    let [stored] = history.events.as_slice() else {
        panic!("registration must append exactly one event");
    };
    let scope = format!("provider-connection-transition:{}", subject.as_str());
    assert_eq!(
        stored.event.id,
        CommandId::derive(&command_id(1).as_uuid(), scope.as_bytes()).event_id(0)
    );
    assert_eq!(stored.event.r#type, v1alpha1::ProviderConnectionRegistered::FULL_NAME);
    assert_eq!(
        stored.event.content,
        v1alpha1::ProviderConnectionRegistered {
            registration: buffa::MessageField::some(registration.clone()),
        }
        .encode_to_vec()
    );
    assert_eq!(
        lifecycle(&pending),
        Some(v1alpha1::ProviderConnectionLifecycle::Pending)
    );
    assert!(matches!(
        management.register(&tenant, command_id(2), register.clone()).await,
        Err(ProviderConnectionManagementError::AlreadyRegistered)
    ));

    let mut edited = registration.clone();
    edited.profile = buffa::MessageField::some(v1alpha1::ProviderConnectionProfile {
        display_name: Some("Renamed provider".to_owned()),
        description: None,
    });
    assert!(matches!(
        management
            .register(&tenant, command_id(1), register_command(&edited))
            .await,
        Err(ProviderConnectionManagementError::CommandConflict)
    ));

    let validation_id = activate.validation().validation_id().clone();
    assert!(
        management
            .recover_activation(&tenant, &connection, command_id(2), registered, &validation_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        management
            .activate(&tenant, command_id(2), registered, UNIX_EPOCH, activate.clone())
            .await,
        Err(ProviderConnectionManagementError::ReceiptExpired)
    ));
    assert_eq!(management.read(&tenant, &connection).await.unwrap(), pending);
    let activated = management
        .activate(&tenant, command_id(2), registered, valid_deadline(), activate.clone())
        .await
        .unwrap();
    assert!(activated > registered);
    assert!(matches!(
        management.revoke(&tenant, command_id(4), registered, revoke.clone()).await,
        Err(ProviderConnectionManagementError::RevisionConflict {
            expected: Some(expected),
            actual: Some(actual),
        }) if expected == registered && actual == activated
    ));
    let revoked = management
        .revoke(&tenant, command_id(3), activated, revoke.clone())
        .await
        .unwrap();
    drop(management);

    let reopened = open(&server).await;
    let latest = reopened.read(&tenant, &connection).await.unwrap();
    assert_eq!(latest.revision, Some(revoked));
    assert_eq!(lifecycle(&latest), Some(v1alpha1::ProviderConnectionLifecycle::Revoked));
    assert!(matches!(
        reopened.revoke(&tenant, command_id(4), revoked, revoke.clone()).await,
        Err(ProviderConnectionManagementError::Revoked)
    ));
    assert_eq!(
        reopened.register(&tenant, command_id(1), register).await.unwrap(),
        registered
    );
    assert_eq!(
        reopened
            .activate(&tenant, command_id(2), registered, UNIX_EPOCH, activate)
            .await
            .unwrap(),
        activated
    );
    assert_eq!(
        reopened
            .recover_activation(&tenant, &connection, command_id(2), registered, &validation_id)
            .await
            .unwrap(),
        Some(activated)
    );
    let other_receipt = ProviderValidationId::parse("other-receipt").unwrap();
    assert!(matches!(
        reopened
            .recover_activation(&tenant, &connection, command_id(2), registered, &other_receipt)
            .await,
        Err(ProviderConnectionManagementError::CommandConflict)
    ));
    assert!(matches!(
        reopened
            .recover_activation(&tenant, &connection, command_id(2), activated, &validation_id)
            .await,
        Err(ProviderConnectionManagementError::CommandConflict)
    ));
    assert!(matches!(
        reopened
            .revoke(&tenant, command_id(2), registered, revoke.clone())
            .await,
        Err(ProviderConnectionManagementError::CommandConflict)
    ));
    assert_eq!(
        reopened
            .revoke(&tenant, command_id(3), activated, revoke)
            .await
            .unwrap(),
        revoked
    );
    assert_eq!(reopened.read(&tenant, &connection).await.unwrap(), latest);
}

#[tokio::test]
async fn scopes_event_identity_to_the_tenant_and_serializes_concurrent_transitions() {
    let server = start().await;
    let management = open(&server).await;
    let tenant_a = tenant();
    let tenant_b = tenant();
    let registration = registration();
    let register = register_command(&registration);
    let connection = register.stream_id().clone();
    let a = management
        .register(&tenant_a, command_id(1), register.clone())
        .await
        .unwrap();
    let b = management.register(&tenant_b, command_id(1), register).await.unwrap();
    assert!(b > a);

    let (activation, revocation) = tokio::join!(
        management.activate(
            &tenant_a,
            command_id(2),
            a,
            valid_deadline(),
            activation_for(&registration)
        ),
        management.revoke(
            &tenant_a,
            command_id(3),
            a,
            RevokeProviderConnection::new(connection.clone())
        )
    );
    let (winner, rejected) = match (activation, revocation) {
        (Ok(position), Err(error)) => (position, error),
        (Err(error), Ok(position)) => (position, error),
        other => panic!("exactly one command may append: {other:?}"),
    };
    assert!(matches!(
        rejected,
        ProviderConnectionManagementError::RevisionConflict {
            expected: Some(expected),
            actual: Some(actual),
        } if expected == a && actual == winner
    ));
    assert_eq!(
        management.read(&tenant_a, &connection).await.unwrap().revision,
        Some(winner)
    );
    let unchanged = management.read(&tenant_b, &connection).await.unwrap();
    assert_eq!(unchanged.revision, Some(b));
    assert_eq!(
        lifecycle(&unchanged),
        Some(v1alpha1::ProviderConnectionLifecycle::Pending)
    );
}

#[tokio::test]
async fn lost_authority_blocks_both_revocation_and_confirmation_of_an_existing_delivery() {
    let server = start().await;
    let management = open(&server).await;
    let tenant = tenant();
    let register = register_command(&registration());
    let connection = register.stream_id().clone();
    let revision = management.register(&tenant, command_id(1), register).await.unwrap();
    let revoke = RevokeProviderConnection::new(connection.clone());
    let denied = async |expected| {
        let before = management.read(&tenant, &connection).await.unwrap();
        let result = management
            .revoke_checked(&tenant, command_id(2), expected, revoke.clone(), |observed| {
                assert_eq!(observed, &before.state);
                std::future::ready(false)
            })
            .await;
        assert!(matches!(result, Err(ProviderConnectionManagementError::Denied)));
        assert_eq!(management.read(&tenant, &connection).await.unwrap(), before);
    };
    denied(revision).await;
    let activated = management
        .activate(
            &tenant,
            command_id(3),
            revision,
            valid_deadline(),
            activation_for(&registration()),
        )
        .await
        .unwrap();
    let final_revision = management
        .revoke_checked(&tenant, command_id(2), activated, revoke.clone(), |observed| {
            let Some(state_v1::state::State::Present(record)) = observed.state.as_ref() else {
                panic!("expected an active connection");
            };
            std::future::ready(record.lifecycle.as_known() == Some(v1alpha1::ProviderConnectionLifecycle::Active))
        })
        .await
        .unwrap();
    denied(activated).await;
    assert_eq!(
        management.read(&tenant, &connection).await.unwrap().revision,
        Some(final_revision)
    );
}

#[tokio::test]
async fn activation_rechecks_authority_on_the_dispatch_state_before_append_or_confirmation() {
    let server = start().await;
    let management = open(&server).await;
    let tenant = tenant();
    let registration = registration();
    let register = register_command(&registration);
    let connection = register.stream_id().clone();
    let revision = management.register(&tenant, command_id(1), register).await.unwrap();
    let command = activation_for(&registration);
    let denied = async || {
        let before = management.read(&tenant, &connection).await.unwrap();
        let result = management
            .activate_checked(
                &tenant,
                command_id(2),
                revision,
                valid_deadline(),
                command.clone(),
                |observed| {
                    assert_eq!(observed, &before.state);
                    std::future::ready(false)
                },
            )
            .await;
        assert!(matches!(result, Err(ProviderConnectionManagementError::Denied)));
        assert_eq!(management.read(&tenant, &connection).await.unwrap(), before);
    };
    denied().await;
    let activated = management
        .activate_checked(
            &tenant,
            command_id(2),
            revision,
            valid_deadline(),
            command.clone(),
            |observed| {
                let Some(state_v1::state::State::Present(record)) = observed.state.as_ref() else {
                    panic!("expected a pending connection");
                };
                std::future::ready(
                    record.configuration.parent == registration.configuration.parent
                        && record.lifecycle.as_known() == Some(v1alpha1::ProviderConnectionLifecycle::Pending),
                )
            },
        )
        .await
        .unwrap();
    denied().await;
    assert_eq!(
        management.read(&tenant, &connection).await.unwrap().revision,
        Some(activated)
    );
}
