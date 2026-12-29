mod completions_tests;
mod history;
mod managed;
mod managed_turn_tests;
mod plan;
mod provider_wire;
mod rows_tests;
mod sender_journal_tests;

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
        Endpoint, OpenAiResponsesValidator,
        tests::{fixture_approval, local_probe, local_tls_fixture, validator_registration},
    },
};
use super::*;
use crate::provider_connection::{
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
    managed_session(None, Endpoint::OpenAi).await;
}

#[tokio::test]
async fn ready_assignment_resolves_membership_until_launch_withdrawal() {
    Box::pin(run_managed_session(
        None,
        Endpoint::OpenAi,
        Check::AssignedBinding(managed::EndBinding::Launch),
    ))
    .await;
}

#[tokio::test]
async fn ready_assignment_ends_on_primary_approval_loss() {
    Box::pin(run_managed_session(
        None,
        Endpoint::OpenAi,
        Check::AssignedBinding(managed::EndBinding::Approval),
    ))
    .await;
}

#[tokio::test]
async fn ready_assignment_checks_live_inventory_before_owner_cleanup() {
    Box::pin(run_managed_session(
        None,
        Endpoint::OpenAi,
        Check::AssignedBinding(managed::EndBinding::Assignment),
    ))
    .await;
}

#[tokio::test]
async fn ready_assignment_expires_while_authority_remains_live() {
    Box::pin(run_managed_session(
        None,
        Endpoint::OpenAi,
        Check::AssignedBinding(managed::EndBinding::Expiry),
    ))
    .await;
}

#[tokio::test]
async fn ready_supervision_survives_concurrent_authorized_append() {
    Box::pin(run_managed_session(
        None,
        Endpoint::OpenAi,
        Check::AssignedBinding(managed::EndBinding::Progress),
    ))
    .await;
}

#[tokio::test]
async fn ready_assignment_stops_at_the_published_revision() {
    Box::pin(run_managed_session(
        None,
        Endpoint::OpenAi,
        Check::AssignedBinding(managed::EndBinding::Stop),
    ))
    .await;
}

#[tokio::test]
async fn verified_ready_identity_publishes_and_revokes_a_team_session_binding() {
    Box::pin(run_managed_session(None, Endpoint::OpenAi, Check::TeamPublication)).await;
}

#[tokio::test]
async fn managed_session_bedrock_converse_uses_validated_custody_and_records_completion() {
    managed_session(None, Endpoint::BedrockEast).await;
}

#[tokio::test]
async fn managed_session_bedrock_invoke_model_uses_validated_custody_and_records_completion() {
    managed_session(None, Endpoint::BedrockEastInvokeModel).await;
}

#[tokio::test]
async fn managed_session_anthropic_messages_uses_validated_x_api_key_custody_and_records_completion() {
    managed_session(None, Endpoint::AnthropicMessages).await;
}

#[tokio::test]
async fn managed_session_chat_completions_uses_validated_custody_and_records_completion() {
    managed_session(None, Endpoint::OpenAiChatCompletions).await;
}

#[tokio::test]
async fn managed_session_gemini_uses_validated_x_goog_api_key_custody_and_records_completion() {
    managed_session(None, Endpoint::GoogleGemini).await;
}

#[tokio::test]
async fn a_disconnect_during_a_streaming_reply_keeps_it_out_of_the_session() {
    for endpoint in [
        Endpoint::OpenAi,
        Endpoint::OpenAiChatCompletions,
        Endpoint::AnthropicMessages,
    ] {
        Box::pin(run_managed_session(None, endpoint, Check::DisconnectDuringReply)).await;
    }
}

#[tokio::test]
async fn a_disconnect_during_a_finite_reply_keeps_it_out_of_the_session() {
    for endpoint in [
        Endpoint::GoogleGemini,
        Endpoint::BedrockEast,
        Endpoint::BedrockEastInvokeModel,
    ] {
        Box::pin(run_managed_session(None, endpoint, Check::DisconnectDuringReply)).await;
    }
}

#[tokio::test]
async fn a_disconnect_before_confirmation_stops_the_retained_reply_from_being_replayed() {
    Box::pin(run_managed_session(
        None,
        Endpoint::AnthropicMessages,
        Check::DisconnectBeforeConfirmation,
    ))
    .await;
}

