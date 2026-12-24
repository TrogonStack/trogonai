use std::num::NonZeroU16;
use std::time::{Duration, UNIX_EPOCH};

use axum::body::{Body, to_bytes};
use axum::http::header::{AUTHORIZATION, HOST as HOST_HEADER};
use axum::http::{Request, StatusCode, Uri};
use axum::{Router, routing::post};
use nkeys::KeyPair;
use tower::ServiceExt;
use trogon_credential_domain::{
    AuditCorrelationId, CredentialId, CredentialKey, CredentialOwnerId, CredentialVersion, ReleaseHost,
    RuntimeServiceId,
};
use trogon_secrets_client::{
    FakeOutcome, FakeSecretsService, ReleaseClient, ReleaseClientConfig, ReleaseDestination, ReleaseError,
    RuntimeService, TenantAccount,
};
use trogon_std::SecretString;
use trogon_std::time::FixedEpochClock;
use trogonai_proto::secrets::exchange::v1alpha1::release_location::Value;
use trogonai_proto::secrets::v1alpha1::SecretRef;

use super::*;
use crate::provider_connection::credential_release::{
    ModelCredentialBinding, ModelCredentialMapping, ModelCredentialMappingError, ModelCredentialMappings,
    ModelCredentialRelease, ModelCredentialReleaseError, ModelCredentialValidation,
};
use crate::test_registration::{binding, binding_configuration};

const CUSTODY_REF: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const HOST: &str = "model-provider.example";
const PORT: u16 = 8443;
const NOW: u64 = 1_700_000_000;

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn pinned_binding(tenant: TenantAccount, id: &str) -> ModelCredentialBinding {
    ModelCredentialBinding::new(tenant, connection_id(), CredentialBindingId::parse(id).unwrap())
}

fn credential(owner: &str) -> CredentialKey {
    CredentialKey::new(
        CredentialOwnerId::new(owner).unwrap(),
        CredentialId::new(uuid::Uuid::from_u128(42).to_string()).unwrap(),
    )
}

fn destination(host: &str, port: u16) -> ReleaseDestination {
    ReleaseDestination::new(&ReleaseHost::new(host).unwrap(), NonZeroU16::new(port).unwrap())
}

fn correlation_id() -> AuditCorrelationId {
    AuditCorrelationId::new("synthetic-model-call").unwrap()
}

fn stored_registration(
    endpoint: &str,
    reference: &str,
    scheme: v1alpha1::AuthorizationScheme,
) -> v1alpha1::ProviderConnectionRegistration {
    let mut registration = registration_with_network_url(endpoint);
    let mut binding = binding();
    let mut configuration = binding_configuration();
    configuration.authentication = Some(
        v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(Box::new(
            v1alpha1::StoredApiKeyAuthentication {
                secret_ref: MessageField::some(v1alpha1::SecretRef {
                    value: reference.to_owned(),
                }),
                authorization: EnumValue::from(scheme),
            },
        )),
    );
    binding.configuration_bytes = configuration.encode_to_vec();
    binding.configuration_digest = MessageField::some(digest_for(&binding.configuration_bytes));
    binding.configuration = MessageField::some(configuration);
    registration.initial_binding = MessageField::some(binding);
    registration
}

fn bearer_registration() -> v1alpha1::ProviderConnectionRegistration {
    stored_registration(
        "https://model-provider.example:8443/v1",
        CUSTODY_REF,
        v1alpha1::AuthorizationScheme::BearerToken,
    )
}

fn pending(registration: &v1alpha1::ProviderConnectionRegistration) -> ProviderConnectionState {
    evolve(
        ProviderConnectionState::default().into(),
        &registered_event(registration),
    )
    .unwrap()
    .into()
}

fn active(registration: &v1alpha1::ProviderConnectionRegistration) -> ProviderConnectionState {
    evolve(pending(registration).into(), &activated_event(registration))
        .unwrap()
        .into()
}

fn mapping(
    pinned_binding: ModelCredentialBinding,
    registration: &v1alpha1::ProviderConnectionRegistration,
    credential: CredentialKey,
) -> ModelCredentialMapping {
    let binding = registration.initial_binding.as_option().unwrap();
    ModelCredentialMapping::new(
        pinned_binding,
        Sha256Digest::of(&registration.configuration_bytes),
        Sha256Digest::of(&binding.configuration_bytes),
        SecretRef {
            id: CUSTODY_REF.to_owned(),
        },
        credential,
    )
    .unwrap()
}

