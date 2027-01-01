#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buffa::Message as _;
use trogon_connector_relay::{
    AdmittedHttpBinding, AttestedConfirmationKey, HttpAdmission, HttpAdmissionRequest, RelayConfirmationKey,
    RelayFetch, RelayFetchClient, RelayFetchResponse, RelayRequestError, RelayTransport, SignedRelayRequest,
};
use trogon_decider_runtime::InMemoryStore;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ApiDestinationId, ConnectionGrantId, ConnectionGrantRef, CredentialRoleName, Digest, HttpTransportProfile,
    InvocationId, ProjectResourceParent, ProviderAccountRef, ProxyBinding, ProxyBindingId, provider_account_ref,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_identity_proto::trogonai::files::types::v1alpha1::FileImportId;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

const RELAY_ORIGIN: &str = "https://relay.example.invalid";
const TENANT: &str = "fixture-tenant";

#[derive(Debug)]
struct UnusedTransport;

#[derive(Debug, thiserror::Error)]
#[error("unused transport")]
struct UnusedTransportError;

impl RelayTransport for UnusedTransport {
    type Error = UnusedTransportError;

    async fn send(&self, _request: SignedRelayRequest) -> Result<RelayFetchResponse, Self::Error> {
        Err(UnusedTransportError)
    }
}

