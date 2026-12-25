#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::execution::http_ingress::IngressFailure;
use crate::execution::response_policy::{LINEAR_RESPONSE_POLICY_ID, LINEAR_RESPONSE_POLICY_SHA256};
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::{Duration, SystemTime};
use trogonai_proto::connections::catalog::v1alpha1::ResponsePolicyId;
use trogonai_proto::connections::types::v1alpha1::Digest;

use crate::acquisition::CredentialMaterial;

use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use nkeys::XKey;
use sha2::{Digest as _, Sha256};
use trogonai_proto::connections::catalog::v1alpha1::{
    ApiDestination, CredentialHeader, CredentialInjection, ProxyProfile, ResponsePolicyRef,
    api_destination::Authentication as ApiDestinationAuthentication, credential_injection::Placement,
};
use trogonai_proto::connections::types::v1alpha1::{
    AccessExpiry, ApiDestinationId, ConnectionGrantId, ConnectionGrantRef, CredentialRoleName, HttpMethod,
    HttpRequestRule, HttpTransportProfile, ProjectResourceParent, ProxyBinding, ProxyBindingId,
    access_expiry::Evidence as AccessExpiryEvidence,
};
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_proto::projects::projects::v1alpha1::ProjectId;
use trogonai_proto::secrets::broker::v1alpha1::{
    AcquiredAccessMetadata, AcquisitionId, AcquisitionRef, BasicCredential, CredentialReply, SealedCredentialReply,
    credential_reply,
};
use zeroize::Zeroizing;

use super::*;
use crate::acquisition::{BrokerServiceXkey, ExecutorXkey, RequestDigest};

fn role() -> CredentialRoleName {
    CredentialRoleName {
        value: "access".to_owned(),
    }
}

