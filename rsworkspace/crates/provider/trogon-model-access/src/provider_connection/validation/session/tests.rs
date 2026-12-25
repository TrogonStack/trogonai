mod completions_tests;
mod history;
mod managed;
mod plan;

use std::sync::Arc;

use async_nats::jetstream::stream::Config;
use buffa::{EnumValue, Message, MessageField};
use nkeys::KeyPair;
use sha2::{Digest as _, Sha256};
use trogon_decider::Evolve;
use trogon_decider_runtime::CommandId;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_harness_types::ContentHash;
use trogonai_harness_wasmtime_host::headless::ManagedComponent;
use uuid::Uuid;

use super::super::{
    PROVIDER_VALIDATION_STREAM, PROVIDER_VALIDATION_SUBJECTS,
    issuer::{
        OpenAiResponsesValidator,
        tests::{BEDROCK_HOST, invoke_model_registration, local_probe, local_tls_fixture, validator_registration},
    },
};
use super::*;
use crate::provider_connection::{
    anthropic,
    commands::{ActivateProviderConnection, RevokeProviderConnection},
    constants::{CUSTODY_STREAM, CUSTODY_SUBJECTS},
    credential_release::{ModelCredentialMapping, credential_digest},
    management::ProviderConnectionManagement,
    tests::{activated_event, register_command},
    transport::tests::custody_tests::SessionCustody,
};

/// How long fixture authority lasts unless a test withdraws or expires it.
///
/// One lease covers a whole scenario. A lifetime near the scenario's own duration expires between
/// steps on a loaded host, and the product then correctly refuses the rest of the scenario.
const AUTHORITY_LIFETIME: Duration = Duration::from_secs(60 * 60);

#[tokio::test]
async fn managed_session_requires_signed_ready_and_live_provider_authority() {
    managed_session(None, "gpt-4.1-2025-04-14").await;
}

#[tokio::test]
async fn managed_session_bedrock_converse_uses_validated_custody_and_records_completion() {
    managed_session(None, bedrock::MODEL).await;
}

#[tokio::test]
async fn managed_session_bedrock_invoke_model_uses_validated_custody_and_records_completion() {
    managed_session_over(None, bedrock::MODEL, true).await;
}

#[tokio::test]
async fn managed_session_anthropic_messages_uses_validated_x_api_key_custody() {
    managed_session(None, "claude-sonnet-4-5-20250929").await;
}

