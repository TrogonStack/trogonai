use async_nats::RequestErrorKind;
use async_nats::jetstream;
use buffa::{Message, MessageField};
use nkeys::{KeyPair, XKey};
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::{
    AuditCorrelationId, CredentialKey, CredentialOwnerId, CredentialVersion, InjectionLocation, RuntimeServiceId,
};
use trogon_decider::Evolve;
use trogon_decider_runtime::CommandId;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secret_store::{InMemorySecretStore, StaticSecretStore};
use trogon_secrets_client::{ReleaseClient, ReleaseClientConfig, RuntimeService, ServiceXkey, TenantAccount};
use trogon_secrets_service::provider_key::enroll_static;
use trogon_secrets_service::{
    AdmissionLimit, CredentialRelease, InMemoryCredentialStates, RecordingReleaseAudit, ReleaseServer,
    StaticTenantOwners, TenantAccount as ServiceTenantAccount, XkeySealer,
};
use trogon_std::SecretString;
use trogon_std::time::{EpochClock, SystemClock};
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::Digest;
use trogonai_model_access_proto::provider_connections::v1alpha1::{
    self, AuthorizationScheme as Scheme, ProviderProtocol as Protocol,
};

use super::*;
use crate::provider_connection::commands::domain::{CredentialBindingId, ProviderConnectionId, Sha256Digest};
use crate::provider_connection::commands::{
    ActivateProviderConnection, ProviderConnectionState, RegisterProviderConnection, RevokeProviderConnection,
    validate_state,
};
use crate::provider_connection::constants::{CUSTODY_STREAM, CUSTODY_SUBJECTS};
use crate::provider_connection::credential_release::{
    ModelCredentialBinding, ModelCredentialMappings, ModelCredentialRelease, ModelCredentialValidation,
};
use crate::provider_connection::custody_inventory::{CustodyEntry, CustodyInventoryError, ProviderCustodyInventory};
use crate::provider_connection::history::ProviderConnectionHistory;
use crate::provider_connection::management::ProviderConnectionManagement;
use crate::provider_connection::tests::{registered_event, registration, revoked_event};
use crate::provider_connection::validation::{ProviderValidationReceipts, tests::publish_fixture_with_pin};

const STREAM: &str = "PROVIDER_CUSTODY_REQUEST_TEST";
const PREFIX: &str = "model-access.events.provider-connections";
pub(in crate::provider_connection) const RUNTIME: &str = "model-access";
pub(in crate::provider_connection) const VALIDATOR: &str = "model-validator";
const REFERENCE: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const BODY: &[u8] = br#"{"model":"gpt-4.1","input":"fixture","stream":true}"#;
const RESPONSE: &[u8] = b"event: response.completed\ndata: {\"type\":\"response.completed\"}\n\n";