fn grant_ref() -> ConnectionGrantRef {
    ConnectionGrantRef {
        grant_id: ConnectionGrantId {
            value: "grant-1".to_owned(),
        }
        .into(),
        resource_parent: ProjectResourceParent {
            project_id: ProjectId {
                value: "project-1".to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn binding(port: u16) -> AdmittedHttpBinding {
    AdmittedHttpBinding::new(
        ProxyBinding {
            binding_id: ProxyBindingId {
                value: "binding-1".to_owned(),
            }
            .into(),
            relay_origin: "http://relay.fixture".to_owned(),
            upstream: EgressHost {
                host: "127.0.0.1".to_owned(),
                port: u32::from(port),
            }
            .into(),
            credential_role: role().into(),
            api_destination_id: ApiDestinationId {
                value: "api".to_owned(),
            }
            .into(),
            transport_profile: HttpTransportProfile::HTTP_TRANSPORT_PROFILE_FINITE_BUFFERED_HTTPS_V1.into(),
        },
        grant_ref(),
        1,
    )
    .unwrap()
}

fn profile(port: u16, placement: Placement) -> ProxyProfile {
    ProxyProfile {
        credential_injections: vec![CredentialInjection {
            role: role().into(),
            placement: Some(placement),
        }],
        api_destinations: vec![ApiDestination {
            id: ApiDestinationId {
                value: "api".to_owned(),
            }
            .into(),
            upstream: EgressHost {
                host: "127.0.0.1".to_owned(),
                port: u32::from(port),
            }
            .into(),
            default_for_authentication: true,
            authentication: Some(ApiDestinationAuthentication::CredentialRole(Box::new(role()))),
            file_import_rules: MessageField::none(),
        }],
        transport_profile: HttpTransportProfile::HTTP_TRANSPORT_PROFILE_FINITE_BUFFERED_HTTPS_V1.into(),
        ..Default::default()
    }
}

fn effect(port: u16, placement: Placement) -> HttpEffect {
    configured_effect(&binding(port), profile(port, placement)).unwrap()
}

fn credential(material: CredentialMaterial) -> VerifiedCredential {
    let broker = XKey::new();
    let executor = ExecutorXkey::generate();
    let recipient = XKey::from_public_key(&executor.public_key()).unwrap();
    let acquisition_ref = AcquisitionRef {
        tenant_id: NodeId {
            value: "tenant-1".to_owned(),
        }
        .into(),
        resource_parent: ProjectResourceParent {
            project_id: ProjectId {
                value: "project-1".to_owned(),
            }
            .into(),
        }
        .into(),
        acquisition_id: AcquisitionId { sha256: vec![7; 32] }.into(),
    };
    let digest = RequestDigest::of(b"pinned request");
    let credential = match &material {
        CredentialMaterial::AccessCredential(value) => credential_reply::Credential::AccessCredential(value.to_vec()),
        CredentialMaterial::ApiKey(value) => credential_reply::Credential::ApiKey(value.to_vec()),
        CredentialMaterial::Basic { username, password } => {
            credential_reply::Credential::Basic(Box::new(BasicCredential {
                username: username.to_vec(),
                password: password.to_vec(),
            }))
        }
    };
    let reply = CredentialReply {
        acquisition_ref: acquisition_ref.clone().into(),
        request_digest: digest.as_digest().clone().into(),
        access_metadata: AcquiredAccessMetadata {
            credential_generation: 1,
            provider_expiry: AccessExpiry {
                evidence: Some(AccessExpiryEvidence::Unknown(Box::default())),
            }
            .into(),
            valid_until: Timestamp {
                seconds: 4_000_000_000,
                nanos: 0,
                ..Default::default()
            }
            .into(),
        }
        .into(),
        credential: Some(credential),
    };
    let sealed = broker.seal(&reply.encode_to_vec(), &recipient).unwrap();
    VerifiedCredential::open(
        &SealedCredentialReply {
            xkey_sealed_reply: sealed,
        },
        &digest,
        &acquisition_ref,
        &executor,
        &BrokerServiceXkey::from_public_key(&broker.public_key()).unwrap(),
        SystemTime::now(),
    )
    .unwrap()
}

fn signed_headers(body: &[u8], extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let digest = STANDARD.encode(Sha256::digest(body));
    let mut headers = vec![
        ("trogon-connection-context".to_owned(), "context".to_owned()),
        ("content-digest".to_owned(), format!("sha-256=:{digest}:")),
        ("signature".to_owned(), "connection=:c2ln:".to_owned()),
        ("signature-input".to_owned(), "connection=();created=1".to_owned()),
        ("accept-encoding".to_owned(), "identity".to_owned()),
        ("content-type".to_owned(), "application/json".to_owned()),
    ];
    headers.extend(
        extra
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
    );
    headers
}

fn request<'a>(
    method: &'a str,
    path_query: &'a str,
    headers: &'a [(String, String)],
    body: &'a [u8],
) -> HttpAdmissionRequest<'a> {
    let target = format!("http://relay.fixture/v1/connection-proxy{path_query}");
    HttpAdmissionRequest::new(method, Box::leak(target.into_boxed_str()), headers, body)
}

fn serve_capture(response: Vec<u8>) -> (u16, mpsc::Receiver<Vec<u8>>, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sender, receiver) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut data = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            let read = stream.read(&mut buffer).unwrap_or(0);
            if read == 0 {
                break;
            }
            data.extend_from_slice(&buffer[..read]);
            if let Some(header_end) = find_subslice(&data, b"\r\n\r\n") {
                let content_length = String::from_utf8_lossy(&data[..header_end])
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if data.len() >= header_end + 4 + content_length {
                    break;
                }
            }
        }
        sender.send(data).unwrap();
        stream.write_all(&response).unwrap();
        stream.flush().unwrap();
    });
    (port, receiver, handle)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn storage_redirect_profile(port: u16) -> (AdmittedHttpBinding, ProxyProfile) {
    let mut proxy = binding(port).binding().clone();
    proxy.credential_role = MessageField::none();
    let rules = HttpRequestRestrictions {
        rules: vec![HttpRequestRule {
            host: proxy.upstream.clone(),
            methods: vec![HttpMethod::Get.into()],
            path_prefix: "/assets".to_owned(),
        }],
    };
    let binding = AdmittedHttpBinding::new_file_import(proxy, grant_ref(), 1)
        .unwrap()
        .with_restrictions(vec![rules.clone()]);
    let mut profile = profile(port, Placement::Bearer(Box::default()));
    profile.credential_injections.clear();
    let destination = &mut profile.api_destinations[0];
    destination.authentication = Some(ApiDestinationAuthentication::Anonymous(Box::default()));
    destination.file_import_rules = rules.into();
    (binding, profile)
}

