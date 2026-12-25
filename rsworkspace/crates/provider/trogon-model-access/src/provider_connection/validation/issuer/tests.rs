use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream::stream::Config;
use buffa::{Message, MessageField};
use nkeys::KeyPair;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::rustls::{
    ClientConfig, RootCertStore, ServerConfig,
    pki_types::{PrivatePkcs8KeyDer, ServerName},
};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use trogon_credential_domain::{CredentialId, CredentialKey, CredentialOwnerId, CredentialVersion, RuntimeServiceId};
use trogon_decider_runtime::CommandId;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secrets_client::{FakeOutcome, FakeSecretsService, ReleaseClient, ReleaseClientConfig, RuntimeService};
use trogon_std::{SecretString, time::SystemClock};
use trogonai_proto::agents::agents::v1alpha1::Digest;
use trogonai_proto::secrets::v1alpha1::SecretRef;

use super::super::PROVIDER_VALIDATION_SUBJECTS;
use super::*;
use crate::provider_connection::commands::domain::{CredentialBindingId, ProviderConnectionId};
use crate::provider_connection::credential_release::{ModelCredentialMapping, ModelCredentialMappings};
use crate::provider_connection::tests::{register_command, registration};
use crate::provider_connection::{anthropic, bedrock, chat_completions};

#[test]
fn anthropic_approval_uses_the_messages_model_validator() {
    let approve = |model: &str| {
        ApprovedModel::anthropic(
            model.to_owned(),
            "claude".to_owned(),
            "approved".to_owned(),
            Sha256Digest::of(b"approved catalog definition"),
        )
    };
    for pinned in [
        "claude-sonnet-4-5-20250929",
        "claude-opus-4-20250514",
        "claude-sonnet-4-6",
    ] {
        assert!(approve(pinned).is_ok(), "{pinned}");
    }
    for refused in [
        "claude-3-7-sonnet-20250219",
        "claude-internal-20250101",
        "claude-sonnet-4-5",
        "claude-sonnet-4-5-20250230",
    ] {
        assert!(
            matches!(approve(refused), Err(ProviderProbeError::InvalidApproval)),
            "{refused}"
        );
    }
}

#[test]
fn admits_only_a_dated_model_in_the_independent_catalog() {
    let approved = ApprovedOpenAiModel::new(
        "gpt-4.1-2025-04-14".to_owned(),
        "gpt-4.1".to_owned(),
        "2025-04-14".to_owned(),
        Sha256Digest::of(b"approved catalog definition"),
    )
    .unwrap();

    for invalid in [
        "gpt-4.1",
        "gpt-4.1-2025-02-29",
        "gpt-4.1-2024-04-31",
        "gpt-4.1-2025-13-01",
    ] {
        assert!(matches!(
            ApprovedOpenAiModel::new(
                invalid.to_owned(),
                "gpt-4.1".to_owned(),
                "2025-04-14".to_owned(),
                approved.catalog_digest.clone(),
            ),
            Err(OpenAiValidationError::InvalidApproval)
        ));
    }

    let mut route = ResponsesRoute {
        connection_id: "openai-connection",
        binding_id: "bound-credential",
        configuration_digest: Sha256Digest::of(b"configuration"),
        binding_digest: Sha256Digest::of(b"binding"),
        provider: "openai",
        protocol: v1alpha1::ProviderProtocol::OpenaiResponses,
        base_url: OPENAI_BASE_URL,
        served_model: &approved.served_model,
        provider_revision: None,
        catalog_model_id: &approved.catalog_model_id,
        catalog_version: &approved.catalog_version,
        catalog_digest: approved.catalog_digest.clone(),
        provider_subject: SubjectEvidence::Unavailable,
        output_limit_field: None,
    };
    assert!(approved.permits(&route));

    route.base_url = "https://proxy.example/v1";
    assert!(!approved.permits(&route));
    route.base_url = OPENAI_BASE_URL;
    route.provider_revision = Some("different-revision");
    assert!(!approved.permits(&route));
    route.provider_revision = Some(&approved.served_model);
    assert!(approved.permits(&route));
    route.output_limit_field = Some(chat_completions::OutputLimitField::MaxTokens);
    assert!(approved.permits(&route));

    route.catalog_digest = Sha256Digest::of(b"uncatalogued definition");
    assert!(!approved.permits(&route));
    route.catalog_digest = approved.catalog_digest.clone();
    route.provider_subject = SubjectEvidence::Fingerprint {
        value: "configured-subject".to_owned(),
    };
    assert!(!approved.permits(&route));
}