fn release_service(
    fake: &FakeSecretsService,
    mappings: ModelCredentialMappings,
) -> ModelCredentialRelease<FakeSecretsService, FixedEpochClock> {
    let runtime = RuntimeService::new(&RuntimeServiceId::new("model-access").unwrap()).unwrap();
    let client = ReleaseClient::new(
        fake.clone(),
        FixedEpochClock::from_secs(NOW),
        ReleaseClientConfig::new(runtime, fake.service_xkey()),
    );
    ModelCredentialRelease::new(mappings, client)
}

#[tokio::test]
async fn applies_the_bearer_key_only_to_the_approved_provider_request() {
    let pinned = pinned_binding(tenant(), "binding-1");
    let registration = bearer_registration();
    let approved = "https://model-provider.example:8443/v1/responses"
        .parse::<Uri>()
        .unwrap();
    let state = active(&registration);
    let mappings =
        ModelCredentialMappings::new([mapping(pinned.clone(), &registration, credential("custody.owner"))]).unwrap();
    let fake = FakeSecretsService::new();
    let service = release_service(&fake, mappings);

    let different_request = Request::post("https://model-provider.example:8443/v1/other")
        .body(Body::empty())
        .unwrap();
    assert!(matches!(
        service
            .authorize_request(&pinned, &state, &approved, correlation_id(), different_request)
            .await,
        Err(ModelCredentialReleaseError::DestinationMismatch)
    ));
    let override_request = Request::post(approved.clone())
        .header(HOST_HEADER, "other.example")
        .body(Body::empty())
        .unwrap();
    assert!(matches!(
        service
            .authorize_request(&pinned, &state, &approved, correlation_id(), override_request)
            .await,
        Err(ModelCredentialReleaseError::ConflictingRequestHeader)
    ));
    assert!(fake.received().is_empty());

    let fixture = SecretString::new(KeyPair::new_account().public_key()).unwrap();
    let provider_upstream = Router::new().route(
        "/v1/responses",
        post({
            let fixture = fixture.clone();
            move |request: Request<Body>| async move {
                let authorization = request.headers().get(AUTHORIZATION).unwrap();
                assert!(authorization.is_sensitive());
                assert!(authorization.to_str().unwrap().strip_prefix("Bearer ") == Some(fixture.as_str()));
                assert!(to_bytes(request.into_body(), 32).await.unwrap().as_ref() == b"{\"input\":\"hi\"}");
                StatusCode::NO_CONTENT
            }
        }),
    );
    let valid_until = UNIX_EPOCH + Duration::from_secs(NOW + 30);
    fake.script(FakeOutcome::release(fixture.clone(), valid_until, 0));
    let request = Request::post(approved.clone())
        .body(Body::from("{\"input\":\"hi\"}"))
        .unwrap();
    let authorized = service
        .authorize_request(&pinned, &state, &approved, correlation_id(), request)
        .await
        .unwrap();
    let request = authorized
        .into_request_at(UNIX_EPOCH + Duration::from_secs(NOW))
        .unwrap();
    assert_eq!(
        provider_upstream.oneshot(request).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );

    fake.script(FakeOutcome::release(fixture, valid_until, 0));
    let request = Request::post(approved.clone()).body(Body::empty()).unwrap();
    let authorized = service
        .authorize_request(&pinned, &state, &approved, correlation_id(), request)
        .await
        .unwrap();
    assert!(matches!(
        authorized.into_request_at(valid_until),
        Err(ModelCredentialReleaseError::RequestExpired)
    ));
}