fn grant_ref() -> ConnectionGrantRef {
    ConnectionGrantRef {
        grant_id: ConnectionGrantId {
            value: "grant-a".to_owned(),
        }
        .into(),
        resource_parent: ProjectResourceParent {
            project_id: ProjectId {
                value: "custody-project".to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn binding() -> ProxyBinding {
    ProxyBinding {
        binding_id: ProxyBindingId {
            value: "binding-a".to_owned(),
        }
        .into(),
        relay_origin: RELAY_ORIGIN.to_owned(),
        upstream: EgressHost {
            host: "api.example.invalid".to_owned(),
            port: 443,
        }
        .into(),
        credential_role: CredentialRoleName {
            value: "access".to_owned(),
        }
        .into(),
        api_destination_id: ApiDestinationId {
            value: "api".to_owned(),
        }
        .into(),
        transport_profile: HttpTransportProfile::HTTP_TRANSPORT_PROFILE_FINITE_BUFFERED_HTTPS_V1.into(),
    }
}

#[tokio::test]
async fn signed_client_request_is_admitted_by_the_relay() {
    let key = RelayConfirmationKey::from_seed([7; 32]).unwrap();
    let client = RelayFetchClient::new(RELAY_ORIGIN, key.clone(), UnusedTransport).unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let mut fetch = RelayFetch::get(
        grant_ref(),
        ProxyBindingId {
            value: "binding-a".to_owned(),
        },
        InvocationId {
            value: "invocation-a".to_owned(),
        },
        "/api/files.info?file=F1",
        now,
        now + 30,
    );

    fetch.headers.push(("x-provider-v2".to_owned(), "files".to_owned()));
    let signed = client.sign(&fetch).unwrap();

    assert_eq!(signed.method(), "GET");
    assert_eq!(
        signed.url(),
        "https://relay.example.invalid/v1/connection-proxy/api/files.info?file=F1"
    );
    for required in [
        "content-digest",
        "trogon-connection-context",
        "accept-encoding",
        "content-type",
        "signature-input",
        "signature",
        "x-provider-v2",
    ] {
        assert!(signed.headers().iter().any(|(name, _)| name == required));
    }

    let attested = AttestedConfirmationKey::from_public_jwk(key.public_jwk()).unwrap();
    let thumbprint = Digest {
        algorithm: "sha256".to_owned(),
        value: URL_SAFE_NO_PAD.decode(key.key_id()).unwrap(),
    };
    let admission = HttpAdmission::new(
        trogon_connector_relay::DeciderJournal::new(InMemoryStore::new()),
        TENANT,
        AdmittedHttpBinding::new(binding(), grant_ref(), 1).unwrap(),
        attested,
        &thumbprint,
        now + 120,
    )
    .unwrap();
    let request = HttpAdmissionRequest::new(signed.method(), signed.url(), signed.headers(), signed.body());
    let claimed = admission.admit(&request, 7).await.unwrap();

    assert_eq!(claimed.invocation_id().value, "invocation-a");
    assert_eq!(claimed.binding_ref().grant_ref.as_option(), Some(&grant_ref()));
}

#[test]
fn refuses_header_names_outside_the_signed_component_grammar() {
    let key = RelayConfirmationKey::from_seed([7; 32]).unwrap();
    let client = RelayFetchClient::new(RELAY_ORIGIN, key, UnusedTransport).unwrap();
    let mut fetch = RelayFetch::get(
        grant_ref(),
        ProxyBindingId {
            value: "binding-a".to_owned(),
        },
        InvocationId {
            value: "invocation-a".to_owned(),
        },
        "/api/files.info",
        1_000,
        1_030,
    );
    for name in [
        "X-Provider",
        "x_provider",
        "x.provider",
        "x+provider",
        "@method",
        "Host",
        "",
    ] {
        fetch.headers = vec![(name.to_owned(), "files".to_owned())];
        assert!(
            matches!(client.sign(&fetch), Err(RelayRequestError::InvalidHeader(rejected)) if rejected == name),
            "expected invalid header {name:?}"
        );
    }
}

#[test]
fn a_proof_lifetime_over_sixty_seconds_is_refused_before_signing() {
    let key = RelayConfirmationKey::from_seed([8; 32]).unwrap();
    let client = RelayFetchClient::new(RELAY_ORIGIN, key, UnusedTransport).unwrap();
    let fetch = RelayFetch::get(
        grant_ref(),
        ProxyBindingId {
            value: "binding-a".to_owned(),
        },
        InvocationId {
            value: "invocation-a".to_owned(),
        },
        "/api/files.info",
        1_000,
        1_061,
    );

    assert!(client.sign(&fetch).is_err());
}

#[test]
fn the_signed_request_keeps_the_context_binding() {
    let key = RelayConfirmationKey::from_seed([9; 32]).unwrap();
    let client = RelayFetchClient::new(RELAY_ORIGIN, key, UnusedTransport).unwrap();
    let fetch = RelayFetch::get(
        grant_ref(),
        ProxyBindingId {
            value: "binding-a".to_owned(),
        },
        InvocationId {
            value: "invocation-a".to_owned(),
        },
        "/api/files.info",
        1_000,
        1_030,
    );

    let signed = client.sign(&fetch).unwrap();
    let context = signed
        .headers()
        .iter()
        .find(|(name, _)| name == "trogon-connection-context")
        .map(|(_, value)| URL_SAFE_NO_PAD.decode(value).unwrap())
        .unwrap();
    let context =
        trogonai_connections_proto::access::v1alpha1::ProxyRequestContext::decode_from_slice(&context).unwrap();
    assert_eq!(
        context.invocation_id.as_option(),
        Some(&InvocationId {
            value: "invocation-a".to_owned(),
        })
    );
    assert_eq!(
        context
            .binding_ref
            .as_option()
            .and_then(|binding| binding.binding_id.as_option()),
        Some(&ProxyBindingId {
            value: "binding-a".to_owned(),
        })
    );
}

#[test]
fn the_signed_request_carries_file_import_attribution() {
    let key = RelayConfirmationKey::from_seed([10; 32]).unwrap();
    let client = RelayFetchClient::new(RELAY_ORIGIN, key, UnusedTransport).unwrap();
    let fetch = RelayFetch::get(
        grant_ref(),
        ProxyBindingId {
            value: "binding-a".to_owned(),
        },
        InvocationId {
            value: "invocation-a".to_owned(),
        },
        "/api/files.info?file=F1",
        1_000,
        1_030,
    )
    .with_file_import_id(FileImportId {
        value: "3f8f0e0a-8c52-5c2e-9e42-d0c2c0e6b1a0".to_owned(),
    })
    .with_provider_account(ProviderAccountRef {
        account: Some(provider_account_ref::Account::SlackTeamId("T123".to_owned())),
    });

    let signed = client.sign(&fetch).unwrap();
    let context = signed
        .headers()
        .iter()
        .find(|(name, _)| name == "trogon-connection-context")
        .map(|(_, value)| URL_SAFE_NO_PAD.decode(value).unwrap())
        .unwrap();
    let context =
        trogonai_connections_proto::access::v1alpha1::ProxyRequestContext::decode_from_slice(&context).unwrap();

    assert_eq!(
        context.file_import_id.as_option().map(|id| id.value.as_str()),
        Some("3f8f0e0a-8c52-5c2e-9e42-d0c2c0e6b1a0")
    );
    assert_eq!(
        context
            .provider_account
            .as_option()
            .and_then(|account| account.account.as_ref()),
        Some(&provider_account_ref::Account::SlackTeamId("T123".to_owned()))
    );
}
