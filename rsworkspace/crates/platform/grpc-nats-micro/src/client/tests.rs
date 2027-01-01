use std::time::Duration;

use async_nats::HeaderMap;
use buffa::Enumeration as _;
use bytes::Bytes;
use trogon_nats::AdvancedMockNatsClient;
use trogonai_base_proto::google::rpc::{Code, Status};
use trogonai_base_proto::trogon::nats::micro::v1alpha1::MethodOptions;
use trogonai_base_proto::trogonai::grpc_nats_micro::v1::{SayRequest, SayResponse};

use super::{RequestError, request};
use crate::binding::{EndpointBinding, SelectionError, ServiceBinding};
use crate::constants::HEADER_ERROR_CODE;
use crate::content_type::ContentType;
use crate::discovery_metadata::DiscoveryMetadata;
use crate::method_name::MethodName;
use crate::method_name_input::MethodNameInput;
use crate::service_name::ServiceName;
use crate::service_name_input::ServiceNameInput;
use crate::service_version::ServiceVersion;
use crate::service_version_input::ServiceVersionInput;
use crate::subject_prefix::SubjectPrefix;
use crate::subject_prefix_input::SubjectPrefixInput;

const SAY_SUBJECT: &str = "echo.v1.EchoService.Say";
const REQUEST_TIMEOUT: Duration = Duration::from_millis(50);

fn binding() -> ServiceBinding {
    ServiceBinding::new(
        ServiceName::from_input(&ServiceNameInput::new("EchoService")).expect("valid service name"),
        ServiceVersion::from_input(&ServiceVersionInput::new("1.0.0")).expect("valid service version"),
        SubjectPrefix::from_input(&SubjectPrefixInput::new("echo.v1")).expect("valid subject prefix"),
    )
    .with_method(
        MethodName::from_input(&MethodNameInput::new("Say")).expect("valid method name"),
        DiscoveryMetadata::default(),
    )
    .expect("derive the Say subject")
}

fn say_endpoint(binding: &ServiceBinding) -> EndpointBinding {
    binding.endpoint("Say", None).expect("the sole Say subject")
}

fn say(message: &str) -> SayRequest {
    SayRequest {
        message: Some(message.to_string()),
    }
}

#[tokio::test]
async fn decodes_a_successful_reply() {
    let client = AdvancedMockNatsClient::new();
    let reply = SayResponse {
        message: Some("hello".to_string()),
    };
    let body = ContentType::Protobuf.encode(&reply).expect("encode SayResponse");
    client.set_response_wire(SAY_SUBJECT, HeaderMap::new(), Bytes::from(body));
    let binding = binding();

    let response: SayResponse = request(
        &client,
        &say_endpoint(&binding),
        ContentType::Protobuf,
        &say("hello"),
        REQUEST_TIMEOUT,
    )
    .await
    .expect("the reply decodes");

    assert_eq!(response.message, Some("hello".to_string()));
}

#[tokio::test]
async fn surfaces_a_service_error_reply() {
    let client = AdvancedMockNatsClient::new();
    let status = Status {
        code: Code::NOT_FOUND.to_i32(),
        message: "missing".to_string(),
        details: Vec::new(),
    };
    let body = ContentType::Protobuf.encode(&status).expect("encode Status");
    let mut headers = HeaderMap::new();
    headers.insert(HEADER_ERROR_CODE, Code::NOT_FOUND.to_i32().to_string().as_str());
    client.set_response_wire(SAY_SUBJECT, headers, Bytes::from(body));
    let binding = binding();

    let error = request::<_, SayRequest, SayResponse>(
        &client,
        &say_endpoint(&binding),
        ContentType::Protobuf,
        &say("hello"),
        REQUEST_TIMEOUT,
    )
    .await
    .expect_err("the reply is a service error");

    assert!(matches!(error, RequestError::Reply(_)), "{error:?}");
}

/// The transport's own failure is kept rather than rendered, so a caller can
/// match on `no responders` or a lost connection instead of parsing a message.
#[tokio::test]
async fn keeps_the_transports_own_failure() {
    let client = AdvancedMockNatsClient::new();
    client.fail_next_request();
    let binding = binding();

    let error = request::<_, SayRequest, SayResponse>(
        &client,
        &say_endpoint(&binding),
        ContentType::Protobuf,
        &say("hello"),
        REQUEST_TIMEOUT,
    )
    .await
    .expect_err("the transport failed");

    assert!(
        matches!(&error, RequestError::Transport { subject, .. } if subject == SAY_SUBJECT),
        "{error:?}"
    );
}

#[tokio::test]
async fn reports_a_round_trip_that_outlives_its_deadline() {
    let client = AdvancedMockNatsClient::new();
    client.hang_next_request();
    let binding = binding();

    let error = request::<_, SayRequest, SayResponse>(
        &client,
        &say_endpoint(&binding),
        ContentType::Protobuf,
        &say("hello"),
        REQUEST_TIMEOUT,
    )
    .await
    .expect_err("the round trip outlived its deadline");

    assert!(
        matches!(&error, RequestError::Timeout { subject } if subject == SAY_SUBJECT),
        "{error:?}"
    );
}

#[tokio::test]
async fn selecting_an_allowed_route_publishes_exactly_once_regardless_of_list_order() {
    for subjects in [["echo.send", "legacy.send"], ["legacy.send", "echo.send"]] {
        let options = MethodOptions {
            endpoint_subjects: subjects.into_iter().map(str::to_owned).collect(),
            ..Default::default()
        };
        let binding = binding()
            .with_method_options(MethodName::from_input(&MethodNameInput::new("Send")).unwrap(), options)
            .unwrap();
        let client = AdvancedMockNatsClient::new();
        let reply = SayResponse {
            message: Some("reached legacy".to_owned()),
        };
        client.set_response_wire(
            "legacy.send",
            HeaderMap::new(),
            ContentType::Protobuf.encode(&reply).unwrap().into(),
        );
        assert!(matches!(
            binding.endpoint("Send", None),
            Err(SelectionError::Ambiguous(_))
        ));
        assert!(matches!(
            binding.endpoint("Send", Some("other.send")),
            Err(SelectionError::NotAllowed(_))
        ));
        assert!(client.requested_payloads().is_empty());

        let endpoint = binding.endpoint("Send", Some("legacy.send")).unwrap();
        let response: SayResponse = request(&client, &endpoint, ContentType::Protobuf, &say("hi"), REQUEST_TIMEOUT)
            .await
            .unwrap();
        assert_eq!(response, reply);
        assert_eq!(client.requested_payloads().len(), 1);
    }
}
