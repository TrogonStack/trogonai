mod count_tokens_tests;
mod native_tests;

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tokio::sync::mpsc::{self, UnboundedSender};
use trogon_connector_relay::{
    AdmittedHttpBinding, AttestedConfirmationKey, DeciderJournal, HttpAdmission, HttpAdmissionRequest,
    SignedRelayRequest,
};
use trogon_decider_runtime::InMemoryStore;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ApiDestinationId, ConnectionGrantId, CredentialRoleName, Digest, HttpTransportProfile, ProjectResourceParent,
    ProxyBinding,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::*;
use uuid::Uuid;

const ORIGIN: &str = "https://relay.example.invalid";
const MODEL: &str = "gpt-4.1-2025-04-14";
const BODY: &[u8] =
    br#"{"model":"gpt-4.1-2025-04-14","input":"say hello","stream":false,"store":false,"max_output_tokens":4096}"#;
const CLAUDE: &str = "claude-sonnet-4-6";
const MESSAGE_BODY: &[u8] =
    br#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"say hello"}],"stream":false,"max_tokens":4096}"#;
const MESSAGE_REPLY: &str = r#"{
    "type":"message","role":"assistant","model":"claude-sonnet-4-6","stop_reason":"end_turn",
    "usage":{"input_tokens":3,"output_tokens":1},"content":[{"type":"text","text":"hello"}]
}"#;
const RESPONSE: &str = r#"{
    "object":"response","status":"completed","model":"gpt-4.1-2025-04-14",
    "error":null,"incomplete_details":null,
    "usage":{"input_tokens":3,"output_tokens":1},
    "output":[{"type":"message","status":"completed","role":"assistant",
               "content":[{"type":"output_text","text":"hello"}]}]
}"#;

#[derive(Clone)]
struct RecordingTransport {
    requests: UnboundedSender<SignedRelayRequest>,
    reply: Option<RelayFetchResponse>,
}

impl StreamTransport for RecordingTransport {
    async fn open_stream(&self, request: SignedRelayRequest) -> Result<ResponseBody, RelayError> {
        self.requests.send(request).unwrap();
        let body = self
            .reply
            .as_ref()
            .map(|reply| axum::body::Bytes::copy_from_slice(reply.body()));
        Ok(Box::pin(futures_util::stream::iter(body.map(Ok))))
    }
}

impl RelayTransport for RecordingTransport {
    type Error = RelayError;

    async fn send(&self, request: SignedRelayRequest) -> Result<RelayFetchResponse, Self::Error> {
        self.requests.send(request).unwrap();
        self.reply.clone().ok_or(RelayError::OutcomeUnknown)
    }
}

fn setup(
    reply: Option<RelayFetchResponse>,
) -> (
    OAuthRelay,
    RelayConfirmationKey,
    mpsc::UnboundedReceiver<SignedRelayRequest>,
) {
    let (requests, received) = mpsc::unbounded_channel();
    let key = RelayConfirmationKey::from_seed([7; 32]).unwrap();
    let relay = OAuthRelay::with_transport(
        ORIGIN.to_owned(),
        key.clone(),
        grant(),
        binding_id(),
        SystemTime::now() + MAX_LIFETIME,
        RecordingTransport { requests, reply },
    )
    .unwrap();
    (relay, key, received)
}