#[test]
fn session_route_refuses_unreviewed_google_protocols_before_grant_issuance() {
    for (protocol, protocol_name) in [
        (
            v1alpha1::ProviderProtocol::GoogleGenerateContent,
            "PROVIDER_PROTOCOL_GOOGLE_GENERATE_CONTENT",
        ),
        (
            v1alpha1::ProviderProtocol::GoogleRawPredict,
            "PROVIDER_PROTOCOL_GOOGLE_RAW_PREDICT",
        ),
    ] {
        let mut registration = crate::test_registration::registration();
        let mut configuration = registration.configuration.take().unwrap();
        configuration.provider = MessageField::some(
            trogonai_proto::model_access::provider_connections::v1alpha1::ProviderId {
                value: "google".to_owned(),
            },
        );
        configuration.endpoint = MessageField::some(
            trogonai_proto::model_access::provider_connections::v1alpha1::ProviderEndpoint {
                endpoint: Some(
                    trogonai_proto::model_access::provider_connections::v1alpha1::provider_endpoint::Endpoint::Network(
                        Box::new(
                            trogonai_proto::model_access::provider_connections::v1alpha1::NetworkEndpoint {
                                base_url: "https://generativelanguage.googleapis.com/v1beta".to_owned(),
                            },
                        ),
                    ),
                ),
            },
        );
        configuration.allowed_models[0].identifier.get_or_insert_default().value = "gemini-2.5-flash".to_owned();
        configuration.supported_protocols = vec![EnumValue::from(protocol)];
        configuration.provider_subject = MessageField::none();
        registration.configuration_bytes = configuration.encode_to_vec();
        registration.configuration_digest = MessageField::some(trogonai_proto::agents::agents::v1alpha1::Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256Digest::of(&registration.configuration_bytes).as_bytes().to_vec(),
        });
        registration.configuration = MessageField::some(configuration);

        let mut binding = registration.initial_binding.take().unwrap();
        let mut binding_configuration = binding.configuration.take().unwrap();
        let Some(
            trogonai_proto::model_access::provider_connections::v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(
                authentication,
            ),
        ) = binding_configuration.authentication.as_mut()
        else {
            panic!("fixture must use a stored API key");
        };
        authentication.authorization = EnumValue::from(
            trogonai_proto::model_access::provider_connections::v1alpha1::AuthorizationScheme::XGoogApiKey,
        );
        binding.configuration_bytes = binding_configuration.encode_to_vec();
        binding.configuration_digest = MessageField::some(trogonai_proto::agents::agents::v1alpha1::Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256Digest::of(&binding.configuration_bytes).as_bytes().to_vec(),
        });
        binding.configuration = MessageField::some(binding_configuration);
        registration.initial_binding = MessageField::some(binding);

        let pending = ProviderConnectionState::default()
            .evolve(&crate::provider_connection::tests::registered_event(&registration))
            .unwrap();
        let state = pending.evolve(&activated_event(&registration)).unwrap();
        let route: ResolvedModelRoute = serde_json::from_value(serde_json::json!({
            "providerModel":{"value":"gemini-2.5-flash"},
            "protocol":protocol_name,
            "catalogPin":registration.configuration.allowed_models[0].catalog_pin.as_option().unwrap(),
            "connectionId":registration.id.as_option().unwrap(),
            "connectionConfigurationDigest":registration.configuration_digest.as_option().unwrap(),
            "credentialBindingId":registration.initial_binding.as_option().unwrap().id.as_option().unwrap(),
            "credentialConfigurationDigest":registration.initial_binding.as_option().unwrap().configuration_digest.as_option().unwrap()
        }))
        .unwrap();
        assert!(matches!(
            match_route("node_1", &route, &state),
            Err(SessionRouteError::Route)
        ));
    }
}

#[tokio::test]
#[ignore = "requires the official durable-bound-embed component and its provenance"]
async fn managed_session_delivers_through_bound_guest() {
    let path = crate::guest_artifacts::required_component("trogonai-durable-bound-embed.wasm");
    let engine = trogonai_harness_wasmtime_host::engine().unwrap();
    let bytes = std::fs::read(path).unwrap();
    assert!(ManagedComponent::compile(&engine, &bytes, ContentHash::of(b"other release")).is_err());
    let guest = Arc::new(ManagedComponent::compile(&engine, &bytes, ContentHash::of(&bytes)).unwrap());
    managed_session(Some(guest.clone()), bedrock::MODEL).await;
    managed_session(Some(guest), "gpt-4.1-2025-04-14").await;
}

async fn managed_session(guest: Option<Arc<ManagedComponent>>, model: &str) {
    managed_session_over(guest, model, false).await;
}