#[test]
fn sends_a_bounded_non_streaming_probe_and_rejects_unproven_models() {
    let uri = OPENAI_RESPONSES_URI.parse().unwrap();
    let model = "gpt-4.1-2025-04-14";
    let request = probe_request(&uri, model).unwrap();
    let body: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
    assert_eq!(request.uri(), &uri);
    assert_eq!(body.get("model").and_then(serde_json::Value::as_str), Some(model));
    assert_eq!(body.get("store").and_then(serde_json::Value::as_bool), Some(false));
    assert_eq!(body.get("stream").and_then(serde_json::Value::as_bool), Some(false));
    assert_eq!(
        body.get("max_output_tokens").and_then(serde_json::Value::as_u64),
        Some(u64::from(MAX_OUTPUT_TOKENS))
    );
    assert!(body.get("tools").is_none());

    assert!(verify_probe(br#"{"model":"gpt-4.1-2025-04-14","status":"completed"}"#, model).is_ok());
    let rejected = [
        br#"{"model":"gpt-4.1","status":"completed"}"#.as_slice(),
        br#"{"model":"gpt-4.1-2025-04-14","status":"incomplete"}"#.as_slice(),
        br#"{"model":"gpt-4.1-2025-04-14"}"#.as_slice(),
        br#"{"model":"gpt-4.1-2025-04-14","model":"gpt-4.1","status":"completed"}"#.as_slice(),
    ];
    assert!(
        rejected
            .iter()
            .all(|body| matches!(verify_probe(body, model), Err(OpenAiValidationError::Response)))
    );
}

#[tokio::test]
async fn validates_a_pending_route_and_issues_the_attested_credential_version() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream_name = "PROVIDER_OPENAI_ISSUER_TEST";
    let subject_prefix = "model-access.events.provider-connections";
    for (name, scope) in [
        (stream_name, format!("{subject_prefix}.*.*")),
        (PROVIDER_VALIDATION_STREAM, PROVIDER_VALIDATION_SUBJECTS.to_owned()),
    ] {
        js.create_stream(Config {
            name: name.to_owned(),
            subjects: vec![scope],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .unwrap();
    }
    let management = ProviderConnectionManagement::open(js.clone(), stream_name, subject_prefix)
        .await
        .unwrap();
    let receipts = ProviderValidationReceipts::open(&js).await.unwrap();
    let model = "gpt-4.1-2025-04-14";
    let reference = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let registration = validator_registration(model, reference);
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let connection = ProviderConnectionId::try_from(registration.id.as_option().unwrap()).unwrap();
    let binding = registration.initial_binding.as_option().unwrap();
    let binding_id = CredentialBindingId::try_from(binding.id.as_option().unwrap()).unwrap();
    let route = ModelCredentialBinding::new(tenant.clone(), connection.clone(), binding_id);

    let version = CredentialVersion::new(7).unwrap();
    let fake = FakeSecretsService::new();
    fake.script(FakeOutcome::release_static_version(
        SecretString::new("fixture-value").unwrap(),
        SystemTime::now() + Duration::from_secs(60),
        version,
    ));
    let mapping = ModelCredentialMapping::new(
        route.clone(),
        Sha256Digest::of(&registration.configuration_bytes),
        Sha256Digest::of(&binding.configuration_bytes),
        SecretRef {
            id: reference.to_owned(),
        },
        CredentialKey::new(
            CredentialOwnerId::new("fixture-owner").unwrap(),
            CredentialId::new(Uuid::new_v4().to_string()).unwrap(),
        ),
    )
    .unwrap();
    let validator_service = RuntimeService::new(&RuntimeServiceId::new("provider-validator").unwrap()).unwrap();
    let model_service = RuntimeService::new(&RuntimeServiceId::new("model-access").unwrap()).unwrap();
    let credentials = ModelCredentialValidation::new(
        ModelCredentialMappings::new([mapping]).unwrap(),
        ReleaseClient::new(
            fake.clone(),
            SystemClock,
            ReleaseClientConfig::new(validator_service, fake.service_xkey()),
        ),
        &model_service,
    )
    .unwrap();
    let catalog = registration.configuration.as_option().unwrap().allowed_models[0]
        .catalog_pin
        .as_option()
        .unwrap();
    let version_ref = catalog.version_ref.as_option().unwrap();
    let approval = ApprovedOpenAiModel::new(
        model.to_owned(),
        version_ref.model_id.clone(),
        version_ref.version.clone(),
        Sha256Digest::from_digest(catalog.definition_digest.as_option().unwrap()).unwrap(),
    )
    .unwrap();
    let revision = management
        .register(&tenant, CommandId::new(Uuid::new_v4()), register_command(&registration))
        .await
        .unwrap();
    let validator = OpenAiResponsesValidator::new(management.clone(), receipts.clone(), credentials, approval);
    let (listener, connector, acceptor) = local_openai_fixture().await;
    let address = listener.local_addr().unwrap();
    let denied = validator
        .probe_and_issue(
            &route,
            |_| std::future::ready(false),
            None,
            |_| std::future::ready(true),
            |uri| {
                std::future::ready(Ok(ProviderTransport::for_local_tls_fixture(
                    uri,
                    address,
                    ServerName::try_from("api.openai.com").unwrap(),
                    connector.clone(),
                    VALIDATION_TIMEOUT,
                )))
            },
        )
        .await;
    assert!(matches!(denied, Err(OpenAiValidationError::Denied)));
    assert!(fake.received().is_empty());
    let id = local_probe(
        &validator,
        &route,
        revision,
        None,
        (listener, connector, acceptor),
        |bearer| !bearer.is_empty(),
    )
    .await;
    let pending = management.read(&tenant, &connection).await.unwrap();
    let receipt = receipts.verify(&tenant, &pending.state, revision, &id).await.unwrap();
    assert_eq!(receipt.credential_pin().unwrap().version(), version);
    assert_eq!(receipt.command_id(), None);
    assert_eq!(fake.received().len(), 1);

    for (acknowledged, withdraw) in [(false, false), (true, true), (true, false)] {
        fake.script(FakeOutcome::release_static_version(
            SecretString::new(KeyPair::new_user().public_key()).unwrap(),
            SystemTime::now() + Duration::from_secs(60),
            version,
        ));
        let (listener, connector, acceptor) = local_openai_fixture().await;
        let address = listener.local_addr().unwrap();
        let serve = serve_probe(listener, acceptor, model, false, |bearer| !bearer.is_empty());
        let command = CommandId::new(Uuid::new_v4());
        let linked = std::cell::OnceCell::new();
        let probe = validator.probe_and_issue(
            &route,
            |current| std::future::ready(current == revision && (!withdraw || linked.get().is_none())),
            Some(command),
            |id| {
                linked.set(id).unwrap();
                std::future::ready(acknowledged)
            },
            |uri| async move {
                Ok(ProviderTransport::for_local_tls_fixture(
                    uri,
                    address,
                    ServerName::try_from("api.openai.com").unwrap(),
                    connector,
                    VALIDATION_TIMEOUT,
                ))
            },
        );
        let (result, ()) = tokio::time::timeout(VALIDATION_TIMEOUT, async { tokio::join!(probe, serve) })
            .await
            .unwrap();
        let linked = linked.into_inner().unwrap();
        let verified = receipts.verify(&tenant, &pending.state, revision, &linked).await;
        if !acknowledged {
            assert!(matches!(result, Err(OpenAiValidationError::UnconfirmedPublish)));
            assert!(matches!(verified, Err(ProviderValidationReceiptError::NotFound)));
        } else if withdraw {
            assert!(matches!(result, Err(OpenAiValidationError::Denied)));
            assert!(matches!(verified, Err(ProviderValidationReceiptError::NotFound)));
        } else {
            assert_eq!(result.unwrap(), linked);
            let receipt = verified.unwrap();
            assert_eq!(receipt.command_id(), Some(command));
            assert_eq!(receipt.credential_pin().unwrap().version(), version);
        }
    }
}

pub(in crate::provider_connection::validation) async fn local_probe<N: RequestClient, C: EpochClock>(
    validator: &OpenAiResponsesValidator<N, C>,
    route: &ModelCredentialBinding,
    revision: StreamPosition,
    command: Option<CommandId>,
    (listener, connector, acceptor): (TcpListener, TlsConnector, TlsAcceptor),
    matches: impl FnOnce(&str) -> bool,
) -> ProviderValidationId
where
    N::RequestError: 'static,
{
    let address = listener.local_addr().unwrap();
    let model = &validator.approved.served_model;
    let host = if model == bedrock::MODEL {
        BEDROCK_HOST
    } else if model.starts_with("claude-") {
        "api.anthropic.com"
    } else {
        "api.openai.com"
    };
    let invoke = validator.approved.endpoint == Endpoint::BedrockEastInvokeModel;
    let serve = serve_probe(listener, acceptor, model, invoke, matches);
    let checks = std::cell::Cell::new(0);
    let linked = std::cell::OnceCell::new();
    let probe = validator.probe_and_issue(
        route,
        |current| {
            checks.set(checks.get() + 1);
            std::future::ready(current == revision)
        },
        command,
        |id| {
            assert_eq!(checks.get(), 3);
            linked.set(id).unwrap();
            std::future::ready(true)
        },
        |uri| async move {
            Ok(ProviderTransport::for_local_tls_fixture(
                uri,
                address,
                ServerName::try_from(host).unwrap(),
                connector,
                VALIDATION_TIMEOUT,
            ))
        },
    );
    let (id, ()) = tokio::time::timeout(VALIDATION_TIMEOUT, async {
        tokio::join!(async { probe.await.unwrap() }, serve)
    })
    .await
    .unwrap();
    if command.is_some() {
        assert_eq!(checks.get(), 4);
        // Recover by the ID captured before publication, as after a lost validation response.
        linked.into_inner().unwrap()
    } else {
        assert_eq!(checks.get(), 3);
        assert!(linked.get().is_none());
        id
    }
}

pub(in crate::provider_connection::validation) fn validator_registration(
    model: &str,
    reference: &str,
) -> v1alpha1::ProviderConnectionRegistration {
    let mut registration = registration();
    let mut configuration = registration.configuration.as_option().unwrap().clone();
    if model == bedrock::MODEL {
        configuration.provider.get_or_insert_default().value = "bedrock".into();
        configuration.supported_protocols = vec![v1alpha1::ProviderProtocol::BedrockConverse.into()];
        configuration.endpoint.get_or_insert_default().endpoint = Some(v1alpha1::provider_endpoint::Endpoint::Network(
            Box::new(v1alpha1::NetworkEndpoint {
                base_url: bedrock::base_url("us-east-1").unwrap().into(),
            }),
        ));
        configuration.allowed_models[0]
            .catalog_pin
            .get_or_insert_default()
            .version_ref
            .get_or_insert_default()
            .model_id = "nova-micro".into();
    } else if model.starts_with("claude-") {
        configuration.provider.get_or_insert_default().value = "anthropic".into();
        configuration.supported_protocols = vec![v1alpha1::ProviderProtocol::AnthropicMessages.into()];
        configuration.endpoint.get_or_insert_default().endpoint = Some(v1alpha1::provider_endpoint::Endpoint::Network(
            Box::new(v1alpha1::NetworkEndpoint {
                base_url: anthropic::BASE_URL.into(),
            }),
        ));
        configuration.allowed_models[0]
            .catalog_pin
            .get_or_insert_default()
            .version_ref
            .get_or_insert_default()
            .model_id = "claude-sonnet".into();
    } else {
        configuration.supported_protocols = vec![v1alpha1::ProviderProtocol::OpenaiResponses.into()];
    }
    configuration.provider_subject = MessageField::none();
    configuration.allowed_models[0].identifier = MessageField::some(v1alpha1::ProviderModelIdentifier {
        value: model.to_owned(),
    });
    registration.configuration_bytes = configuration.encode_to_vec();
    registration.configuration_digest = MessageField::some(digest(&registration.configuration_bytes));
    registration.configuration = MessageField::some(configuration);

    let mut binding = registration.initial_binding.take().unwrap();
    let mut configuration = binding.configuration.take().unwrap();
    let Some(v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(auth)) =
        configuration.authentication.as_mut()
    else {
        panic!("fixture binding requires a stored key");
    };
    auth.secret_ref = MessageField::some(v1alpha1::SecretRef {
        value: reference.to_owned(),
    });
    if model.starts_with("claude-") {
        auth.authorization = v1alpha1::AuthorizationScheme::XApiKey.into();
    }
    binding.configuration_bytes = configuration.encode_to_vec();
    binding.configuration_digest = MessageField::some(digest(&binding.configuration_bytes));
    binding.configuration = MessageField::some(configuration);
    registration.initial_binding = MessageField::some(binding);
    registration
}

fn digest(bytes: &[u8]) -> Digest {
    Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256Digest::of(bytes).as_bytes().to_vec(),
    }
}

pub(in crate::provider_connection::validation) async fn local_openai_fixture()
-> (TcpListener, TlsConnector, TlsAcceptor) {
    local_tls_fixture("api.openai.com").await
}

pub(in crate::provider_connection::validation) const BEDROCK_HOST: &str = "bedrock-runtime.us-east-1.amazonaws.com";

pub(in crate::provider_connection::validation) async fn local_tls_fixture(
    host: &str,
) -> (TcpListener, TlsConnector, TlsAcceptor) {
    trogon_std::tls::install_default_crypto_provider();
    let certified = rcgen::generate_simple_self_signed(vec![host.to_owned()]).unwrap();
    let key = PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der());
    let server = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![certified.cert.der().clone()], key.into())
        .unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(certified.cert.der().clone()).unwrap();
    let client = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    (
        listener,
        TlsConnector::from(Arc::new(client)),
        TlsAcceptor::from(Arc::new(server)),
    )
}