#[tokio::test]
async fn a_credential_store_outage_keeps_the_finished_reply_for_recovery() {
    Box::pin(run_managed_session(
        None,
        Endpoint::AnthropicMessages,
        Check::OutageBeforeConfirmation,
    ))
    .await;
}

#[tokio::test]
async fn a_connection_revoked_during_authority_outage_keeps_the_reply_out_of_the_session() {
    Box::pin(run_managed_session(
        None,
        Endpoint::AnthropicMessages,
        Check::RevocationDuringOutage,
    ))
    .await;
}

#[tokio::test]
async fn a_connection_revoked_while_authority_is_unavailable_keeps_the_retained_reply_out() {
    Box::pin(run_managed_session(
        None,
        Endpoint::AnthropicMessages,
        Check::RevocationWhileAuthorityUnavailable,
    ))
    .await;
}

#[test]
fn session_route_refuses_unreviewed_google_protocols_before_grant_issuance() {
    let public = crate::provider_connection::google::BASE_URL;
    let vertex =
        "https://us-central1-aiplatform.googleapis.com/v1/projects/acme-models/locations/us-central1/publishers/google";
    for (protocol, protocol_name, provider, base_url, admitted) in [
        (
            v1alpha1::ProviderProtocol::GeminiGenerateContent,
            "PROVIDER_PROTOCOL_GEMINI_GENERATE_CONTENT",
            "google-gemini",
            public,
            true,
        ),
        (
            v1alpha1::ProviderProtocol::GeminiGenerateContent,
            "PROVIDER_PROTOCOL_GEMINI_GENERATE_CONTENT",
            "google-gemini",
            vertex,
            false,
        ),
        (
            v1alpha1::ProviderProtocol::GoogleGenerateContent,
            "PROVIDER_PROTOCOL_GOOGLE_GENERATE_CONTENT",
            "google",
            public,
            false,
        ),
        (
            v1alpha1::ProviderProtocol::GoogleGenerateContent,
            "PROVIDER_PROTOCOL_GOOGLE_GENERATE_CONTENT",
            "google",
            vertex,
            false,
        ),
        (
            v1alpha1::ProviderProtocol::GoogleRawPredict,
            "PROVIDER_PROTOCOL_GOOGLE_RAW_PREDICT",
            "google",
            public,
            false,
        ),
    ] {
        let mut registration = crate::test_registration::registration();
        let mut configuration = registration.configuration.take().unwrap();
        configuration.provider = MessageField::some(
            trogonai_proto::model_access::provider_connections::v1alpha1::ProviderId {
                value: provider.to_owned(),
            },
        );
        configuration.endpoint = MessageField::some(
            trogonai_proto::model_access::provider_connections::v1alpha1::ProviderEndpoint {
                endpoint: Some(
                    trogonai_proto::model_access::provider_connections::v1alpha1::provider_endpoint::Endpoint::Network(
                        Box::new(
                            trogonai_proto::model_access::provider_connections::v1alpha1::NetworkEndpoint {
                                base_url: base_url.to_owned(),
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
        let matched = match_route("node_1", &route, &state);
        if admitted {
            assert!(matched.is_ok(), "{protocol_name} {base_url}");
        } else {
            assert!(
                matches!(matched, Err(SessionRouteError::Route)),
                "{protocol_name} {base_url}"
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires the official durable-bound-embed component and its provenance"]
async fn managed_session_delivers_through_bound_guest() {
    let guest = measured_guest();
    managed_session(Some(guest.clone()), Endpoint::BedrockEast).await;
    managed_session(Some(guest), Endpoint::OpenAi).await;
}

fn measured_guest() -> Arc<ManagedComponent> {
    // Share only the immutable compiled release. Each attempt creates its
    // own store, admission leases and signed launch.
    static GUEST: std::sync::LazyLock<Arc<ManagedComponent>> = std::sync::LazyLock::new(|| {
        let path = crate::guest_artifacts::required_component("trogonai-durable-bound-embed.wasm");
        let engine = trogonai_harness_wasmtime_host::engine().unwrap();
        let bytes = std::fs::read(path).unwrap();
        assert!(ManagedComponent::compile(&engine, &bytes, ContentHash::of(b"other release")).is_err());
        Arc::new(ManagedComponent::compile(&engine, &bytes, ContentHash::of(&bytes)).unwrap())
    });
    GUEST.clone()
}

enum StartedDigest {
    Original,
    Mismatch,
}

/// What happens in an activated Session before its connection is revoked for good.
enum Check<'a> {
    AssignedBinding(managed::EndBinding),
    ReadyOwner(managed::ReadyOwner),
    SupervisorLoss(&'a managed::Broker, StartedDigest),
    ApprovedTurn(&'a managed::Broker),
    ReadyPair(Option<&'a managed::Broker>),
    ReadyPairOwnedPeer(&'a managed::Broker),
    ReadyPairPreissued(&'a managed::Broker, managed::Stop),
    ReadyPairJoinedRpc(&'a managed::Broker, managed::JoinedRpc),
    TeamPublication,
    Lifecycle,
    DisconnectDuringReply,
    DisconnectBeforeConfirmation,
    OutageBeforeConfirmation,
    RevocationDuringOutage,
    RevocationWhileAuthorityUnavailable,
}

async fn managed_session(guest: Option<Arc<ManagedComponent>>, endpoint: Endpoint) {
    Box::pin(run_managed_session(guest, endpoint, Check::Lifecycle)).await;
}

async fn run_managed_session(guest: Option<Arc<ManagedComponent>>, endpoint: Endpoint, check: Check<'_>) {
    let row = provider_wire::ProviderWire(endpoint);
    let (model, host) = (row.model(), row.host());
    let server;
    let (js, custody_client, account_id) = match &check {
        Check::SupervisorLoss(broker, _)
        | Check::ApprovedTurn(broker)
        | Check::ReadyPair(Some(broker))
        | Check::ReadyPairOwnedPeer(broker)
        | Check::ReadyPairPreissued(broker, _)
        | Check::ReadyPairJoinedRpc(broker, _) => (
            async_nats::jetstream::new(broker.service().await),
            broker.service().await,
            broker.account_id.clone(),
        ),
        _ => {
            server = JetStreamTestServer::start_with_atomic_batches().await;
            (
                server.jetstream().await,
                server.client().await,
                KeyPair::new_account().public_key(),
            )
        }
    };
    let tenant = TenantAccount::parse(&account_id).unwrap();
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
    let reference = "A".repeat(43);
    let registration = validator_registration(endpoint, &reference);
    let project = &registration.configuration.parent.value;
    let connection = ProviderConnectionId::try_from(registration.id.as_option().unwrap()).unwrap();
    let binding = &registration.initial_binding;
    let custody = SessionCustody::for_host(custody_client, &tenant, project, host).await;
    let credential = &custody.key;
    let revision = management
        .register(&tenant, CommandId::new(Uuid::new_v4()), register_command(&registration))
        .await
        .unwrap();
    let version = custody.version;
    let route: ResolvedModelRoute = serde_json::from_value(serde_json::json!({
        "providerModel":{"value":model},
        "protocol":row.protocol(),
        "catalogPin":registration.configuration.allowed_models[0].catalog_pin.as_option().unwrap(),
        "connectionId":registration.id.as_option().unwrap(),
        "connectionConfigurationDigest":registration.configuration_digest.as_option().unwrap(),
        "credentialBindingId":binding.id.as_option().unwrap(),
        "credentialConfigurationDigest":binding.configuration_digest.as_option().unwrap()
    }))
    .unwrap();
    let provider = ProviderConnectionHistory::new(js.get_stream(stream).await.unwrap(), prefix).unwrap();
    let broker = match &check {
        Check::SupervisorLoss(broker, _)
        | Check::ApprovedTurn(broker)
        | Check::ReadyPairJoinedRpc(broker, _)
        | Check::ReadyPairPreissued(broker, _) => {
            js.create_stream(approval_stream_config(&tenant)).await.unwrap();
            Some(*broker)
        }
        _ => None,
    };
    let (mut session, mut routes) = managed::ManagedSession::start_named(
        &js,
        &tenant,
        project,
        route.clone(),
        provider,
        ("session", "agent", broker),
        guest,
    )
    .await;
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
    let validator = OpenAiResponsesValidator::new(
        management.clone(),
        routes.stores.receipts.clone(),
        custody.validator(ModelCredentialMappings::new([mapping]).unwrap()),
        fixture_approval(endpoint),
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
        "base_url":endpoint.base_url(),"credential_owner":project,"credential_id":credential.credential_id().to_string()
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
    // Another reviewed API needs its own registration, validation and grant.
    for other in provider_wire::REVIEWED.into_iter().chain([Endpoint::OpenAi]) {
        if other != endpoint {
            let mut route = route.clone();
            route.protocol = Some(provider_wire::ProviderWire(other).protocol().into());
            assert!(matches!(
                routes.check_binding(project, &route).await,
                Err(SessionRouteError::Route)
            ));
        }
    }
    session.history.write_turns(&row.model_name()).await;
    let revoke = Box::pin(async {
        management
            .revoke(
                &tenant,
                CommandId::new(Uuid::new_v4()),
                activated,
                RevokeProviderConnection::new(connection),
            )
            .await
            .unwrap();
    });
    match check {
        Check::SupervisorLoss(broker, digest) => {
            let mut routes = Arc::try_unwrap(routes).ok().unwrap();
            Box::pin(session.check_supervisor_loss(broker, &mut routes, matches!(digest, StartedDigest::Original)))
                .await;
            revoke.await;
            custody.shutdown().await;
            return;
        }
        Check::ApprovedTurn(broker) => {
            Box::pin(session.check_approved_turn(&routes, &custody, model, broker)).await;
            revoke.await;
        }
        Check::ReadyPair(broker) => {
            Box::pin(session.check_ready_pair(&routes, model, route, broker)).await;
            revoke.await;
        }
        Check::ReadyPairOwnedPeer(broker) => {
            Box::pin(session.check_ready_pair_owned_peer(&routes, model, route, broker)).await;
            revoke.await;
        }
        Check::ReadyPairPreissued(broker, stop) => {
            Box::pin(session.check_ready_pair_preissued(&routes, model, route, broker, stop)).await;
            revoke.await;
        }
        Check::ReadyPairJoinedRpc(broker, case) => {
            Box::pin(session.check_ready_pair_joined_rpc(&routes, &custody, model, route.clone(), broker, case)).await;
            if matches!(case, managed::JoinedRpc::BrokerStall) {
                // Reconnecting does not renew the original registry lease.
                // Check the provider separately since this Session can no
                // longer authorize even the read needed for cancellation.
                assert!(matches!(
                    session.verify(&routes).await,
                    Err(SessionRouteError::Unavailable)
                ));
                routes.check_binding(project, &route).await.unwrap();
                revoke.await;
                assert!(matches!(
                    routes.check_binding(project, &route).await,
                    Err(SessionRouteError::Route)
                ));
                custody.shutdown().await;
                return;
            }
            revoke.await;
        }
        Check::ReadyOwner(case) => {
            session.check_ready_owner(&routes, model, case).await;
            revoke.await;
        }
        Check::AssignedBinding(end) => {
            session.check_assigned_binding(&routes, model, end).await;
            revoke.await;
        }
        Check::TeamPublication => {
            session.check_team_publication(&routes).await;
            revoke.await;
        }
        Check::Lifecycle => session.check_grants(&routes, &custody, model, revoke).await,
        Check::DisconnectDuringReply => {
            session
                .check_disconnect_during_reply(&routes, &custody, model, revoke)
                .await;
        }
        Check::DisconnectBeforeConfirmation => {
            session
                .check_disconnect_before_confirmation(&routes, &custody, model, revoke)
                .await;
        }
        Check::OutageBeforeConfirmation => {
            session.check_outage_before_confirmation(&routes, &custody, model).await;
            revoke.await;
        }
        Check::RevocationDuringOutage => {
            session
                .check_revocation_during_outage(&routes, &custody, model, revoke)
                .await;
        }
        Check::RevocationWhileAuthorityUnavailable => {
            session
                .check_revocation_while_authority_unavailable(&routes, &custody, model, revoke)
                .await;
        }
    }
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