async fn managed_session_over(guest: Option<Arc<ManagedComponent>>, model: &str, invoke: bool) {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let stream = "MANAGED_SESSION_ROUTE";
    let prefix = "model-access.events.provider-connections";
    for (name, subject) in [
        (stream, format!("{prefix}.*.*")),
        (CUSTODY_STREAM, CUSTODY_SUBJECTS.into()),
        (PRIMARY_INVOCATIONS_STREAM, PRIMARY_INVOCATIONS_SUBJECTS.into()),
        (PRIMARY_COMPLETIONS_STREAM, primary_completion_subjects(&tenant)),
        (PROVIDER_VALIDATION_STREAM, PROVIDER_VALIDATION_SUBJECTS.into()),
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
    let (host, base_url, protocol) = if model == bedrock::MODEL {
        (
            BEDROCK_HOST,
            bedrock::base_url("us-east-1").unwrap(),
            if invoke {
                "PROVIDER_PROTOCOL_BEDROCK_MODEL_INVOKE"
            } else {
                "PROVIDER_PROTOCOL_BEDROCK_CONVERSE"
            },
        )
    } else if model.starts_with("claude-") {
        (
            "api.anthropic.com",
            anthropic::BASE_URL,
            "PROVIDER_PROTOCOL_ANTHROPIC_MESSAGES",
        )
    } else {
        (
            "api.openai.com",
            "https://api.openai.com/v1",
            "PROVIDER_PROTOCOL_OPENAI_RESPONSES",
        )
    };
    let reference = "A".repeat(43);
    let registration = if invoke {
        invoke_model_registration(&reference)
    } else {
        validator_registration(model, &reference)
    };
    let project = &registration.configuration.parent.value;
    let connection = ProviderConnectionId::try_from(registration.id.as_option().unwrap()).unwrap();
    let binding = &registration.initial_binding;
    let custody = SessionCustody::for_host(server.client().await, &tenant, project, host).await;
    let credential = &custody.key;
    let revision = management
        .register(&tenant, CommandId::new(Uuid::new_v4()), register_command(&registration))
        .await
        .unwrap();
    let version = custody.version;
    let route: ResolvedModelRoute = serde_json::from_value(serde_json::json!({
        "providerModel":{"value":model},
        "protocol":protocol,
        "catalogPin":registration.configuration.allowed_models[0].catalog_pin.as_option().unwrap(),
        "connectionId":registration.id.as_option().unwrap(),
        "connectionConfigurationDigest":registration.configuration_digest.as_option().unwrap(),
        "credentialBindingId":binding.id.as_option().unwrap(),
        "credentialConfigurationDigest":binding.configuration_digest.as_option().unwrap()
    }))
    .unwrap();
    let provider = ProviderConnectionHistory::new(js.get_stream(stream).await.unwrap(), prefix).unwrap();
    let (mut session, mut routes) =
        managed::ManagedSession::start(&js, &tenant, project, route.clone(), provider, guest).await;
    session.mark_ready(&routes).await;
    assert!(matches!(session.verify(&routes).await, Err(SessionRouteError::Route)));
    let pending = management.read(&tenant, &connection).await.unwrap();
    // The validator has its own approved mapping. The Model Access inventory is
    // still empty, so activation alone cannot authorize model traffic.
    let pinned = ModelCredentialBinding::new(
        tenant.clone(),
        connection.clone(),
        CredentialBindingId::try_from(binding.id.as_option().unwrap()).unwrap(),
    );
    let mapping = ModelCredentialMapping::new(
        pinned.clone(),
        Sha256Digest::of(&registration.configuration_bytes),
        Sha256Digest::of(&binding.configuration_bytes),
        trogonai_proto::secrets::v1alpha1::SecretRef { id: reference.clone() },
        credential.clone(),
    )
    .unwrap();
    let digest = Sha256Digest::of(b"catalog definition");
    let approved = if invoke {
        ApprovedModel::bedrock_invoke_model("us-east-1", model.into(), "nova-micro".into(), "1".into(), digest)
    } else if model == bedrock::MODEL {
        ApprovedModel::bedrock("us-east-1", model.into(), "nova-micro".into(), "1".into(), digest)
    } else if model.starts_with("claude-") {
        ApprovedModel::anthropic(model.into(), "claude-sonnet".into(), "1".into(), digest)
    } else {
        ApprovedModel::new(model.into(), "gpt-4.1".into(), "1".into(), digest)
    }
    .unwrap();
    let validator = OpenAiResponsesValidator::new(
        management.clone(),
        routes.stores.receipts.clone(),
        custody.validator(ModelCredentialMappings::new([mapping]).unwrap()),
        approved,
    );
    let validation = CommandId::new(Uuid::new_v4());
    let receipt = local_probe(
        &validator,
        &pinned,
        revision,
        Some(validation),
        local_tls_fixture(host).await,
        |bearer| custody.matches(bearer),
    )
    .await;
    drop(validator);
    custody.assert_only_validation();
    let issued = js.get_stream(PROVIDER_VALIDATION_STREAM).await.unwrap();
    assert_eq!(issued.get_info().await.unwrap().state.messages, 1);
    assert!(management.read(&tenant, &connection).await.unwrap() == pending);
    assert!(matches!(session.verify(&routes).await, Err(SessionRouteError::Route)));
    let verified = ProviderValidationReceipts::open(&js)
        .await
        .unwrap()
        .verify(&tenant, &pending.state, revision, &receipt)
        .await
        .unwrap();
    assert_eq!(verified.command_id(), Some(validation));
    let pin = verified.credential_pin().unwrap();
    assert_eq!(pin.version(), version);
    assert_eq!(pin.credential_digest(), &credential_digest(credential));
    let activation = CommandId::new(Uuid::new_v4());
    management
        .activate(
            &tenant,
            activation,
            revision,
            verified.expires_at(),
            ActivateProviderConnection::from_trusted_validation(connection.clone(), verified.into_validation()),
        )
        .await
        .unwrap();
    let activated = ProviderConnectionManagement::open(js.clone(), stream, prefix)
        .await
        .unwrap()
        .recover_activation(&tenant, &connection, activation, revision, &receipt)
        .await
        .unwrap()
        .expect("activation must be confirmable without a second dispatch");
    assert_eq!(
        management.read(&tenant, &connection).await.unwrap().revision,
        Some(activated)
    );
    let history = js.get_stream(stream).await.unwrap();
    assert_eq!(history.get_info().await.unwrap().state.messages, 2);
    custody.assert_only_validation();
    assert!(matches!(
        session.verify(&routes).await,
        Err(SessionRouteError::Credential)
    ));
    routes.stores.inventory.publish(serde_json::from_value(serde_json::json!({
        "tenant":tenant.as_str(),"secret_ref":reference,"parent_node_id":project,"provider_id":registration.configuration.provider.value,
        "base_url":base_url,"credential_owner":project,"credential_id":credential.credential_id().to_string()
    })).unwrap()).await.unwrap();
    session.check_authority(&mut routes).await;
    let routes = Arc::new(routes);
    assert_eq!(
        session.verify(&routes).await.unwrap().credential().unwrap().version(),
        version
    );
    assert!(matches!(
        routes.check_binding("another", &route).await,
        Err(SessionRouteError::Route)
    ));
    for mutation in 0..9 {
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
            7 => {
                other.protocol = Some(
                    // The other Bedrock API needs its own registration, validation and grant.
                    if invoke {
                        ProviderProtocol::BedrockConverse
                    } else if model == bedrock::MODEL {
                        ProviderProtocol::BedrockModelInvoke
                    } else {
                        ProviderProtocol::BedrockConverse
                    }
                    .into(),
                )
            }
            _ => other.connection_id.get_or_insert_default().value = "other".into(),
        }
        assert!(
            routes.check_binding(project, &other).await.is_err(),
            "mutation {mutation}"
        );
    }
    if model.starts_with("claude-") {
        custody.shutdown().await;
        session.history.cancel().await;
        return;
    }
    let name = format!("{}/{model}", registration.configuration.provider.value);
    session.history.write_turns(&name).await;
    session
        .check_grants(&routes, &custody, model, async {
            management
                .revoke(
                    &tenant,
                    CommandId::new(Uuid::new_v4()),
                    activated,
                    RevokeProviderConnection::new(connection),
                )
                .await
                .unwrap();
        })
        .await;
    assert!(matches!(session.verify(&routes).await, Err(SessionRouteError::Route)));
    session.check_changed_evidence(&js, &routes).await;
    custody.shutdown().await;
    session.history.cancel().await;
    assert!(matches!(session.verify(&routes).await, Err(SessionRouteError::Attempt)));
}