#[tokio::test]
async fn custody_inventory_resolves_only_a_reviewed_live_route_with_provisioned_material() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = jetstream::new(server.client().await);
    js.create_stream(jetstream::stream::Config {
        name: CUSTODY_STREAM.to_owned(),
        subjects: vec![CUSTODY_SUBJECTS.to_owned()],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let inventory = ProviderCustodyInventory::open(&js).await.unwrap();
    let resolve = async |tenant: &TenantAccount, registration: &v1alpha1::ProviderConnectionRegistration| {
        let state = pending_state(registration);
        validate_state(state.as_ref()).unwrap();
        inventory.resolve(&pinned_to(tenant, registration), &state).await
    };

    for (provider, protocol, scheme, base_url) in [
        (
            "openai",
            Protocol::OpenaiResponses,
            Scheme::BearerToken,
            "https://api.openai.com/v1",
        ),
        (
            "openai",
            Protocol::OpenaiChatCompletions,
            Scheme::BearerToken,
            "https://api.openai.com/v1",
        ),
        (
            "anthropic",
            Protocol::AnthropicMessages,
            Scheme::XApiKey,
            "https://api.anthropic.com",
        ),
        (
            "google-gemini",
            Protocol::GeminiGenerateContent,
            Scheme::XGoogApiKey,
            "https://generativelanguage.googleapis.com/v1beta",
        ),
        (
            "bedrock",
            Protocol::BedrockConverse,
            Scheme::BearerToken,
            "https://bedrock-runtime.us-east-1.amazonaws.com",
        ),
        (
            "bedrock",
            Protocol::BedrockModelInvoke,
            Scheme::BearerToken,
            "https://bedrock-runtime.us-east-1.amazonaws.com",
        ),
    ] {
        let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
        let reviewed = routed_registration(provider, protocol, scheme, base_url);
        assert!(
            matches!(resolve(&tenant, &reviewed).await, Err(CustodyInventoryError::Denied)),
            "{provider} {protocol:?} without provisioned material"
        );
        inventory
            .publish(
                serde_json::from_value(serde_json::json!({
                    "tenant": tenant.as_str(),
                    "secret_ref": REFERENCE,
                    "parent_node_id": reviewed.configuration.as_option().unwrap().parent.as_option().unwrap().value,
                    "provider_id": provider,
                    "base_url": base_url,
                    "credential_owner": "model-provider-test",
                    "credential_id": uuid::Uuid::new_v4().to_string()
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        resolve(&tenant, &reviewed)
            .await
            .unwrap()
            .verify_pending_binding(
                &pinned_to(&tenant, &reviewed),
                &pending_state(&reviewed),
                &network_uri(&reviewed),
            )
            .unwrap();

        for other in [
            Scheme::BearerToken,
            Scheme::XApiKey,
            Scheme::XGoogApiKey,
            Scheme::HecToken,
            Scheme::CloudflareAiGateway,
        ]
        .into_iter()
        .filter(|other| *other != scheme)
        {
            assert!(
                matches!(
                    resolve(&tenant, &routed_registration(provider, protocol, other, base_url)).await,
                    Err(CustodyInventoryError::Denied)
                ),
                "{provider} {protocol:?} {other:?}"
            );
        }
        for changed in [
            routed_registration(provider, Protocol::GoogleRawPredict, scheme, base_url),
            routed_registration(provider, protocol, scheme, "https://other-provider.example/v1"),
        ] {
            assert!(
                matches!(resolve(&tenant, &changed).await, Err(CustodyInventoryError::Denied)),
                "{provider} {protocol:?} with another protocol or host"
            );
        }

        let revoked = pending_state(&reviewed).evolve(&revoked_event(&reviewed)).unwrap();
        assert!(
            matches!(
                inventory.resolve(&pinned_to(&tenant, &reviewed), &revoked).await,
                Err(CustodyInventoryError::Denied)
            ),
            "{provider} {protocol:?} after revocation"
        );
    }

    drop(server);
}

fn pending_state(registration: &v1alpha1::ProviderConnectionRegistration) -> ProviderConnectionState {
    ProviderConnectionState::default()
        .evolve(&registered_event(registration))
        .unwrap()
}

fn pinned_to(
    tenant: &TenantAccount,
    registration: &v1alpha1::ProviderConnectionRegistration,
) -> ModelCredentialBinding {
    let binding = registration.initial_binding.as_option().unwrap();
    ModelCredentialBinding::new(
        tenant.clone(),
        ProviderConnectionId::try_from(registration.id.as_option().unwrap()).unwrap(),
        CredentialBindingId::try_from(binding.id.as_option().unwrap()).unwrap(),
    )
}

fn network_uri(registration: &v1alpha1::ProviderConnectionRegistration) -> Uri {
    let endpoint = registration.configuration.as_option().unwrap().endpoint.as_option();
    let Some(v1alpha1::provider_endpoint::Endpoint::Network(endpoint)) =
        endpoint.and_then(|endpoint| endpoint.endpoint.as_ref())
    else {
        panic!("fixture must use a network endpoint");
    };
    endpoint.base_url.parse().unwrap()
}

/// The validator receipt, upstream listener and in-memory key backend are
/// fixtures. Management, receipt verification, release and TLS run end to end.
#[tokio::test]
async fn settings_resolve_custody_and_pin_the_validated_key_until_rotation_or_revocation() {
    let (transport, listener, tls) = local_tls_transport().await;
    let approved_uri = transport.approved_uri.clone();
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let registration = stored_registration(&approved_uri);
    let connection = ProviderConnectionId::try_from(registration.id.as_option().unwrap()).unwrap();
    let binding = registration.initial_binding.as_option().unwrap();
    let pinned = ModelCredentialBinding::new(
        tenant.clone(),
        connection.clone(),
        CredentialBindingId::try_from(binding.id.as_option().unwrap()).unwrap(),
    );

    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let client = server.client().await;
    let js = jetstream::new(client.clone());
    let stream = js
        .create_stream(jetstream::stream::Config {
            name: STREAM.to_owned(),
            subjects: vec![format!("{PREFIX}.*.*")],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let history = ProviderConnectionHistory::new(stream, PREFIX).unwrap();
    let management = ProviderConnectionManagement::open(js.clone(), STREAM, PREFIX)
        .await
        .unwrap();
    let register = RegisterProviderConnection::try_from(v1alpha1::RegisterProviderConnection {
        registration: MessageField::some(registration.clone()),
    })
    .unwrap();
    let pending_position = management
        .register(&tenant, CommandId::new(uuid::Uuid::new_v4()), register)
        .await
        .unwrap();
    let pending = management.read(&tenant, &connection).await.unwrap();
    assert_eq!(pending.revision, Some(pending_position));

    let custody = SessionCustody::for_host(client, &tenant, "model-provider-test", PROVIDER_HOST).await;
    let key = &custody.key;
    let audit = &custody.audit;

    js.create_stream(jetstream::stream::Config {
        name: CUSTODY_STREAM.to_owned(),
        subjects: vec![CUSTODY_SUBJECTS.to_owned()],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let inventory = ProviderCustodyInventory::open(&js).await.unwrap();
    assert!(inventory.resolve(&pinned, &pending.state).await.is_err());
    assert!(inventory.export_metadata(&tenant, REFERENCE).await.is_err());
    let configuration = registration.configuration.as_option().unwrap();
    let entry = serde_json::json!({
        "tenant": tenant.as_str(),
        "secret_ref": REFERENCE,
        "parent_node_id": configuration.parent.as_option().unwrap().value,
        "provider_id": configuration.provider.as_option().unwrap().value,
        "base_url": format!("https://{}/v1", approved_uri.authority().unwrap()),
        "credential_owner": key.owner_id().as_str(),
        "credential_id": key.credential_id().to_string(),
    });
    let published = inventory
        .publish(serde_json::from_value::<CustodyEntry>(entry.clone()).unwrap())
        .await
        .unwrap();
    let metadata = inventory.export_metadata(&tenant, REFERENCE).await.unwrap();
    assert_eq!(
        serde_json::to_value(&metadata).unwrap(),
        serde_json::to_value(&published).unwrap()
    );
    assert_eq!(
        serde_json::to_value(metadata).unwrap(),
        serde_json::json!({
            "schema_version": 1,
            "secret_ref": REFERENCE,
            "parent_node_id": entry["parent_node_id"],
            "provider_id": entry["provider_id"],
            "base_url": entry["base_url"],
        }),
    );
    let repeated = inventory
        .publish(serde_json::from_value::<CustodyEntry>(entry.clone()).unwrap())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(repeated).unwrap(),
        serde_json::to_value(published).unwrap()
    );
    let mut reassigned = entry;
    reassigned["credential_id"] = serde_json::json!(uuid::Uuid::new_v4().to_string());
    assert!(
        inventory
            .publish(serde_json::from_value::<CustodyEntry>(reassigned).unwrap())
            .await
            .is_err()
    );
    let another_tenant = ModelCredentialBinding::new(
        TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap(),
        pinned.connection_id().clone(),
        pinned.binding_id().clone(),
    );
    assert!(inventory.resolve(&another_tenant, &pending.state).await.is_err());
    assert!(
        inventory
            .export_metadata(another_tenant.tenant(), REFERENCE)
            .await
            .is_err()
    );
    let mappings = inventory.resolve(&pinned, &pending.state).await.unwrap();
    mappings
        .verify_pending_binding(&pinned, &pending.state, &approved_uri)
        .unwrap();
    let runtime = custody.client();
    let validator = custody.validator(mappings);
    let authorized_probe = validator
        .authorize_versioned_request(
            &pinned,
            &pending.state,
            &approved_uri,
            AuditCorrelationId::new("provider-validation-custody").unwrap(),
            request(&approved_uri),
        )
        .await
        .unwrap();
    let validation_id = publish_fixture_with_pin(
        &js,
        &tenant,
        &registration,
        pending_position,
        authorized_probe.credential_version().unwrap(),
        authorized_probe.credential_digest(),
    )
    .await;
    drop(authorized_probe);
    let receipts = ProviderValidationReceipts::open(&js).await.unwrap();
    let verified = receipts
        .verify(&tenant, &pending.state, pending_position, &validation_id)
        .await
        .unwrap();
    let expires_at = verified.expires_at();
    let activate = ActivateProviderConnection::from_trusted_validation(connection.clone(), verified.into_validation());
    let active_position = management
        .activate(
            &tenant,
            CommandId::new(uuid::Uuid::new_v4()),
            pending_position,
            expires_at,
            activate,
        )
        .await
        .unwrap();

    let (active, committed_receipt) = history.load_active(&tenant, &connection).await.unwrap().unwrap();
    assert_eq!(committed_receipt, validation_id);
    let pin = receipts
        .active_credential_pin(&tenant, &active, &committed_receipt)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pin.version(), custody.version);
    let model_credentials = ModelCredentialRelease::new(inventory.resolve(&pinned, &active).await.unwrap(), runtime);

    let upstream = async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = tls.accept(socket).await.unwrap();
        let (headers, received_body) = read_request(&mut stream, BODY.len()).await;
        assert!(headers.starts_with(b"POST /v1/responses HTTP/1.1\r\n"));
        assert!(received_body.as_slice() == BODY);
        let headers = std::str::from_utf8(&headers).unwrap();
        let authorization = headers.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("authorization").then_some(value.trim_start())
        });
        assert!(
            authorization
                .and_then(|value| value.strip_prefix("Bearer "))
                .is_some_and(|bearer| custody.matches(bearer))
        );
        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            RESPONSE.len(),
        );
        stream.write_all(headers.as_bytes()).await.unwrap();
        stream.write_all(RESPONSE).await.unwrap();
        stream.shutdown().await.unwrap();
    };
    let correlation = AuditCorrelationId::new("provider-turn-custody").unwrap();
    let authorized = model_credentials
        .authorize_pinned_request(
            &pinned,
            &active,
            &approved_uri,
            correlation.clone(),
            request(&approved_uri),
            (pin.version(), pin.credential_digest()),
        )
        .await
        .unwrap();
    let (mut response, ()) = tokio::join!(async { transport.send(authorized).await.unwrap() }, upstream);
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.unwrap() {
        body.extend_from_slice(&chunk);
    }
    assert_eq!(body, RESPONSE);

    let releases = audit.releases();
    let [validated, release] = releases.as_slice() else {
        panic!("validation and inference should each release once");
    };
    assert_eq!(validated.request().runtime_service().as_str(), VALIDATOR);
    let released = release.request();
    assert_eq!(released.tenant().to_string(), tenant.to_string());
    assert_eq!(released.runtime_service().as_str(), RUNTIME);
    assert_eq!(released.correlation_id(), &correlation);
    assert_eq!(released.credential(), key);
    assert_eq!(released.destination().host().as_str(), PROVIDER_HOST);
    assert_eq!(released.destination().port().get(), approved_uri.port_u16().unwrap());
    assert_eq!(
        released.location(),
        &InjectionLocation::header("authorization").unwrap()
    );

    custody.rotate().await;
    assert!(matches!(
        model_credentials
            .authorize_pinned_request(
                &pinned,
                &active,
                &approved_uri,
                AuditCorrelationId::new("provider-turn-after-rotation").unwrap(),
                request(&approved_uri),
                (pin.version(), pin.credential_digest()),
            )
            .await,
        Err(ModelCredentialReleaseError::Custody(_)),
    ));
    assert_eq!(audit.releases().len(), 2);
    assert_eq!(audit.denials().len(), 1);

    management
        .revoke(
            &tenant,
            CommandId::new(uuid::Uuid::new_v4()),
            active_position,
            RevokeProviderConnection::new(connection.clone()),
        )
        .await
        .unwrap();
    let current = history.load(&tenant, &connection).await.unwrap();
    assert!(matches!(
        model_credentials
            .authorize_request(
                &pinned,
                &current,
                &approved_uri,
                AuditCorrelationId::new("provider-turn-after-revoke").unwrap(),
                request(&approved_uri),
            )
            .await,
        Err(ModelCredentialReleaseError::IneligibleBinding)
    ));
    assert_eq!(audit.releases().len(), 2);
    assert_eq!(audit.denials().len(), 1);

    custody.shutdown().await;
}

pub(in crate::provider_connection) struct SessionCustody {
    pub(in crate::provider_connection) key: CredentialKey,
    pub(in crate::provider_connection) version: CredentialVersion,
    pub(in crate::provider_connection) audit: RecordingReleaseAudit,
    expected: Sha256Digest,
    store: InMemorySecretStore,
    nats: async_nats::Client,
    service_xkey: ServiceXkey,
    shutdown: CancellationToken,
    task: AbortOnDropHandle<()>,
}

impl SessionCustody {
    pub(in crate::provider_connection) async fn for_host(
        client: async_nats::Client,
        tenant: &TenantAccount,
        project: &str,
        host: &str,
    ) -> Self {
        let owner = CredentialOwnerId::new(project).unwrap();
        let tenant_account = ServiceTenantAccount::parse(tenant.as_str()).unwrap();
        let store = InMemorySecretStore::default();
        let value = SecretString::new(KeyPair::new_user().public_key()).unwrap();
        let expected = Sha256Digest::of(value.as_str().as_bytes());
        let (key, policies, history) = enroll_static(
            &jetstream::new(client.clone()),
            &store,
            &tenant_account,
            &owner,
            host,
            value,
        )
        .await;
        let version = store.static_version(&key).await.unwrap();
        assert_eq!(version, CredentialVersion::initial());
        let owners = StaticTenantOwners::new().with_owner(tenant_account, owner);
        let seed = SecretString::new(XKey::new().seed().unwrap()).unwrap();
        let sealer = XkeySealer::from_seed(&seed).unwrap();
        let service_xkey = ServiceXkey::from_public_key(&sealer.public_key()).unwrap();
        let audit = RecordingReleaseAudit::new();
        let release = CredentialRelease::new(
            owners,
            policies,
            InMemoryCredentialStates::default(),
            store.clone(),
            audit.clone(),
            sealer,
            SystemClock,
        )
        .with_static_history(history);
        let server = ReleaseServer::new(client.clone(), Arc::new(release), AdmissionLimit::default());
        let shutdown = CancellationToken::new();
        let stop = shutdown.clone();
        let task = AbortOnDropHandle::new(tokio::spawn(async move {
            server.run(stop).await.unwrap();
        }));
        wait_for_release_server(&client, tenant).await;
        Self {
            key,
            version,
            audit,
            expected,
            store,
            nats: client,
            service_xkey,
            shutdown,
            task,
        }
    }

    pub(in crate::provider_connection) fn release_client<C: EpochClock>(
        &self,
        service: &str,
        clock: C,
    ) -> ReleaseClient<async_nats::Client, C> {
        let runtime = RuntimeService::new(&RuntimeServiceId::new(service).unwrap()).unwrap();
        ReleaseClient::new(
            self.nats.clone(),
            clock,
            ReleaseClientConfig::new(runtime, self.service_xkey.clone()),
        )
    }

    pub(in crate::provider_connection) fn client(&self) -> ReleaseClient<async_nats::Client, SystemClock> {
        self.release_client(RUNTIME, SystemClock)
    }

    pub(in crate::provider_connection) fn validator(
        &self,
        mappings: ModelCredentialMappings,
    ) -> ModelCredentialValidation<async_nats::Client, SystemClock> {
        ModelCredentialValidation::new(
            mappings,
            self.release_client(VALIDATOR, SystemClock),
            self.client().config().runtime_service(),
        )
        .unwrap()
    }

    pub(in crate::provider_connection) fn assert_only_validation(&self) {
        let releases = self.audit.releases();
        let [probe] = releases.as_slice() else {
            panic!("expected only the validator release");
        };
        assert_eq!(probe.request().runtime_service().as_str(), VALIDATOR);
        assert_eq!(probe.request().credential(), &self.key);
        assert_eq!(probe.version(), self.version);
        assert!(self.audit.denials().is_empty());
    }

    pub(in crate::provider_connection) fn matches(&self, bearer: &str) -> bool {
        self.expected.is_digest_of(bearer.as_bytes())
    }

    pub(in crate::provider_connection) async fn rotate(&self) {
        let replacement = SecretString::new(KeyPair::new_user().public_key()).unwrap();
        let next = self.store.replace_static_for_test(&self.key, replacement).await;
        assert_eq!(next, self.version.next());
    }

    pub(in crate::provider_connection) async fn shutdown(self) {
        self.shutdown.cancel();
        self.task.await.unwrap();
    }
}

async fn wait_for_release_server(client: &async_nats::Client, tenant: &TenantAccount) {
    let subject = format!("{tenant}.secrets.v1.service.{RUNTIME}.SecretExchangeService.ResolveForRelease");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            // An empty probe is refused before entering the credential release core.
            match client.request(subject.clone(), Default::default()).await {
                Ok(_) => return,
                Err(error) if error.kind() == RequestErrorKind::NoResponders => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(error) => panic!("release server readiness probe failed: {error}"),
            }
        }
    })
    .await
    .expect("release server did not join its queue group");
}