#[tokio::test]
async fn applies_an_x_api_key_only_to_the_approved_provider_request() {
    let pinned = pinned_binding(tenant(), "binding-1");
    let registration = stored_registration(
        "https://model-provider.example:8443/v1",
        CUSTODY_REF,
        v1alpha1::AuthorizationScheme::XApiKey,
    );
    let approved = "https://model-provider.example:8443/v1/responses"
        .parse::<Uri>()
        .unwrap();
    let state = active(&registration);
    let mappings =
        ModelCredentialMappings::new([mapping(pinned.clone(), &registration, credential("custody.owner"))]).unwrap();
    let fake = FakeSecretsService::new();
    let service = release_service(&fake, mappings);

    for (name, value) in [
        ("x-api-key", "caller-supplied"),
        ("authorization", "Bearer caller-supplied"),
        ("proxy-authorization", "Bearer caller-supplied"),
        ("x-goog-api-key", "caller-supplied"),
        ("cf-aig-authorization", "Bearer caller-supplied"),
        ("host", "other.example"),
        ("anthropic-version", "caller-supplied"),
    ] {
        let conflicting_request = Request::post(approved.clone())
            .header(name, value)
            .body(Body::empty())
            .unwrap();
        assert!(matches!(
            service
                .authorize_request(&pinned, &state, &approved, correlation_id(), conflicting_request,)
                .await,
            Err(ModelCredentialReleaseError::ConflictingRequestHeader)
        ));
    }
    assert!(fake.received().is_empty());

    let fixture = SecretString::new(KeyPair::new_account().public_key()).unwrap();
    let provider_upstream = Router::new().route(
        "/v1/responses",
        post({
            let fixture = fixture.clone();
            move |request: Request<Body>| async move {
                let key = request.headers().get("x-api-key").unwrap();
                assert!(key.is_sensitive());
                assert_eq!(key.to_str().unwrap(), fixture.as_str());
                assert!(request.headers().get(AUTHORIZATION).is_none());
                assert!(request.headers().get(HOST_HEADER).is_none());
                StatusCode::NO_CONTENT
            }
        }),
    );
    let valid_until = UNIX_EPOCH + Duration::from_secs(NOW + 30);
    fake.script(FakeOutcome::release(fixture.clone(), valid_until, 0));
    let request = Request::post(approved.clone())
        .body(Body::from("{\"input\":\"hi\"}"))
        .unwrap();
    let authorized = service
        .authorize_request(&pinned, &state, &approved, correlation_id(), request)
        .await
        .unwrap();
    let request = authorized
        .into_request_at(UNIX_EPOCH + Duration::from_secs(NOW))
        .unwrap();
    assert_eq!(
        provider_upstream.oneshot(request).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );

    let observed = fake.received();
    assert_eq!(observed.len(), 1);
    assert_eq!(
        observed[0].request().location.as_option().unwrap().value,
        Some(Value::Header("x-api-key".to_owned()))
    );
}

#[tokio::test]
async fn applies_provider_specific_authorization_headers_without_fallback() {
    for (scheme, header, expected) in [
        (
            v1alpha1::AuthorizationScheme::XGoogApiKey,
            "x-goog-api-key",
            "provider-key",
        ),
        (
            v1alpha1::AuthorizationScheme::HecToken,
            "authorization",
            "Splunk provider-key",
        ),
        (
            v1alpha1::AuthorizationScheme::CloudflareAiGateway,
            "cf-aig-authorization",
            "Bearer provider-key",
        ),
    ] {
        let pinned = pinned_binding(tenant(), "binding-1");
        let registration = stored_registration("https://model-provider.example:8443/v1", CUSTODY_REF, scheme);
        let state = active(&registration);
        let mappings =
            ModelCredentialMappings::new([mapping(pinned.clone(), &registration, credential("custody.owner"))])
                .unwrap();
        let fake = FakeSecretsService::new();
        let service = release_service(&fake, mappings);
        let fixture = SecretString::new("provider-key").unwrap();
        fake.script(FakeOutcome::release(
            fixture,
            UNIX_EPOCH + Duration::from_secs(NOW + 30),
            0,
        ));
        let approved = "https://model-provider.example:8443/v1/responses"
            .parse::<Uri>()
            .unwrap();
        let request = Request::post(approved.clone()).body(Body::empty()).unwrap();
        let request = service
            .authorize_request(&pinned, &state, &approved, correlation_id(), request)
            .await
            .unwrap()
            .into_request_at(UNIX_EPOCH + Duration::from_secs(NOW))
            .unwrap();

        let value = request.headers().get(header).unwrap();
        assert!(value.is_sensitive(), "{scheme:?}");
        assert_eq!(value.to_str().unwrap(), expected, "{scheme:?}");
        assert!(request.headers().get(HOST_HEADER).is_none(), "{scheme:?}");
        if header != "authorization" {
            assert!(request.headers().get(AUTHORIZATION).is_none(), "{scheme:?}");
        }
        let observed = fake.received();
        assert_eq!(observed.len(), 1, "{scheme:?}");
        assert_eq!(
            observed[0].request().location.as_option().unwrap().value,
            Some(Value::Header(header.to_owned())),
            "{scheme:?}"
        );
    }
}

