use async_nats::jetstream::stream::Config;
use nkeys::KeyPair;
use trogon_credential_domain::{CredentialId, CredentialKey, CredentialOwnerId, CredentialVersion};
use trogon_decider_runtime::CommandId;
use trogon_nats::test_support::JetStreamTestServer;
use uuid::Uuid;

use super::super::{issuer::tests::validator_registration, tests::publish_fixture_with_pin};
use super::*;
use crate::provider_connection::{
    commands::{ActivateProviderConnection, RevokeProviderConnection},
    constants::{CUSTODY_STREAM, CUSTODY_SUBJECTS},
    credential_release::credential_digest,
    management::ProviderConnectionManagement,
    tests::register_command,
};

#[tokio::test]
async fn live_route_requires_matching_project_catalog_binding_and_active_credential_receipt() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let stream = "MANAGED_SESSION_ROUTE";
    let prefix = "model-access.events.provider-connections";
    for (name, subject) in [
        (stream, format!("{prefix}.*.*")),
        (CUSTODY_STREAM, CUSTODY_SUBJECTS.into()),
    ] {
        js.create_stream(Config {
            name: name.into(),
            subjects: vec![subject],
            deny_purge: true,
            deny_delete: true,
            allow_atomic_publish: true,
            ..Default::default()
        })
        .await
        .unwrap();
    }
    let management = ProviderConnectionManagement::open(js.clone(), stream, prefix)
        .await
        .unwrap();
    let model = "gpt-4.1-2025-04-14";
    let reference = "A".repeat(43);
    let registration = validator_registration(model, &reference);
    let project = &registration.configuration.parent.value;
    let connection = ProviderConnectionId::try_from(registration.id.as_option().unwrap()).unwrap();
    let binding = &registration.initial_binding;
    let credential = CredentialKey::new(
        CredentialOwnerId::new(project).unwrap(),
        CredentialId::new(Uuid::new_v4().to_string()).unwrap(),
    );
    let revision = management
        .register(&tenant, CommandId::new(Uuid::new_v4()), register_command(&registration))
        .await
        .unwrap();
    let version = CredentialVersion::new(5).unwrap();
    let receipt = publish_fixture_with_pin(
        &js,
        &tenant,
        &registration,
        revision,
        version,
        &credential_digest(&credential),
    )
    .await;
    let routes = SessionRoutes::new(
        tenant.clone(),
        NatsToken::new("workspace").unwrap(),
        ProviderConnectionHistory::new(js.get_stream(stream).await.unwrap(), prefix).unwrap(),
        ProviderValidationReceipts::open(&js).await.unwrap(),
        ProviderCustodyInventory::open(&js).await.unwrap(),
    );
    let route: ResolvedModelRoute = serde_json::from_value(serde_json::json!({
        "providerModel":{"value":model},
        "protocol":"PROVIDER_PROTOCOL_OPENAI_RESPONSES",
        "catalogPin":registration.configuration.allowed_models[0].catalog_pin.as_option().unwrap(),
        "connectionId":registration.id.as_option().unwrap(),
        "connectionConfigurationDigest":registration.configuration_digest.as_option().unwrap(),
        "credentialBindingId":binding.id.as_option().unwrap(),
        "credentialConfigurationDigest":binding.configuration_digest.as_option().unwrap()
    }))
    .unwrap();
    assert!(matches!(
        routes.check_binding(project, &route).await,
        Err(SessionRouteError::Route)
    ));
    let pending = management.read(&tenant, &connection).await.unwrap();
    let verified = routes
        .receipts
        .verify(&tenant, &pending.state, revision, &receipt)
        .await
        .unwrap();
    let activated = management
        .activate(
            &tenant,
            CommandId::new(Uuid::new_v4()),
            revision,
            verified.expires_at(),
            ActivateProviderConnection::from_trusted_validation(connection.clone(), verified.into_validation()),
        )
        .await
        .unwrap();
    assert!(matches!(
        routes.check_binding(project, &route).await,
        Err(SessionRouteError::Credential)
    ));
    routes.inventory.publish(serde_json::from_value(serde_json::json!({
        "tenant":tenant.as_str(),"secret_ref":reference,"parent_node_id":project,"provider_id":"openai",
        "base_url":"https://api.openai.com/v1","credential_owner":project,"credential_id":credential.credential_id().to_string()
    })).unwrap()).await.unwrap();
    assert_eq!(routes.check_binding(project, &route).await.unwrap().version(), version);
    assert!(matches!(
        routes.check_binding("another", &route).await,
        Err(SessionRouteError::Route)
    ));
    for mutation in 0..8 {
        let mut other = route.clone();
        match mutation {
            0 => other.provider_model.get_or_insert_default().value = "gpt-4.1-2025-04-15".into(),
            1 => {
                other
                    .catalog_pin
                    .get_or_insert_default()
                    .definition_digest
                    .get_or_insert_default()
                    .value[0] ^= 1
            }
            2 => other.connection_configuration_digest.get_or_insert_default().value[0] ^= 1,
            3 => other.credential_configuration_digest.get_or_insert_default().value[0] ^= 1,
            4 => other.credential_binding_id.get_or_insert_default().value = "other".into(),
            5 => other.protocol = None,
            6 => other.provider_subject.get_or_insert_default().value = "unexpected".into(),
            _ => other.connection_id.get_or_insert_default().value = "other".into(),
        }
        assert!(
            routes.check_binding(project, &other).await.is_err(),
            "mutation {mutation}"
        );
    }
    management
        .revoke(
            &tenant,
            CommandId::new(Uuid::new_v4()),
            activated,
            RevokeProviderConnection::new(connection),
        )
        .await
        .unwrap();
    assert!(matches!(
        routes.check_binding(project, &route).await,
        Err(SessionRouteError::Route)
    ));
}