fn configured_effect(binding: &AdmittedHttpBinding, profile: ProxyProfile) -> Result<HttpEffect, HttpEffectError> {
    HttpEffect::new(
        binding.clone(),
        profile,
        Vec::new(),
        EgressPolicy::loopback_fixture(),
        TransportLimits::platform(),
        Arc::new(ConcurrencyBudget::default()),
    )
}

#[tokio::test]
async fn storage_redirect_download_sends_only_the_approved_request_without_credentials() {
    let (port, captured, server) = serve_capture(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec());
    let (binding, profile) = storage_redirect_profile(port);
    let effect = configured_effect(&binding, profile).unwrap();
    let headers = signed_headers(b"", &[]);
    let response = effect
        .dispatch(&binding, request("GET", "/assets/file?dl=1", &headers, b""), None)
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
    assert_eq!(response.body(), b"ok");
    let wire = String::from_utf8(captured.recv().unwrap())
        .unwrap()
        .to_ascii_lowercase();
    assert!(wire.starts_with("get /assets/file?dl=1 http/1.1\r\n"));
    for name in [
        "authorization",
        "cookie",
        "signature",
        "trogon-connection-context",
        "content-digest",
    ] {
        assert!(!wire.contains(name));
    }
    server.join().unwrap();
}

#[test]
fn storage_redirect_destination_requires_explicit_authentication_and_import_rules() {
    let (redirect, mut release) = storage_redirect_profile(9);
    let credentialed = binding(9);
    assert!(matches!(
        configured_effect(&credentialed, release.clone()),
        Err(HttpEffectError::Transport(TransportError::DestinationNotAdmitted))
    ));
    assert!(matches!(
        configured_effect(&redirect, profile(9, Placement::Bearer(Box::default()))),
        Err(HttpEffectError::Transport(TransportError::DestinationNotAdmitted))
    ));
    release.api_destinations[0].file_import_rules = MessageField::none();
    assert!(matches!(
        configured_effect(&redirect, release.clone()),
        Err(HttpEffectError::Transport(TransportError::RestrictionDenied))
    ));
    release.api_destinations[0].authentication = None;
    assert!(matches!(
        configured_effect(&redirect, release),
        Err(HttpEffectError::Transport(TransportError::DestinationNotAdmitted))
    ));
}

#[test]
fn storage_redirect_requests_reject_other_paths_methods_and_credential_headers() {
    let (redirect, mut release) = storage_redirect_profile(9);
    release.credential_injections.push(CredentialInjection {
        role: role().into(),
        placement: Some(Placement::Header(Box::new(CredentialHeader {
            name: "x-api-key".to_owned(),
            prefix: None,
        }))),
    });
    let effect = configured_effect(&redirect, release).unwrap();
    let headers = signed_headers(b"", &[]);
    for (method, path) in [("GET", "/assets-other"), ("POST", "/assets/file")] {
        assert!(matches!(
            effect.validate_request(&redirect, &request(method, path, &headers, b"")),
            Err(HttpEffectError::Transport(TransportError::RestrictionDenied))
        ));
    }
    for name in ["authorization", "cookie", "X-Api-Key"] {
        let headers = signed_headers(b"", &[(name, "caller")]);
        assert!(matches!(
            effect.validate_request(&redirect, &request("GET", "/assets/file", &headers, b"")),
            Err(HttpEffectError::Transport(TransportError::ForbiddenHeader))
        ));
    }
    assert!(matches!(
        effect.validate_request(&binding(9), &request("GET", "/assets/file", &headers, b"")),
        Err(HttpEffectError::AuthorityMismatch)
    ));
}