#[tokio::test]
async fn hec_and_cloudflare_reject_caller_credentials_before_custody_release() {
    for scheme in [
        v1alpha1::AuthorizationScheme::HecToken,
        v1alpha1::AuthorizationScheme::CloudflareAiGateway,
    ] {
        let pinned = pinned_binding(tenant(), "binding-1");
        let registration = stored_registration("https://model-provider.example:8443/v1", CUSTODY_REF, scheme);
        let state = active(&registration);
        let mappings =
            ModelCredentialMappings::new([mapping(pinned.clone(), &registration, credential("custody.owner"))])
                .unwrap();
        let fake = FakeSecretsService::new();
        let service = release_service(&fake, mappings);
        let approved = "https://model-provider.example:8443/v1/responses"
            .parse::<Uri>()
            .unwrap();

        for (name, value) in [
            ("authorization", "Splunk caller-supplied"),
            ("cf-aig-authorization", "Bearer caller-supplied"),
            ("x-api-key", "caller-supplied"),
            ("host", "other.example"),
        ] {
            let request = Request::post(approved.clone())
                .header(name, value)
                .body(Body::empty())
                .unwrap();
            assert!(
                matches!(
                    service
                        .authorize_request(&pinned, &state, &approved, correlation_id(), request)
                        .await,
                    Err(ModelCredentialReleaseError::ConflictingRequestHeader)
                ),
                "{scheme:?} {name}",
            );
        }
        assert!(fake.received().is_empty(), "{scheme:?}");
    }
}

#[tokio::test]
async fn rejects_invalid_bytes_for_provider_specific_authorization_headers() {
    for scheme in [
        v1alpha1::AuthorizationScheme::XGoogApiKey,
        v1alpha1::AuthorizationScheme::HecToken,
        v1alpha1::AuthorizationScheme::CloudflareAiGateway,
    ] {
        let pinned = pinned_binding(tenant(), "binding-1");
        let registration = stored_registration("https://model-provider.example:8443/v1", CUSTODY_REF, scheme);
        let state = active(&registration);
        let mappings =
            ModelCredentialMappings::new([mapping(pinned.clone(), &registration, credential("custody.owner"))])
                .unwrap();
        let fake = FakeSecretsService::new();
        let service = release_service(&fake, mappings);
        let fixture = SecretString::new("invalid\ncredential").unwrap();
        fake.script(FakeOutcome::release(
            fixture,
            UNIX_EPOCH + Duration::from_secs(NOW + 30),
            0,
        ));
        let approved = "https://model-provider.example:8443/v1/responses"
            .parse::<Uri>()
            .unwrap();
        let request = Request::post(approved.clone()).body(Body::empty()).unwrap();
        let result = service
            .authorize_request(&pinned, &state, &approved, correlation_id(), request)
            .await;
        let expected = match scheme {
            v1alpha1::AuthorizationScheme::XGoogApiKey => {
                matches!(result, Err(ModelCredentialReleaseError::InvalidGoogleApiKeyHeader))
            }
            v1alpha1::AuthorizationScheme::HecToken => {
                matches!(result, Err(ModelCredentialReleaseError::InvalidHecHeader))
            }
            v1alpha1::AuthorizationScheme::CloudflareAiGateway => {
                matches!(result, Err(ModelCredentialReleaseError::InvalidCloudflareHeader))
            }
            _ => false,
        };
        assert!(expected, "{scheme:?}");
    }
}