enum Reply {
    Bytes(Vec<u8>),
    Missing,
    Unavailable,
    StalledOpen,
    StalledBody,
    Unbounded,
}

struct EvidenceStore {
    tenant: TenantAccount,
    reply: Reply,
}

struct StalledBody;

impl AsyncRead for StalledBody {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Pending
    }
}

impl ReadyEvidenceReader for EvidenceStore {
    type Body = Box<dyn AsyncRead + Send + Unpin>;

    async fn open(
        &self,
        tenant: &TenantAccount,
        key: &SessionKey,
        attempt: &str,
        locator: &wire::StorageLocator,
    ) -> std::io::Result<Option<Self::Body>> {
        if tenant != &self.tenant
            || key.namespace().as_str() != "workspace"
            || key.session_id() != "session"
            || attempt != "attempt"
            || locator.value != "ready-claim"
        {
            return Ok(None);
        }
        match &self.reply {
            Reply::Bytes(bytes) => Ok(Some(Box::new(std::io::Cursor::new(bytes.clone())))),
            Reply::Missing => Ok(None),
            Reply::Unavailable => Err(std::io::ErrorKind::NotConnected.into()),
            Reply::StalledOpen => std::future::pending().await,
            Reply::StalledBody => Ok(Some(Box::new(std::io::Cursor::new(b"original").chain(StalledBody)))),
            Reply::Unbounded => Ok(Some(Box::new(tokio::io::repeat(0)))),
        }
    }
}

