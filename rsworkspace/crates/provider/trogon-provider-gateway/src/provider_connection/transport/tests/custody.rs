use async_nats::RequestErrorKind;
use async_nats::jetstream;
use buffa::{Message, MessageField, MessageName};
use nkeys::{KeyPair, XKey};
use tokio_util::sync::CancellationToken;
use trogon_credential_aggregate::proto::active_state_to_proto;
use trogon_credential_domain::{
    AllowedHosts, AllowedRuntimeServices, AuditCorrelationId, ConfiguredReleasePolicy, CredentialFingerprint,
    CredentialIdentity, CredentialKey, CredentialKind, CredentialOwnerId, CredentialScope, InjectionLocation,
    InjectionLocations, RuntimeReleasePolicy, RuntimeServiceId, SourceKind,
};
use trogon_decider_nats::append_stream;
use trogon_decider_runtime::Event;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secret_store::{InMemorySecretStore, SecretStorePut};
use trogon_secrets_client::{ReleaseClient, ReleaseClientConfig, RuntimeService, ServiceXkey, TenantAccount};
use trogon_secrets_service::{
    AdmissionLimit, CredentialRelease, InMemoryCredentialStates, RecordingReleaseAudit, ReleaseCredential,
    ReleaseServer, StaticReleasePolicies, StaticTenantOwners, TenantAccount as ServiceTenantAccount, XkeySealer,
};
use trogon_std::SecretString;
use trogon_std::time::SystemClock;
use trogonai_proto::agents::agents::v1alpha1::Digest;
use trogonai_proto::gateway::credentials::state_v1::CredentialStateSnapshot;
use trogonai_proto::model_access::provider_connections::v1alpha1;
use trogonai_proto::model_access::provider_connections::v1alpha1::provider_connection_event::Event as Case;
use trogonai_proto::secrets::v1alpha1::SecretRef;

use super::*;
use crate::provider_connection::commands::domain::{CredentialBindingId, ProviderConnectionId, Sha256Digest};
use crate::provider_connection::credential_release::{
    ModelCredentialBinding, ModelCredentialMapping, ModelCredentialMappings, ModelCredentialRelease,
};
use crate::provider_connection::history::ProviderConnectionHistory;
use crate::provider_connection::tests::{activated_event, registered_event, registration, revoked_event};

const PREFIX: &str = "model-access.events.provider-connections";
const RUNTIME: &str = "model-access";
const REFERENCE: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const BODY: &[u8] = b"{\"model\":\"gpt-4.1\",\"input\":\"fixture\"}";