#[tokio::test]
async fn a_pinned_credential_is_fenced_by_version_digest_expiry_and_revocation() {
    for scheme in [
        v1alpha1::AuthorizationScheme::BearerToken,
        v1alpha1::AuthorizationScheme::XApiKey,
        v1alpha1::AuthorizationScheme::XGoogApiKey,
    ] {
        let pinned = pinned_binding(tenant(), "binding-1");
        let registration = stored_registration("https://model-provider.example:8443/v1", CUSTODY_REF, scheme);
        let state = active(&registration);
        let key = credential("custody.owner");
        let mappings = ModelCredentialMappings::new([mapping(pinned.clone(), &registration, key.clone())]).unwrap();
        let digest = mappings.credential_digest(&pinned).unwrap();
        let fake = FakeSecretsService::new();
        let service = release_service(&fake, mappings);
        let approved = "https://model-provider.example:8443/v1/responses"
            .parse::<Uri>()
            .unwrap();
        let request = || Request::post(approved.clone()).body(Body::empty()).unwrap();
        let validated = CredentialVersion::new(3).unwrap();
        let valid_until = UNIX_EPOCH + Duration::from_secs(NOW + 30);
        let release = |version| {
            FakeOutcome::release_static_version(SecretString::new("provider-key").unwrap(), valid_until, version)
        };

        fake.script(release(validated));
        let authorized = service
            .authorize_pinned_request(
                &pinned,
                &state,
                &approved,
                correlation_id(),
                request(),
                (validated, &digest),
            )
            .await
            .unwrap();
        assert_eq!(authorized.credential_version(), Some(validated), "{scheme:?}");
        assert!(matches!(
            authorized.into_request_at(valid_until),
            Err(ModelCredentialReleaseError::RequestExpired)
        ));

        fake.script(release(CredentialVersion::new(4).unwrap()));
        assert!(
            service
                .authorize_pinned_request(
                    &pinned,
                    &state,
                    &approved,
                    correlation_id(),
                    request(),
                    (validated, &digest),
                )
                .await
                .is_err(),
            "{scheme:?}",
        );
        assert_eq!(fake.received().len(), 2, "{scheme:?}");

        let other = Sha256Digest::of(b"another credential");
        assert!(matches!(
            service
                .authorize_pinned_request(
                    &pinned,
                    &state,
                    &approved,
                    correlation_id(),
                    request(),
                    (validated, &other),
                )
                .await,
            Err(ModelCredentialReleaseError::CredentialPinMismatch)
        ));
        let revoked = evolve(state.clone().into(), &revoked_event(&registration))
            .unwrap()
            .into();
        assert!(matches!(
            service
                .authorize_pinned_request(
                    &pinned,
                    &revoked,
                    &approved,
                    correlation_id(),
                    request(),
                    (validated, &digest),
                )
                .await,
            Err(ModelCredentialReleaseError::IneligibleBinding)
        ));
        assert_eq!(fake.received().len(), 2, "{scheme:?}");
    }
}

#[tokio::test]
async fn a_pinned_credential_is_refused_when_custody_withholds_the_validated_version() {
    let pinned = pinned_binding(tenant(), "binding-1");
    let registration = bearer_registration();
    let state = active(&registration);
    let mappings =
        ModelCredentialMappings::new([mapping(pinned.clone(), &registration, credential("custody.owner"))]).unwrap();
    let digest = mappings.credential_digest(&pinned).unwrap();
    let fake = FakeSecretsService::new();
    let service = release_service(&fake, mappings);
    let approved = "https://model-provider.example:8443/v1/responses"
        .parse::<Uri>()
        .unwrap();
    let version = CredentialVersion::new(3).unwrap();
    let value = || SecretString::new("provider-key").unwrap();
    let live = UNIX_EPOCH + Duration::from_secs(NOW + 30);
    let expired = UNIX_EPOCH + Duration::from_secs(NOW);

    for (exchange, outcome) in [
        (
            "expired",
            FakeOutcome::release_static_version(value(), expired, version),
        ),
        ("revoked", FakeOutcome::denied()),
        ("unversioned", FakeOutcome::release(value(), live, 0)),
    ] {
        fake.script(outcome);
        let request = Request::post(approved.clone()).body(Body::empty()).unwrap();
        let result = service
            .authorize_pinned_request(
                &pinned,
                &state,
                &approved,
                correlation_id(),
                request,
                (version, &digest),
            )
            .await;
        assert!(
            matches!(result, Err(ModelCredentialReleaseError::Custody(_))),
            "{exchange}"
        );
    }
    assert_eq!(fake.received().len(), 3);
}

#[tokio::test]
async fn a_pinned_credential_never_follows_a_changed_scheme_or_destination() {
    let pinned = pinned_binding(tenant(), "binding-1");
    let registration = bearer_registration();
    let mappings =
        ModelCredentialMappings::new([mapping(pinned.clone(), &registration, credential("custody.owner"))]).unwrap();
    let digest = mappings.credential_digest(&pinned).unwrap();
    let fake = FakeSecretsService::new();
    let service = release_service(&fake, mappings);
    let version = CredentialVersion::new(3).unwrap();

    for (base_url, scheme) in [
        (
            "https://model-provider.example:8443/v1",
            v1alpha1::AuthorizationScheme::XApiKey,
        ),
        (
            "https://other-provider.example:8443/v1",
            v1alpha1::AuthorizationScheme::BearerToken,
        ),
    ] {
        let changed = stored_registration(base_url, CUSTODY_REF, scheme);
        let approved = format!("{base_url}/responses").parse::<Uri>().unwrap();
        let request = Request::post(approved.clone()).body(Body::empty()).unwrap();
        let result = service
            .authorize_pinned_request(
                &pinned,
                &active(&changed),
                &approved,
                correlation_id(),
                request,
                (version, &digest),
            )
            .await;
        assert!(
            matches!(result, Err(ModelCredentialReleaseError::MissingMapping)),
            "{base_url} {scheme:?}"
        );
    }

    let approved = "https://other-provider.example:8443/v1/responses"
        .parse::<Uri>()
        .unwrap();
    let request = Request::post(approved.clone()).body(Body::empty()).unwrap();
    assert!(matches!(
        service
            .authorize_pinned_request(
                &pinned,
                &active(&registration),
                &approved,
                correlation_id(),
                request,
                (version, &digest),
            )
            .await,
        Err(ModelCredentialReleaseError::DestinationMismatch)
    ));
    assert!(fake.received().is_empty());
}