fn stored_registration(uri: &Uri) -> v1alpha1::ProviderConnectionRegistration {
    routed_registration(
        "openai",
        v1alpha1::ProviderProtocol::OpenaiResponses,
        v1alpha1::AuthorizationScheme::BearerToken,
        &format!("https://{}/v1", uri.authority().unwrap()),
    )
}

fn routed_registration(
    provider: &str,
    protocol: v1alpha1::ProviderProtocol,
    scheme: v1alpha1::AuthorizationScheme,
    base_url: &str,
) -> v1alpha1::ProviderConnectionRegistration {
    let mut registration = registration();
    let mut config = registration.configuration.take().unwrap();
    config.provider = MessageField::some(v1alpha1::ProviderId {
        value: provider.to_owned(),
    });
    config.supported_protocols = vec![protocol.into()];
    config.endpoint = MessageField::some(v1alpha1::ProviderEndpoint {
        endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
            v1alpha1::NetworkEndpoint {
                base_url: base_url.to_owned(),
            },
        ))),
    });
    registration.configuration_bytes = config.encode_to_vec();
    registration.configuration_digest = MessageField::some(digest_for(&registration.configuration_bytes));
    registration.configuration = MessageField::some(config);

    let mut binding = registration.initial_binding.take().unwrap();
    let mut config = binding.configuration.take().unwrap();
    config.authentication = Some(
        v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(Box::new(
            v1alpha1::StoredApiKeyAuthentication {
                secret_ref: MessageField::some(v1alpha1::SecretRef {
                    value: REFERENCE.to_owned(),
                }),
                authorization: scheme.into(),
            },
        )),
    );
    binding.configuration_bytes = config.encode_to_vec();
    binding.configuration_digest = MessageField::some(digest_for(&binding.configuration_bytes));
    binding.configuration = MessageField::some(config);
    registration.initial_binding = MessageField::some(binding);
    registration
}

fn digest_for(bytes: &[u8]) -> Digest {
    Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256Digest::of(bytes).as_bytes().to_vec(),
    }
}

fn request(uri: &Uri) -> Request<Vec<u8>> {
    Request::post(uri.clone())
        .header("content-type", "application/json")
        .body(BODY.to_vec())
        .unwrap()
}