fn session_key() -> SessionKey {
    SessionKey::new(NatsToken::new("workspace").unwrap(), "session").unwrap()
}

fn ready_locator() -> wire::StorageLocator {
    wire::StorageLocator {
        value: "ready-claim".into(),
    }
}

#[tokio::test]
async fn evidence_resolution_binds_the_tenant_session_attempt_and_opaque_locator() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let other = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let store = EvidenceStore {
        tenant: tenant.clone(),
        reply: Reply::Bytes(b"original".to_vec()),
    };
    let session = session_key();
    let other_session = SessionKey::new(session.namespace().clone(), "another").unwrap();
    let other_namespace = SessionKey::new(NatsToken::new("another").unwrap(), "session").unwrap();
    let locator = ready_locator();
    let other_locator = wire::StorageLocator {
        value: "another-claim".into(),
    };
    let bytes = read_attestation(
        &store,
        &tenant,
        &session,
        "attempt",
        &locator,
        ATTESTATION_TIMEOUT,
        |bytes| bytes == b"original",
    )
    .await
    .unwrap();
    assert!(bytes == b"original");
    for (account, key, attempt, location) in [
        (&other, &session, "attempt", &locator),
        (&tenant, &other_session, "attempt", &locator),
        (&tenant, &other_namespace, "attempt", &locator),
        (&tenant, &session, "replacement", &locator),
        (&tenant, &session, "attempt", &other_locator),
    ] {
        let result = read_attestation(&store, account, key, attempt, location, ATTESTATION_TIMEOUT, |_| true).await;
        assert!(matches!(result, Err(SessionRouteError::Attestation)));
    }
}

#[tokio::test]
async fn evidence_resolution_requires_original_bytes_and_a_bounded_complete_body() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let original = vec![0; MAX_ATTESTATION_BYTES];
    let digest = Sha256::digest(&original);
    let mut altered = original.clone();
    altered[0] ^= 1;
    for reply in [
        Reply::Missing,
        Reply::Bytes(Vec::new()),
        Reply::Bytes(altered),
        Reply::Bytes(original[1..].to_vec()),
        Reply::Bytes(vec![0; MAX_ATTESTATION_BYTES + 1]),
        Reply::Unbounded,
    ] {
        let store = EvidenceStore {
            tenant: tenant.clone(),
            reply,
        };
        let result = read_attestation(
            &store,
            &tenant,
            &session_key(),
            "attempt",
            &ready_locator(),
            ATTESTATION_TIMEOUT,
            |bytes| {
                assert!((1..=MAX_ATTESTATION_BYTES).contains(&bytes.len()));
                Sha256::digest(bytes) == digest
            },
        )
        .await;
        assert!(matches!(result, Err(SessionRouteError::Attestation)));
    }
    let store = EvidenceStore {
        tenant: tenant.clone(),
        reply: Reply::Bytes(original),
    };
    let read = read_attestation(
        &store,
        &tenant,
        &session_key(),
        "attempt",
        &ready_locator(),
        ATTESTATION_TIMEOUT,
        |bytes| Sha256::digest(bytes) == digest,
    )
    .await
    .unwrap();
    assert_eq!(read.len(), MAX_ATTESTATION_BYTES);
}

#[tokio::test]
async fn evidence_resolution_bounds_open_and_read_and_suppresses_store_failures() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    for reply in [Reply::Unavailable, Reply::StalledOpen, Reply::StalledBody] {
        let store = EvidenceStore {
            tenant: tenant.clone(),
            reply,
        };
        let result = read_attestation(
            &store,
            &tenant,
            &session_key(),
            "attempt",
            &ready_locator(),
            Duration::from_millis(10),
            |_| true,
        )
        .await;
        assert!(matches!(result, Err(SessionRouteError::Unavailable)));
    }
}
