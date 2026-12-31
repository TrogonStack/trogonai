#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::convert::Infallible;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use buffa::MessageField;
use serde_json::json;
use trogon_key_custody::OpenBaoTokenSource;
use trogon_key_custody::data_plane::{
    FileJwtAssertion, FileJwtAssertionError, JwtWorkloadCredentialError, OpenBaoDataPlaneAuth,
};
use trogon_key_custody::openbao_binding_validation::{
    OpenBaoAuthTransport, OpenBaoRegistrationTokenError, OpenBaoTokenScope,
};
use trogon_key_management_openbao::{
    ClientIdentity, JwtAssertionSource, PublicEgress, StaticJwtAssertion, SystemDnsResolver, no_redirect_client,
};
use trogon_std::ReadFile;
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const JWT: &str = "eyJhbGciOiJFZERTQSIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ3b3JrbG9hZCJ9.c2ln";
const ROTATED_JWT: &str = "eyJhbGciOiJFZERTQSIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJuZXh0In0.c2ln";

#[derive(Clone, Default)]
struct FakeFs {
    contents: Arc<Mutex<String>>,
}

impl FakeFs {
    fn new(contents: &str) -> Self {
        Self {
            contents: Arc::new(Mutex::new(contents.to_string())),
        }
    }

    fn set(&self, contents: &str) {
        *self.contents.lock().expect("contents") = contents.to_string();
    }
}

impl ReadFile for FakeFs {
    fn read_to_string(&self, _path: &Path) -> io::Result<String> {
        Ok(self.contents.lock().expect("contents").clone())
    }
}

#[derive(Clone)]
struct FixtureTransport {
    client: reqwest::Client,
}

impl FixtureTransport {
    fn new() -> Self {
        Self {
            client: no_redirect_client().expect("http client"),
        }
    }
}

impl OpenBaoAuthTransport for FixtureTransport {
    type Http = reqwest::Client;
    type Error = Infallible;

    async fn transport(
        &self,
        _access: &pb::OpenBaoTransitAccess,
        _identity: Option<ClientIdentity>,
    ) -> Result<Self::Http, Self::Error> {
        Ok(self.client.clone())
    }
}

fn jwt_access(endpoint: &str, role: &str, namespace: Option<&str>) -> pb::OpenBaoTransitAccess {
    pb::OpenBaoTransitAccess {
        endpoint: MessageField::some(pb::OpenBaoEndpoint {
            base_url: endpoint.to_string(),
        }),
        transit_mount: MessageField::some(pb::OpenBaoTransitMount {
            value: "transit".to_string(),
        }),
        authentication: MessageField::some(pb::OpenBaoAuthentication {
            method: Some(pb::open_bao_authentication::Method::Jwt(Box::new(
                pb::OpenBaoJwtAuthentication {
                    role: MessageField::some(pb::OpenBaoAuthRole {
                        value: role.to_string(),
                    }),
                },
            ))),
        }),
        trust_roots: vec![pb::TrustRoot {
            certificate: b"test-ca".to_vec(),
        }],
        namespace: match namespace {
            Some(value) => MessageField::some(pb::OpenBaoNamespace {
                value: value.to_string(),
            }),
            None => MessageField::none(),
        },
    }
}

fn certificate_access(endpoint: &str) -> pb::OpenBaoTransitAccess {
    let mut access = jwt_access(endpoint, "key-custody", None);
    access.authentication = MessageField::some(pb::OpenBaoAuthentication {
        method: Some(pb::open_bao_authentication::Method::Certificate(Box::new(
            pb::OpenBaoCertificateAuthentication {
                role: MessageField::some(pb::OpenBaoAuthRole {
                    value: "key-custody".to_string(),
                }),
            },
        ))),
    });
    access
}

fn login_mock(role: &'static str, token: &'static str) -> Mock {
    Mock::given(method("POST"))
        .and(path("/v1/auth/jwt/login"))
        .and(body_json(json!({"role": role, "jwt": "header.payload.signature"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "auth": {"client_token": token, "lease_duration": 300, "renewable": true}
        })))
        .expect(1)
}