#[tokio::test]
async fn storage_redirect_dispatch_rejects_expired_grants_and_credential_mode_mismatches() {
    let (redirect, release) = storage_redirect_profile(9);
    let storage_redirect_effect = configured_effect(&redirect, release).unwrap();
    let headers = signed_headers(b"", &[]);
    let download = || request("GET", "/assets/file", &headers, b"");
    let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
        b"fixture".to_vec(),
    )));
    assert!(matches!(
        storage_redirect_effect
            .dispatch(&redirect, download(), Some(&credential))
            .await,
        Err(HttpEffectError::AuthorityMismatch)
    ));
    assert!(matches!(
        storage_redirect_effect
            .dispatch(&redirect.with_grant_expiry(1), download(), None)
            .await,
        Err(HttpEffectError::DeadlineExceeded)
    ));
    let credentialed = effect(9, Placement::Bearer(Box::default()));
    assert!(matches!(
        credentialed.dispatch(&binding(9), download(), None).await,
        Err(HttpEffectError::AuthorityMismatch)
    ));
}

#[tokio::test]
async fn bearer_injection_preserves_the_signed_request() {
    let (port, captured, server) = serve_capture(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec());
    let effect = effect(port, Placement::Bearer(Box::default()));
    let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
        b"test-token".to_vec(),
    )));
    let body = br#"{"title":"hello"}"#;
    let headers = signed_headers(body, &[("x-end-to-end", "kept")]);
    let request = request("POST", "/v1/issues?limit=1", &headers, body);

    let response = effect
        .dispatch(&binding(port), request, Some(&credential))
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
    assert_eq!(response.body(), b"ok");
    assert!(
        response
            .headers()
            .iter()
            .any(|(name, value)| { name == "trogon-connection-response" && value.as_slice() == b"upstream" })
    );
    let captured = String::from_utf8(captured.recv().unwrap()).unwrap();
    let lower = captured.to_ascii_lowercase();
    assert!(lower.starts_with("post /v1/issues?limit=1 http/1.1\r\n"));
    assert!(lower.contains("authorization: bearer test-token\r\n"));
    assert!(lower.contains("x-end-to-end: kept\r\n"));
    assert!(!lower.contains("trogon-connection-context"));
    assert!(!lower.contains("content-digest"));
    assert!(!lower.contains("signature:"));
    assert!(captured.ends_with("{\"title\":\"hello\"}"));
    let _ = server.join();
}

#[tokio::test]
async fn basic_injection_uses_the_released_pair() {
    let (port, captured, server) = serve_capture(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec());
    let effect = effect(port, Placement::Basic(Box::default()));
    let credential = credential(CredentialMaterial::Basic {
        username: Zeroizing::new(b"user".to_vec()),
        password: Zeroizing::new(b"pass".to_vec()),
    });
    let headers = signed_headers(b"", &[]);
    let request = request("GET", "/resource", &headers, b"");

    let response = effect
        .dispatch(&binding(port), request, Some(&credential))
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
    let captured = String::from_utf8(captured.recv().unwrap()).unwrap();
    assert!(captured.contains("Basic dXNlcjpwYXNz"));
    let _ = server.join();
}

#[tokio::test]
async fn reviewed_header_injection_uses_its_prefix() {
    let (port, captured, server) = serve_capture(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec());
    let effect = effect(
        port,
        Placement::Header(Box::new(CredentialHeader {
            name: "x-api-key".to_owned(),
            prefix: Some("Token ".to_owned()),
        })),
    );
    let credential = credential(CredentialMaterial::ApiKey(Zeroizing::new(b"key-123".to_vec())));
    let headers = signed_headers(b"", &[]);
    let request = request("GET", "/resource", &headers, b"");

    let response = effect
        .dispatch(&binding(port), request, Some(&credential))
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
    let captured = String::from_utf8(captured.recv().unwrap()).unwrap();
    assert!(captured.to_ascii_lowercase().contains("x-api-key: token key-123\r\n"));
    let _ = server.join();
}