/// The local listener and in-memory key backend are fixtures. The history,
/// release subject, sealed release exchange, and one-shot TLS send are real.
#[tokio::test]
async fn sends_a_provider_turn_using_custody_and_refuses_the_next_turn_after_revocation() {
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
            name: "PROVIDER_CUSTODY_REQUEST_TEST".to_owned(),
            subjects: vec![format!("{PREFIX}.*.*")],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let history = ProviderConnectionHistory::new(stream, PREFIX).unwrap();
    let subject = history.subject(&tenant, &connection).unwrap();
    let Some(Case::Registered(registered)) = registered_event(&registration).event else {
        panic!("registration fixture must be a registered event");
    };
    let Some(Case::Activated(activated)) = activated_event(&registration).event else {
        panic!("activation fixture must be an activated event");
    };
    let active_position = append_stream(
        &js,
        subject.clone(),
        Some(0),
        &[event(1, registered.as_ref()), event(2, activated.as_ref())],
    )
    .await
    .unwrap();

    let fixture_value = SecretString::new(KeyPair::new_user().public_key()).unwrap();
    let (custody, key, audit, service_xkey) = custody_fixture(&tenant, fixture_value.clone()).await;
    let shutdown = CancellationToken::new();
    let release_task = tokio::spawn(
        ReleaseServer::new(client.clone(), Arc::new(custody), AdmissionLimit::default()).run(shutdown.clone()),
    );
    wait_for_release_server(&client, &tenant).await;

    let runtime = RuntimeService::new(&RuntimeServiceId::new(RUNTIME).unwrap()).unwrap();
    let client = ReleaseClient::new(client, SystemClock, ReleaseClientConfig::new(runtime, service_xkey));
    let mappings = ModelCredentialMappings::new([ModelCredentialMapping::new(
        pinned.clone(),
        Sha256Digest::of(&registration.configuration_bytes),
        Sha256Digest::of(&binding.configuration_bytes),
        SecretRef {
            id: REFERENCE.to_owned(),
        },
        key.clone(),
    )
    .unwrap()])
    .unwrap();
    let model_credentials = ModelCredentialRelease::new(mappings, client);

    let upstream = tokio::spawn(async move {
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
        assert!(authorization.and_then(|value| value.strip_prefix("Bearer ")) == Some(fixture_value.as_str()));
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
            .await
            .unwrap();
        stream.shutdown().await.unwrap();
    });
    let active = history.load(&tenant, &connection).await.unwrap();
    let correlation = AuditCorrelationId::new("provider-turn-custody").unwrap();
    let authorized = model_credentials
        .authorize_request(
            &pinned,
            &active,
            &approved_uri,
            correlation.clone(),
            request(&approved_uri),
        )
        .await
        .unwrap();
    let mut response = transport.send(authorized).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.unwrap() {
        body.extend_from_slice(&chunk);
    }
    assert_eq!(body, b"{}");
    upstream.await.unwrap();

    let releases = audit.releases();
    let [release] = releases.as_slice() else {
        panic!("the single provider turn should release a credential once");
    };
    let released = release.request();
    assert_eq!(released.tenant().to_string(), tenant.to_string());
    assert_eq!(released.runtime_service().as_str(), RUNTIME);
    assert_eq!(released.correlation_id(), &correlation);
    assert_eq!(released.credential(), &key);
    assert_eq!(released.destination().host().as_str(), PROVIDER_HOST);
    assert_eq!(released.destination().port().get(), approved_uri.port_u16().unwrap());
    assert_eq!(
        released.location(),
        &InjectionLocation::header("authorization").unwrap()
    );

    let Some(Case::Revoked(revoked)) = revoked_event(&registration).event else {
        panic!("revocation fixture must be a revoked event");
    };
    append_stream(
        &js,
        subject,
        Some(active_position.as_u64()),
        &[event(3, revoked.as_ref())],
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
    assert_eq!(audit.releases().len(), 1);
    assert!(audit.denials().is_empty());

    shutdown.cancel();
    release_task.await.unwrap().unwrap();
}

async fn custody_fixture(
    tenant: &TenantAccount,
    value: SecretString,
) -> (
    impl ReleaseCredential,
    CredentialKey,
    RecordingReleaseAudit,
    ServiceXkey,
) {
    let owner = CredentialOwnerId::new("model-provider-test").unwrap();
    let credential = CredentialIdentity::derive(
        CredentialScope::source(owner.clone(), SourceKind::GitHub),
        CredentialKind::SecretToken,
    );
    let key = credential.key();
    let store = InMemorySecretStore::default();
    let version = store.put(credential, value).await.unwrap();
    let states = InMemoryCredentialStates::new();
    states.set(
        key.clone(),
        CredentialStateSnapshot {
            state: Some(
                active_state_to_proto(
                    &version,
                    &CredentialFingerprint::new("fixture-fingerprint").unwrap(),
                    &[],
                )
                .into(),
            ),
        },
    );

    let owners = StaticTenantOwners::new().with_owner(ServiceTenantAccount::parse(&tenant.to_string()).unwrap(), owner);
    let policy = ConfiguredReleasePolicy::try_from(
        RuntimeReleasePolicy::default()
            .with_allowed_hosts(AllowedHosts::only([PROVIDER_HOST]).unwrap())
            .with_allowed_runtime_services(AllowedRuntimeServices::only([RUNTIME]).unwrap())
            .with_injection_locations(InjectionLocations::new([
                InjectionLocation::header("authorization").unwrap()
            ])),
    )
    .unwrap();
    let policies = StaticReleasePolicies::new().with_policy(key.clone(), policy);
    let seed = SecretString::new(XKey::new().seed().unwrap()).unwrap();
    let sealer = XkeySealer::from_seed(&seed).unwrap();
    let service_xkey = ServiceXkey::from_public_key(&sealer.public_key()).unwrap();
    let audit = RecordingReleaseAudit::new();
    let release = CredentialRelease::new(owners, policies, states, store, audit.clone(), sealer, SystemClock);
    (release, key, audit, service_xkey)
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
    let mut registration = registration();
    let mut config = registration.configuration.take().unwrap();
    config.endpoint = MessageField::some(v1alpha1::ProviderEndpoint {
        endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
            v1alpha1::NetworkEndpoint {
                base_url: format!("https://{}/v1", uri.authority().unwrap()),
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
                authorization: v1alpha1::AuthorizationScheme::BearerToken.into(),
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

fn event<P: Message + MessageName>(ordinal: u8, payload: &P) -> Event {
    Event {
        id: format!("00000000-0000-0000-0000-{ordinal:012}").parse().unwrap(),
        r#type: P::FULL_NAME.to_owned(),
        content: payload.encode_to_vec(),
        headers: Default::default(),
    }
}

fn request(uri: &Uri) -> Request<Vec<u8>> {
    Request::post(uri.clone())
        .header("content-type", "application/json")
        .body(BODY.to_vec())
        .unwrap()
}