fn grant() -> ConnectionGrantRef {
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

fn binding_id() -> ProxyBindingId {
    ProxyBindingId {
        value: "binding-a".to_owned(),
    }
}

fn binding() -> ProxyBinding {
    ProxyBinding {
        binding_id: binding_id().into(),
        relay_origin: ORIGIN.to_owned(),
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

fn headers() -> Vec<(String, Vec<u8>)> {
    vec![
        ("trogon-connection-response".to_owned(), b"upstream".to_vec()),
        ("content-type".to_owned(), b"application/json; charset=utf-8".to_vec()),
    ]
}

#[tokio::test]
async fn relay_admits_signed_finite_and_streaming_session_requests() {
    signed_request(PersonalProtocol::Responses, MODEL, BODY, RESPONSE, "/v1/responses").await;
    signed_request(
        PersonalProtocol::Messages,
        CLAUDE,
        MESSAGE_BODY,
        MESSAGE_REPLY,
        "/v1/messages",
    )
    .await;
}

async fn signed_request(protocol: PersonalProtocol, model: &str, body: &[u8], response: &str, path: &str) {
    for streaming in [false, true] {
        let encoded = std::str::from_utf8(body)
            .unwrap()
            .replace("\"stream\":false", &format!("\"stream\":{streaming}"));
        let body = encoded.as_bytes();
        let key = RelayConfirmationKey::from_seed([7; 32]).unwrap();
        let expiry = SystemTime::now() + Duration::from_secs(120);
        let (requests, mut received) = mpsc::unbounded_channel();
        let relay = OAuthRelay::with_transport(
            ORIGIN.to_owned(),
            key.clone(),
            grant(),
            binding_id(),
            expiry,
            RecordingTransport {
                requests,
                reply: Some(RelayFetchResponse::new(200, headers(), response.as_bytes().to_vec())),
            },
        )
        .unwrap();
        let invocation = Uuid::from_u128(1);
        let mut binding = binding();
        if streaming {
            binding.transport_profile = HttpTransportProfile::ModelSseHttpsV1.into();
            assert!(matches!(
                relay
                    .dispatch(&PrimaryInvocation { id: invocation, body }, model, protocol, true)
                    .await,
                Ok(OAuthReply::Streaming(_))
            ));
        } else {
            let done = relay
                .complete(&PrimaryInvocation { id: invocation, body }, model, protocol)
                .await
                .unwrap();
            assert_eq!(done.content.as_deref(), Some("hello"));
            assert_eq!(done.usage.input_tokens, Some(3));
            assert_eq!(done.usage.output_tokens, Some(1));
        }
        let signed = received.try_recv().unwrap();
        assert!(received.is_empty());
        assert_eq!(signed.method(), "POST");
        assert_eq!(signed.url(), format!("{ORIGIN}/v1/connection-proxy{path}"));
        assert!(
            !signed
                .headers()
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        );
        assert_eq!(signed.body(), body);
        assert_admitted(&signed, binding, &key, expiry, invocation).await;
    }
}

async fn assert_admitted(
    signed: &SignedRelayRequest,
    binding: ProxyBinding,
    key: &RelayConfirmationKey,
    expiry: SystemTime,
    invocation: Uuid,
) {
    let admission = HttpAdmission::new(
        DeciderJournal::new(InMemoryStore::new()),
        "fixture-tenant",
        AdmittedHttpBinding::new(binding, grant(), 1).unwrap(),
        AttestedConfirmationKey::from_public_jwk(key.public_jwk()).unwrap(),
        &Digest {
            algorithm: "sha256".to_owned(),
            value: URL_SAFE_NO_PAD.decode(key.key_id()).unwrap(),
        },
        i64::try_from(expiry.duration_since(UNIX_EPOCH).unwrap().as_secs()).unwrap(),
    )
    .unwrap();
    let request = HttpAdmissionRequest::new(signed.method(), signed.url(), signed.headers(), signed.body());
    let claimed = admission.admit(&request, 7).await.unwrap();
    assert_eq!(claimed.invocation_id().value, invocation.to_string());
    assert_eq!(claimed.binding_ref().grant_ref.as_option(), Some(&grant()));
    assert_eq!(claimed.binding_ref().binding_id.as_option(), Some(&binding_id()));
}

#[tokio::test]
async fn rejects_invalid_input_locally_and_does_not_retry_uncertain_delivery() {
    let (requests, received) = mpsc::unbounded_channel();
    let mut relay = OAuthRelay::with_transport(
        ORIGIN.to_owned(),
        RelayConfirmationKey::from_seed([7; 32]).unwrap(),
        grant(),
        binding_id(),
        SystemTime::now() + MAX_LIFETIME,
        RecordingTransport { requests, reply: None },
    )
    .unwrap();
    let id = Uuid::from_u128(2);
    for (id, model, body) in [(Uuid::nil(), MODEL, BODY), (id, "gpt-4.1", BODY), (id, MODEL, b"{}")] {
        assert_eq!(
            relay
                .complete(&PrimaryInvocation { id, body }, model, PersonalProtocol::Responses)
                .await,
            Err(RelayError::Request)
        );
    }
    let canonical = std::str::from_utf8(MESSAGE_BODY).unwrap();
    for body in [
        std::str::from_utf8(BODY).unwrap().to_owned(),
        canonical.replace(CLAUDE, "claude-opus-4-6"),
        canonical.replace("false", "true"),
        canonical.replace("4096", "4097"),
        canonical.replace("say hello", "  "),
        canonical.replace("say hello", &"a".repeat(3073)),
        canonical.replace(r#""stream""#, r#""tools":[],"stream""#),
    ] {
        let attempt = PrimaryInvocation {
            id,
            body: body.as_bytes(),
        };
        assert_eq!(
            relay.complete(&attempt, CLAUDE, PersonalProtocol::Messages).await,
            Err(RelayError::Request)
        );
    }
    let invocation = PrimaryInvocation { id, body: BODY };
    assert!(received.is_empty());
    assert_eq!(
        relay.complete(&invocation, MODEL, PersonalProtocol::Responses).await,
        Err(RelayError::OutcomeUnknown)
    );
    assert_eq!(received.len(), 1);
    relay.expires_at = UNIX_EPOCH;
    assert_eq!(
        relay.complete(&invocation, MODEL, PersonalProtocol::Responses).await,
        Err(RelayError::Expired)
    );
    assert_eq!(received.len(), 1);
}

#[test]
fn proof_cannot_outlive_the_grant_or_the_relay_limit() {
    let now = UNIX_EPOCH + Duration::from_secs(100);
    assert_eq!(proof_window(now, now), Err(RelayError::Expired));
    assert_eq!(
        proof_window(now, now + Duration::from_millis(100)),
        Err(RelayError::Expired)
    );
    assert_eq!(proof_window(now, now + Duration::from_secs(5)), Ok((100, 105)));
    assert_eq!(proof_window(now, now + Duration::from_secs(120)), Ok((100, 160)));
}

#[test]
fn requires_unambiguous_upstream_json() {
    let mut duplicate = headers();
    duplicate.push(("Trogon-Connection-Response".to_owned(), b"upstream".to_vec()));
    let mut failure = headers();
    failure.push(("trogon-connection-failure".to_owned(), b"refused".to_vec()));
    let mut compressed = headers();
    compressed.push(("content-encoding".to_owned(), b"gzip".to_vec()));
    for (status, fields) in [
        (201, headers()),
        (502, headers()),
        (200, vec![]),
        (200, headers().into_iter().skip(1).collect()),
        (200, duplicate),
        (200, failure),
        (200, compressed),
    ] {
        let count = RelayFetchResponse::new(status, fields.clone(), br#"{"input_tokens":3}"#.to_vec());
        assert_eq!(response::input_tokens(count), Err(RelayError::Response));
        let reply = RelayFetchResponse::new(status, fields, RESPONSE.as_bytes().to_vec());
        assert_eq!(
            response::assistant_text(reply, MODEL, PersonalProtocol::Responses),
            Err(RelayError::Response)
        );
    }
}

#[test]
fn rejects_incomplete_wrong_or_oversized_responses() {
    for body in [
        "{".to_owned(),
        RESPONSE.replace(MODEL, "another-model"),
        RESPONSE.replace("completed", "incomplete"),
        RESPONSE.replace("assistant", "user"),
        RESPONSE.replace("output_text", "refusal"),
        RESPONSE.replace("hello", " "),
        RESPONSE.replace("null", "{}"),
        RESPONSE.replace("\"output_tokens\":1", "\"output_tokens\":4097"),
        RESPONSE.replace("usage", "unexpected"),
        RESPONSE.replace(r#"{"input_tokens":3,"output_tokens":1}"#, "[3,1]"),
        RESPONSE.replace(r#""output_tokens":1"#, r#""output_tokens":2,"output_tokens":1"#),
        RESPONSE.replace(
            r#""text":"hello"}"#,
            r#""text":"hello"},{"type":"output_text","text":"extra"}"#,
        ),
        format!("{RESPONSE}{}", " ".repeat(constants::MAX_RESPONSE_BYTES)),
    ] {
        let reply = RelayFetchResponse::new(200, headers(), body.into_bytes());
        assert_eq!(
            response::assistant_text(reply, MODEL, PersonalProtocol::Responses),
            Err(RelayError::Response)
        );
    }
}

#[test]
fn relay_requires_a_canonical_https_origin_and_a_pinned_grant() {
    let configure = |origin: &str, grant, binding, expiry| {
        let (requests, _) = mpsc::unbounded_channel();
        OAuthRelay::with_transport(
            origin.to_owned(),
            RelayConfirmationKey::from_seed([7; 32]).unwrap(),
            grant,
            binding,
            expiry,
            RecordingTransport { requests, reply: None },
        )
    };
    let expiry = SystemTime::now() + MAX_LIFETIME;
    for origin in [
        "http://relay.example.invalid",
        "https://relay.example.invalid/path",
        "https://relay.example.invalid?mode=test",
    ] {
        assert!(matches!(
            configure(origin, grant(), binding_id(), expiry),
            Err(RelayError::Configuration)
        ));
    }
    assert!(matches!(
        configure(ORIGIN, ConnectionGrantRef::default(), binding_id(), expiry),
        Err(RelayError::Configuration)
    ));
    assert!(matches!(
        configure(ORIGIN, grant(), ProxyBindingId::default(), expiry),
        Err(RelayError::Configuration)
    ));
    assert!(matches!(
        configure(ORIGIN, grant(), binding_id(), UNIX_EPOCH),
        Err(RelayError::Expired)
    ));
}