#[tokio::test]
async fn caller_supplied_injection_target_is_refused() {
    let (port, _captured, server) = serve_capture(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec());
    let effect = effect(
        port,
        Placement::Header(Box::new(CredentialHeader {
            name: "x-api-key".to_owned(),
            prefix: None,
        })),
    );
    let headers = signed_headers(b"", &[("x-api-key", "caller")]);
    let request = request("GET", "/resource", &headers, b"");

    let error = effect.prepare_request(&binding(port), &request).unwrap_err();

    assert!(matches!(
        error,
        HttpEffectError::Transport(TransportError::ForbiddenHeader)
    ));
    assert!(error.is_pre_dispatch());
    drop(server);
}

#[test]
fn material_must_match_the_reviewed_placement() {
    let effect = effect(9, Placement::Bearer(Box::default()));
    assert_eq!(binding(9).binding_id().value, "binding-1");
    assert!(effect.profiles.contains_key("binding-1"));
    assert!(effect.transport().limits().max_request_content > 0);
    let credential = credential(CredentialMaterial::Basic {
        username: Zeroizing::new(b"user".to_vec()),
        password: Zeroizing::new(b"pass".to_vec()),
    });
    let headers = signed_headers(b"", &[]);
    let request = request("GET", "/resource", &headers, b"");
    let prepared = effect.prepare_request(&binding(9), &request).unwrap();

    let error = effect
        .inject_credential(&binding(9), &prepared, &credential)
        .unwrap_err();

    assert!(matches!(error, HttpEffectError::CredentialPlacement));
}

#[test]
fn response_policy_fails_closed_at_construction() {
    let mut invalid_profile = profile(9, Placement::Bearer(Box::default()));
    invalid_profile.response_policy = ResponsePolicyRef::default().into();
    let error = HttpEffect::new(
        binding(9),
        invalid_profile,
        Vec::new(),
        EgressPolicy::loopback_fixture(),
        TransportLimits::platform(),
        Arc::new(ConcurrencyBudget::default()),
    )
    .unwrap_err();
    assert!(matches!(error, HttpEffectError::UnsupportedResponsePolicy));

    let mut linear_binding = binding(443).binding().clone();
    linear_binding.upstream = EgressHost {
        host: "api.linear.app".to_owned(),
        port: 443,
    }
    .into();
    let mut linear_profile = profile(443, Placement::Bearer(Box::default()));
    linear_profile.api_destinations[0].upstream = linear_binding.upstream.clone();
    let error = HttpEffect::new(
        AdmittedHttpBinding::new(linear_binding, grant_ref(), 1).unwrap(),
        linear_profile,
        Vec::new(),
        EgressPolicy::reviewed(),
        TransportLimits::platform(),
        Arc::new(ConcurrencyBudget::default()),
    )
    .unwrap_err();
    assert!(matches!(error, HttpEffectError::UnsupportedResponsePolicy));
}

#[test]
fn response_policy_is_required_for_each_reviewed_host_in_binding_profiles() {
    let mut proxy = binding(443).binding().clone();
    proxy.upstream = EgressHost {
        host: "api.linear.app".to_owned(),
        port: 443,
    }
    .into();
    let mut profile = profile(443, Placement::Bearer(Box::default()));
    profile.api_destinations[0].upstream = proxy.upstream.clone();
    let result = HttpEffect::for_binding_profiles(
        vec![HttpEffectBinding::new(proxy, profile)],
        Vec::new(),
        EgressPolicy::reviewed(),
        TransportLimits::platform(),
        Arc::new(ConcurrencyBudget::default()),
    );
    assert!(matches!(result, Err(HttpEffectError::UnsupportedResponsePolicy)));
}