#[tokio::test]
async fn releases_the_exact_custody_binding_and_never_reuses_material_on_revocation() {
    let tenant = tenant();
    let pinned = pinned_binding(tenant.clone(), "binding-1");
    let registration = bearer_registration();
    let key = credential("custody.owner");
    let mappings = ModelCredentialMappings::new([mapping(pinned.clone(), &registration, key.clone())]).unwrap();
    let fake = FakeSecretsService::new();
    let service = release_service(&fake, mappings);
    let fixture = SecretString::new(KeyPair::new_account().public_key()).unwrap();
    fake.script(FakeOutcome::release(
        fixture.clone(),
        UNIX_EPOCH + Duration::from_secs(NOW + 30),
        0,
    ));

    let active = active(&registration);
    let endpoint = destination(HOST, PORT);
    let value = service
        .release(&pinned, &active, &endpoint, correlation_id())
        .await
        .unwrap();
    assert!(value.value().as_str() == fixture.as_str());
    drop(value);

    let received = fake.received();
    assert_eq!(received.len(), 1);
    assert_eq!(
        received[0].subject(),
        format!("{tenant}.secrets.v1.service.model-access.SecretExchangeService.ResolveForRelease")
    );
    let request = received[0].request();
    let credential = request.credential.as_option().unwrap();
    assert_eq!(credential.owner_id, key.owner_id().as_str());
    assert_eq!(credential.credential_id, key.credential_id().to_string());
    let destination = request.destination_host.as_option().unwrap();
    assert_eq!(destination.host, HOST);
    assert_eq!(destination.port, u32::from(PORT));
    assert_eq!(
        request.location.as_option().unwrap().value,
        Some(Value::Header("authorization".to_owned()))
    );
    assert_eq!(
        request.correlation_id.as_option().unwrap().value,
        correlation_id().as_str()
    );

    let revoked = evolve(active.clone().into(), &revoked_event(&registration))
        .unwrap()
        .into();
    assert!(matches!(
        service.release(&pinned, &revoked, &endpoint, correlation_id()).await,
        Err(ModelCredentialReleaseError::IneligibleBinding)
    ));
    assert_eq!(fake.received().len(), 1);

    assert!(matches!(
        service.release(&pinned, &active, &endpoint, correlation_id()).await,
        Err(ModelCredentialReleaseError::Custody(ReleaseError::Denied))
    ));
    assert_eq!(fake.received().len(), 2);
}

#[tokio::test]
async fn rejects_ineligible_bindings_and_wrong_destinations_before_exchange() {
    let tenant_account = tenant();
    let pinned = pinned_binding(tenant_account.clone(), "binding-1");
    let registration = bearer_registration();
    let mappings =
        ModelCredentialMappings::new([mapping(pinned.clone(), &registration, credential("custody.owner"))]).unwrap();
    let fake = FakeSecretsService::new();
    let service = release_service(&fake, mappings);
    let endpoint = destination(HOST, PORT);
    let active_state = active(&registration);

    assert!(matches!(
        service
            .release(&pinned, &pending(&registration), &endpoint, correlation_id())
            .await,
        Err(ModelCredentialReleaseError::IneligibleBinding)
    ));
    assert!(matches!(
        service
            .release(
                &pinned_binding(tenant_account, "different-binding"),
                &active_state,
                &endpoint,
                correlation_id(),
            )
            .await,
        Err(ModelCredentialReleaseError::IneligibleBinding)
    ));
    for wrong in [destination(HOST, 443), destination("different-provider.example", PORT)] {
        assert!(matches!(
            service.release(&pinned, &active_state, &wrong, correlation_id()).await,
            Err(ModelCredentialReleaseError::DestinationMismatch)
        ));
    }
    assert!(fake.received().is_empty());
}