#[tokio::test]
async fn data_plane_auth_uses_each_binding_endpoint_role_and_namespace() {
    let server_a = MockServer::start().await;
    let server_b = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/proxy/team/v1/auth/jwt/login"))
        .and(header("X-Vault-Namespace", "team-a"))
        .and(body_json(json!({"role": "role-a", "jwt": "header.payload.signature"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "auth": {"client_token": "token-a", "lease_duration": 300, "renewable": true}
        })))
        .expect(1)
        .mount(&server_a)
        .await;
    login_mock("role-b", "token-b").mount(&server_b).await;
    let auth = OpenBaoDataPlaneAuth::from_jwt(
        StaticJwtAssertion::new("header.payload.signature"),
        FixtureTransport::new(),
        Duration::from_secs(1),
    )
    .with_max_lease(Duration::from_secs(300));
    let debug = format!("{auth:?}");
    assert!(!debug.contains("header.payload.signature"));
    assert!(debug.contains("DataPlane"));
    let (transport, tokens) = auth.into_parts();
    assert_eq!(tokens.scope(), OpenBaoTokenScope::DataPlane);
    assert!(transport.transport(&jwt_access("", "", None), None).await.is_ok());

    let access_a = jwt_access(&format!("{}/proxy/team", server_a.uri()), "role-a", Some("team-a"));
    let access_b = jwt_access(&server_b.uri(), "role-b", None);
    assert_eq!(tokens.token(&access_a).await.expect("token a").as_str(), "token-a");
    assert_eq!(tokens.token(&access_b).await.expect("token b").as_str(), "token-b");
    assert_eq!(
        tokens.token(&access_a).await.expect("cached token a").as_str(),
        "token-a"
    );
}

#[tokio::test]
async fn data_plane_auth_refuses_certificate_access_without_fallback() {
    let server = MockServer::start().await;
    let auth = OpenBaoDataPlaneAuth::from_jwt(
        StaticJwtAssertion::new("header.payload.signature"),
        FixtureTransport::new(),
        Duration::from_secs(1),
    );
    let (_transport, tokens) = auth.into_parts();

    let error = tokens
        .token(&certificate_access(&server.uri()))
        .await
        .expect_err("certificate access must not use the JWT credential");
    assert!(matches!(
        error,
        OpenBaoRegistrationTokenError::Credential(JwtWorkloadCredentialError::CertificateUnsupported)
    ));
    assert!(server.received_requests().await.expect("requests").is_empty());
}

#[tokio::test]
async fn file_jwt_assertion_rotates_and_redacts() {
    let fs = Arc::new(FakeFs::new(&format!("  {JWT}\n")));
    let source = FileJwtAssertion::new("/var/run/secrets/openbao/jwt", fs.clone()).expect("source");
    assert_eq!(source.assertion().await.expect("assertion").as_str(), JWT);
    fs.set(&format!("{ROTATED_JWT}\n"));
    assert_eq!(
        source.assertion().await.expect("rotated assertion").as_str(),
        ROTATED_JWT
    );
    let debug = format!("{source:?}");
    assert!(debug.contains("/var/run/secrets/openbao/jwt"));
    assert!(!debug.contains(JWT));

    let empty = FileJwtAssertion::new("/var/run/secrets/openbao/empty", Arc::new(FakeFs::new(" \n")))
        .expect_err("empty assertion");
    assert!(matches!(empty, FileJwtAssertionError::Empty { .. }));
    let root_token = FileJwtAssertion::new("/var/run/secrets/openbao/root", Arc::new(FakeFs::new("hvs.root-token")))
        .expect_err("a non-JWT token must not be accepted as a workload assertion");
    assert!(matches!(root_token, FileJwtAssertionError::Invalid { .. }));
    let three_segment_token = FileJwtAssertion::new(
        "/var/run/secrets/openbao/root",
        Arc::new(FakeFs::new("root.token.value")),
    )
    .expect_err("three opaque segments are not a JWT");
    assert!(matches!(three_segment_token, FileJwtAssertionError::Invalid { .. }));

    let auth =
        OpenBaoDataPlaneAuth::from_jwt_with_egress(source, SystemDnsResolver, PublicEgress, Duration::from_secs(1))
            .with_max_lease(Duration::from_secs(60));
    let debug = format!("{auth:?}");
    assert!(!debug.contains(JWT));
    assert!(!debug.contains(ROTATED_JWT));
    let (_transport, tokens) = auth.into_parts();
    assert_eq!(tokens.scope(), OpenBaoTokenScope::DataPlane);
}