#[test]
fn response_policy_applies_only_to_the_binding_that_requires_it() {
    let linear_binding = AdmittedHttpBinding::new(
        ProxyBinding {
            binding_id: ProxyBindingId {
                value: "linear-binding".to_owned(),
            }
            .into(),
            relay_origin: "http://relay.fixture".to_owned(),
            upstream: EgressHost {
                host: "api.linear.app".to_owned(),
                port: 443,
            }
            .into(),
            credential_role: role().into(),
            api_destination_id: ApiDestinationId {
                value: "linear-api".to_owned(),
            }
            .into(),
            transport_profile: HttpTransportProfile::HTTP_TRANSPORT_PROFILE_FINITE_BUFFERED_HTTPS_V1.into(),
        },
        grant_ref(),
        1,
    )
    .unwrap();
    let other_binding = AdmittedHttpBinding::new(
        ProxyBinding {
            binding_id: ProxyBindingId {
                value: "other-binding".to_owned(),
            }
            .into(),
            relay_origin: "http://relay.fixture".to_owned(),
            upstream: EgressHost {
                host: "api.example.invalid".to_owned(),
                port: 443,
            }
            .into(),
            credential_role: role().into(),
            api_destination_id: ApiDestinationId {
                value: "other-api".to_owned(),
            }
            .into(),
            transport_profile: HttpTransportProfile::HTTP_TRANSPORT_PROFILE_FINITE_BUFFERED_HTTPS_V1.into(),
        },
        grant_ref(),
        1,
    )
    .unwrap();
    let mut linear_profile = profile(443, Placement::Bearer(Box::default()));
    linear_profile.api_destinations = vec![ApiDestination {
        id: ApiDestinationId {
            value: "linear-api".to_owned(),
        }
        .into(),
        upstream: linear_binding.binding().upstream.clone(),
        default_for_authentication: true,
        authentication: Some(ApiDestinationAuthentication::CredentialRole(Box::new(role()))),
        file_import_rules: MessageField::none(),
    }];
    linear_profile.response_policy = ResponsePolicyRef {
        policy_id: ResponsePolicyId {
            value: LINEAR_RESPONSE_POLICY_ID.to_owned(),
        }
        .into(),
        policy_digest: Digest {
            algorithm: "sha256".to_owned(),
            value: LINEAR_RESPONSE_POLICY_SHA256.to_vec(),
        }
        .into(),
    }
    .into();
    let mut other_profile = profile(443, Placement::Bearer(Box::default()));
    other_profile.api_destinations = vec![ApiDestination {
        id: ApiDestinationId {
            value: "other-api".to_owned(),
        }
        .into(),
        upstream: other_binding.binding().upstream.clone(),
        default_for_authentication: false,
        authentication: Some(ApiDestinationAuthentication::CredentialRole(Box::new(role()))),
        file_import_rules: MessageField::none(),
    }];
    let effect = HttpEffect::for_binding_profiles(
        vec![
            HttpEffectBinding::new(linear_binding.binding().clone(), linear_profile)
                .with_response_policy(ResponsePolicy::pinned()),
            HttpEffectBinding::new(other_binding.binding().clone(), other_profile),
        ],
        Vec::new(),
        EgressPolicy::loopback_fixture(),
        TransportLimits::platform(),
        Arc::new(ConcurrencyBudget::default()),
    )
    .unwrap();
    let headers = signed_headers(b"", &[]);

    effect
        .validate_request(&other_binding, &request("GET", "/v1/resources", &headers, b""))
        .expect("the Linear policy must not apply to another binding");
    assert!(
        effect
            .validate_request(&linear_binding, &request("GET", "/v1/resources", &headers, b""))
            .is_err()
    );
}

#[tokio::test]
async fn pinned_linear_policy_rejects_encoded_echo_in_a_filtered_header() {
    let material = b"fixture-token";
    let encoded = STANDARD.encode(material);
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nSet-Cookie: echo={encoded}\r\n\r\n{{}}"
    );
    let (port, _captured, server) = serve_capture(response.into_bytes());
    let binding = binding(port);
    let mut profile = profile(port, Placement::Bearer(Box::default()));
    profile.response_policy = ResponsePolicyRef {
        policy_id: ResponsePolicyId {
            value: LINEAR_RESPONSE_POLICY_ID.to_owned(),
        }
        .into(),
        policy_digest: Digest {
            algorithm: "sha256".to_owned(),
            value: LINEAR_RESPONSE_POLICY_SHA256.to_vec(),
        }
        .into(),
    }
    .into();
    let effect = HttpEffect::new(
        binding.clone(),
        profile,
        Vec::new(),
        EgressPolicy::loopback_fixture(),
        TransportLimits::platform(),
        Arc::new(ConcurrencyBudget::default()),
    )
    .unwrap();

    let body = b"{}";
    let headers = signed_headers(body, &[]);
    let wrong_path = request("POST", "/other", &headers, body);
    let error = effect.validate_request(&binding, &wrong_path).unwrap_err();
    assert!(matches!(
        error,
        HttpEffectError::Transport(TransportError::ResponsePolicy(ResponsePolicyError::RequestPath))
    ));
    assert!(error.is_pre_dispatch());

    let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(material.to_vec())));
    let error = effect
        .dispatch(&binding, request("POST", "/graphql", &headers, body), Some(&credential))
        .await
        .unwrap_err();
    let rejection = effect.response_rejection(&error).unwrap();
    assert_eq!(rejection, HttpResponseRejection::CredentialResponseRejected);
    assert_eq!(IngressFailure::from(rejection).status(), 502);
    server.join().unwrap();
}