#[tokio::test]
async fn rejects_foreign_tenant_refs_and_changed_artifacts_before_exchange() {
    let pinned = pinned_binding(tenant(), "binding-1");
    let registration = bearer_registration();
    let mappings =
        ModelCredentialMappings::new([mapping(pinned.clone(), &registration, credential("custody.owner"))]).unwrap();
    let fake = FakeSecretsService::new();
    let service = release_service(&fake, mappings);
    let endpoint = destination(HOST, PORT);

    assert!(matches!(
        service
            .release(
                &pinned_binding(tenant(), "binding-1"),
                &active(&registration),
                &endpoint,
                correlation_id()
            )
            .await,
        Err(ModelCredentialReleaseError::MissingMapping)
    ));
    let wrong_configuration = stored_registration(
        "https://model-provider.example:8443/other",
        CUSTODY_REF,
        v1alpha1::AuthorizationScheme::BearerToken,
    );
    assert!(matches!(
        service
            .release(&pinned, &active(&wrong_configuration), &endpoint, correlation_id())
            .await,
        Err(ModelCredentialReleaseError::MissingMapping)
    ));
    let stale_mapping = ModelCredentialMapping::new(
        pinned.clone(),
        Sha256Digest::of(&registration.configuration_bytes),
        Sha256Digest::of(b"different binding configuration"),
        SecretRef {
            id: CUSTODY_REF.to_owned(),
        },
        credential("custody.owner"),
    )
    .unwrap();
    let stale_service = release_service(&fake, ModelCredentialMappings::new([stale_mapping]).unwrap());
    assert!(matches!(
        stale_service
            .release(&pinned, &active(&registration), &endpoint, correlation_id())
            .await,
        Err(ModelCredentialReleaseError::MissingMapping)
    ));
    assert!(fake.received().is_empty());
}

#[test]
fn rejects_malformed_references_and_ambiguous_provisioning() {
    let tenant = tenant();
    let pinned = pinned_binding(tenant.clone(), "binding-1");
    let registration = bearer_registration();
    let key = credential("custody.owner");

    assert!(matches!(
        ModelCredentialMapping::new(
            pinned.clone(),
            Sha256Digest::of(b"configuration"),
            Sha256Digest::of(b"binding"),
            SecretRef {
                id: "not-a-custody-reference".to_owned()
            },
            key.clone(),
        ),
        Err(ModelCredentialMappingError::InvalidSecretReference)
    ));
    assert!(matches!(
        ModelCredentialMappings::new([
            mapping(pinned.clone(), &registration, key.clone()),
            mapping(pinned.clone(), &registration, key.clone()),
        ]),
        Err(ModelCredentialMappingError::DuplicateBinding)
    ));
    assert!(matches!(
        ModelCredentialMappings::new([
            mapping(pinned, &registration, key),
            mapping(
                pinned_binding(tenant, "binding-2"),
                &registration,
                credential("other.owner")
            ),
        ]),
        Err(ModelCredentialMappingError::ConflictingReference)
    ));
}

#[tokio::test]
async fn rejects_a_different_secret_ref_even_when_both_configuration_digests_match() {
    let pinned = pinned_binding(tenant(), "binding-1");
    let registration = bearer_registration();
    let binding = registration.initial_binding.as_option().unwrap();
    let wrong_ref = ModelCredentialMapping::new(
        pinned.clone(),
        Sha256Digest::of(&registration.configuration_bytes),
        Sha256Digest::of(&binding.configuration_bytes),
        SecretRef {
            id: "BAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned(),
        },
        credential("custody.owner"),
    )
    .unwrap();
    let fake = FakeSecretsService::new();
    let service = release_service(&fake, ModelCredentialMappings::new([wrong_ref]).unwrap());
    assert!(matches!(
        service
            .release(
                &pinned,
                &active(&registration),
                &destination(HOST, PORT),
                correlation_id()
            )
            .await,
        Err(ModelCredentialReleaseError::MissingMapping)
    ));
    assert!(fake.received().is_empty());
}