/// The fixture registration moved from Converse to `InvokeModel`, nothing else changed.
pub(in crate::provider_connection::validation) fn invoke_model_registration(
    reference: &str,
) -> v1alpha1::ProviderConnectionRegistration {
    let mut registration = validator_registration(bedrock::MODEL, reference);
    let mut configuration = registration.configuration.as_option().unwrap().clone();
    configuration.supported_protocols = vec![v1alpha1::ProviderProtocol::BedrockModelInvoke.into()];
    registration.configuration_bytes = configuration.encode_to_vec();
    registration.configuration_digest = MessageField::some(digest(&registration.configuration_bytes));
    registration.configuration = MessageField::some(configuration);
    registration
}

async fn serve_probe(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    model: &str,
    invoke: bool,
    matches: impl FnOnce(&str) -> bool,
) {
    let (socket, _) = listener.accept().await.unwrap();
    let mut stream = acceptor.accept(socket).await.unwrap();
    let mut received = Vec::new();
    let header_end = loop {
        let mut chunk = [0_u8; 1024];
        let count = stream.read(&mut chunk).await.unwrap();
        assert!(count > 0);
        received.extend_from_slice(&chunk[..count]);
        if let Some(offset) = received.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            break offset + 4;
        }
        assert!(received.len() < 4096);
    };
    let headers = std::str::from_utf8(&received[..header_end]).unwrap();
    if model == bedrock::MODEL {
        let operation = if invoke { "invoke" } else { "converse" };
        assert!(headers.starts_with(&format!(
            "POST /model/amazon.nova-micro-v1%3A0/{operation} HTTP/1.1\r\n"
        )));
        assert!(
            headers
                .lines()
                .any(|line| line.eq_ignore_ascii_case(&format!("host: {BEDROCK_HOST}")))
        );
    } else if model.starts_with("claude-") {
        assert!(headers.starts_with("POST /v1/messages HTTP/1.1\r\n"));
        assert!(
            headers
                .lines()
                .any(|line| { line.eq_ignore_ascii_case("anthropic-version: 2023-06-01") })
        );
    } else {
        assert!(headers.starts_with("POST /v1/responses HTTP/1.1\r\n"));
    }
    let credential_header = if model.starts_with("claude-") {
        "x-api-key"
    } else {
        "authorization"
    };
    let mut authorization = headers.lines().filter_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case(credential_header).then_some(value.trim())
    });
    assert!(authorization.next().is_some_and(|header| {
        model
            .starts_with("claude-")
            .then_some(header)
            .or_else(|| header.strip_prefix("Bearer "))
            .is_some_and(matches)
    }));
    assert!(authorization.next().is_none());
    let length = headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find_map(|(name, value)| name.eq_ignore_ascii_case("content-length").then(|| value.trim()))
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let mut body = received.split_off(header_end);
    if body.len() < length {
        let mut tail = vec![0_u8; length - body.len()];
        stream.read_exact(&mut tail).await.unwrap();
        body.extend(tail);
    }
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let response = if model == bedrock::MODEL {
        assert_eq!(body["inferenceConfig"]["maxTokens"], MAX_OUTPUT_TOKENS);
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"][0]["text"], "Reply with OK.");
        assert_eq!(body["schemaVersion"].as_str(), invoke.then_some("messages-v1"));
        serde_json::json!({
            "output":{"message":{"role":"assistant","content":[{"text":"OK"}]}},
            "stopReason":"end_turn","usage":{"inputTokens":4,"outputTokens":1,"totalTokens":5}
        })
    } else if model.starts_with("claude-") {
        assert_eq!(body["model"], model);
        assert_eq!(body["stream"], false);
        assert_eq!(body["max_tokens"], MAX_OUTPUT_TOKENS);
        serde_json::json!({
            "id":"msg_fixture","type":"message","role":"assistant","model":model,"stop_reason":"end_turn","stop_sequence":null,
            "content":[{"type":"text","text":"OK"}],"usage":{"input_tokens":4,"output_tokens":1}
        })
    } else {
        assert_eq!(body.get("model").and_then(serde_json::Value::as_str), Some(model));
        assert_eq!(body.get("store").and_then(serde_json::Value::as_bool), Some(false));
        assert_eq!(body["stream"], false);
        assert_eq!(body["max_output_tokens"], MAX_OUTPUT_TOKENS);
        serde_json::json!({"status": "completed", "model": model})
    }
    .to_string();
    let headers = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.len()
    );
    stream.write_all(headers.as_bytes()).await.unwrap();
    stream.write_all(response.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
}