#[test]
fn concurrency_budget_refuses_excess_without_queueing() {
    let budget = ConcurrencyBudget::new(1).unwrap();
    let first = budget.try_acquire("grant-1", 1).unwrap();
    assert!(matches!(
        budget.try_acquire("grant-1", 1).unwrap_err(),
        HttpEffectError::AtCapacity
    ));
    drop(first);
    assert!(budget.try_acquire("grant-1", 1).is_ok());

    let budget = ConcurrencyBudget::new(8).unwrap();
    let _first = budget.try_acquire("grant-1", 1).unwrap();
    assert!(budget.try_acquire("grant-1", 1).is_err());
    assert!(budget.try_acquire("grant-2", 1).is_ok());
}

#[test]
fn concurrency_budget_applies_changed_limits_after_in_flight_requests_drain() {
    let budget = ConcurrencyBudget::new(8).unwrap();
    let first = budget.try_acquire("grant-1", 2).unwrap();
    let second = budget.try_acquire("grant-1", 2).unwrap();

    assert!(matches!(
        budget.try_acquire("grant-1", 1),
        Err(HttpEffectError::AtCapacity)
    ));
    drop(first);
    assert!(matches!(
        budget.try_acquire("grant-1", 1),
        Err(HttpEffectError::AtCapacity)
    ));
    drop(second);

    let _new = budget.try_acquire("grant-1", 1).unwrap();
    assert!(matches!(
        budget.try_acquire("grant-1", 1),
        Err(HttpEffectError::AtCapacity)
    ));
}

#[tokio::test]
async fn credential_echoes_fail_the_effect() {
    let (port, _captured, server) =
        serve_capture(b"HTTP/1.1 200 OK\r\nContent-Length: 17\r\n\r\nprefix test-token".to_vec());
    let effect = effect(port, Placement::Bearer(Box::default()));
    let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
        b"test-token".to_vec(),
    )));
    let headers = signed_headers(b"", &[]);
    let request = request("GET", "/resource", &headers, b"");

    let error = effect
        .dispatch(&binding(port), request, Some(&credential))
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        HttpEffectError::ProviderResponse {
            source: TransportError::CredentialEcho,
            observation: ProviderResponseObservation {
                status: 200,
                response_bytes: 17
            },
        }
    ));
    assert!(error.is_response_rejection());
    assert!(!error.is_pre_dispatch());
    let _ = server.join();
}

#[tokio::test]
async fn grant_expiry_bounds_dispatch_before_any_network_call() {
    let (port, _captured, server) = serve_capture(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec());
    let effect =
        effect(port, Placement::Bearer(Box::default())).with_grant_expiry(SystemTime::now() - Duration::from_secs(1));
    let credential = credential(CredentialMaterial::AccessCredential(Zeroizing::new(
        b"test-token".to_vec(),
    )));
    let headers = signed_headers(b"", &[]);
    let request = request("GET", "/resource", &headers, b"");

    let error = effect
        .dispatch(&binding(port), request, Some(&credential))
        .await
        .unwrap_err();

    assert!(matches!(error, HttpEffectError::DeadlineExceeded));
    drop(server);
}
use buffa::MessageField;

mod model_sse_tests;