#[test]
fn checks_the_pending_custody_mapping_without_release() {
    let pinned = pinned_binding(tenant(), "binding-1");
    let registration = bearer_registration();
    let mappings =
        ModelCredentialMappings::new([mapping(pinned.clone(), &registration, credential("custody.owner"))]).unwrap();
    let approved = "https://model-provider.example:8443/v1/responses"
        .parse::<Uri>()
        .unwrap();
    let state = pending(&registration);

    assert!(mappings.verify_pending_binding(&pinned, &state, &approved).is_ok());
    assert!(matches!(
        mappings.verify_pending_binding(&pinned_binding(tenant(), "binding-1"), &state, &approved),
        Err(ModelCredentialReleaseError::MissingMapping)
    ));
    assert!(matches!(
        mappings.verify_pending_binding(
            &pinned,
            &state,
            &"https://model-provider.example/v1/responses".parse().unwrap()
        ),
        Err(ModelCredentialReleaseError::DestinationMismatch)
    ));
    let changed = stored_registration(
        "https://model-provider.example:8443/v1",
        "BAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        v1alpha1::AuthorizationScheme::BearerToken,
    );
    assert!(matches!(
        mappings.verify_pending_binding(&pinned, &pending(&changed), &approved),
        Err(ModelCredentialReleaseError::MissingMapping)
    ));
}

#[tokio::test]
async fn validation_uses_a_separate_runtime_and_only_the_pending_binding() {
    let tenant = tenant();
    let pinned = pinned_binding(tenant.clone(), "binding-1");
    let registration = bearer_registration();
    let current = pending(&registration);
    let revoked: ProviderConnectionState = evolve(current.clone().into(), &revoked_event(&registration))
        .unwrap()
        .into();
    let key = credential("custody.owner");
    let mappings = || ModelCredentialMappings::new([mapping(pinned.clone(), &registration, key.clone())]).unwrap();
    let approved = "https://model-provider.example:8443/v1/responses"
        .parse::<Uri>()
        .unwrap();
    let request = || Request::post(approved.clone()).body(Body::empty()).unwrap();
    let model = RuntimeService::new(&RuntimeServiceId::new("model-access").unwrap()).unwrap();
    let validation = RuntimeService::new(&RuntimeServiceId::new("model-validation").unwrap()).unwrap();
    let fake = FakeSecretsService::new();
    let client = |runtime| {
        ReleaseClient::new(
            fake.clone(),
            FixedEpochClock::from_secs(NOW),
            ReleaseClientConfig::new(runtime, fake.service_xkey()),
        )
    };
    assert!(matches!(
        ModelCredentialValidation::new(mappings(), client(model.clone()), &model),
        Err(ModelCredentialReleaseError::SharedValidationRuntime)
    ));
    let inference = ModelCredentialRelease::new(mappings(), client(model.clone()));
    let validation = ModelCredentialValidation::new(mappings(), client(validation), &model).unwrap();

    assert!(matches!(
        inference
            .authorize_request(&pinned, &current, &approved, correlation_id(), request())
            .await,
        Err(ModelCredentialReleaseError::IneligibleBinding)
    ));
    for state in [active(&registration), revoked] {
        assert!(matches!(
            validation
                .authorize_request(&pinned, &state, &approved, correlation_id(), request())
                .await,
            Err(ModelCredentialReleaseError::IneligibleBinding)
        ));
    }
    assert!(fake.received().is_empty());

    let fixture = SecretString::new(KeyPair::new_account().public_key()).unwrap();
    fake.script(FakeOutcome::release(
        fixture,
        UNIX_EPOCH + Duration::from_secs(NOW + 30),
        0,
    ));
    let authorized = validation
        .authorize_request(&pinned, &current, &approved, correlation_id(), request())
        .await
        .unwrap();
    let request = authorized
        .into_request_at(UNIX_EPOCH + Duration::from_secs(NOW))
        .unwrap();
    assert!(request.headers().get(AUTHORIZATION).unwrap().is_sensitive());

    let observed = fake.received();
    assert_eq!(observed.len(), 1);
    assert_eq!(
        observed[0].subject(),
        format!("{tenant}.secrets.v1.service.model-validation.SecretExchangeService.ResolveForRelease")
    );
    let command = observed[0].request();
    assert_eq!(
        command.credential.as_option().unwrap().owner_id,
        key.owner_id().as_str()
    );
    let destination = command.destination_host.as_option().unwrap();
    assert_eq!(destination.host, HOST);
    assert_eq!(destination.port, u32::from(PORT));
    assert_eq!(
        command.location.as_option().unwrap().value,
        Some(Value::Header("authorization".to_owned()))
    );
}
