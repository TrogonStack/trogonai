//! ADR 0016 conformance: an Echo/Fail service registered through
//! [`grpc_nats_micro::serve`] against a real NATS server in a container.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use async_nats::service::Service;
use async_nats::{HeaderMap, RequestErrorKind};
use buffa::Enumeration as _;
use buffa_types::google::protobuf::Any;
use grpc_nats_micro::client::RequestError;
use grpc_nats_micro::constants::HEADER_ERROR_CODE;
use grpc_nats_micro::status_codec::ReplyError;
use grpc_nats_micro::{
    ContentType, DiscoveryMetadata, DiscoveryMetadataInput, EndpointBinding, EndpointHandler, MethodName,
    MethodNameInput, ServiceBinding, ServiceFault, ServiceName, ServiceNameInput, ServiceVersion, ServiceVersionInput,
    SubjectPrefix, SubjectPrefixInput,
};
use trogon_nats::test_support::CoreTestServer;
use trogon_nats::{NatsConfig, NatsTls, RequestClient};
use trogonai_base_proto::google::rpc::{Code, ErrorInfo, Status};
use trogonai_base_proto::trogon::nats::micro::v1alpha1::{
    ContentType as ProtoContentType, MethodOptions, ServiceOptions, SubjectLayout,
};
use trogonai_base_proto::trogonai::grpc_nats_micro::v1::{FailRequest, FailResponse, SayRequest, SayResponse};

const SUBJECT_PREFIX: &str = "echo.v1";
const SERVICE_NAME: &str = "EchoService";
const SERVICE_VERSION: &str = "1.0.0";
const SERVICE_DESCRIPTION: &str = "Echoes what it is told";
const SAY_METHOD: &str = "Say";
const FAIL_METHOD: &str = "Fail";
const SERVICE_METADATA_KEY: &str = "adr";
const SERVICE_METADATA_VALUE: &str = "0016";
const FAIL_METADATA_KEY: &str = "always-faults";
const FAIL_METADATA_VALUE: &str = "true";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const STOPPED_SERVICE_TIMEOUT: Duration = Duration::from_millis(500);
const STOPPED_SERVICE_DEADLINE: Duration = Duration::from_secs(10);
const STOPPED_SERVICE_POLL: Duration = Duration::from_millis(25);
const FAIL_DETAIL_REASON: &str = "ECHO_FAIL";
const FAIL_DETAIL_DOMAIN: &str = "grpc-nats-micro.conformance";

/// Connect the way a service would: through this workspace's own
/// [`trogon_nats::connect`], so the conformance run exercises the configured
/// connect path rather than a raw `async_nats` client.
async fn connect(server: &CoreTestServer) -> Result<async_nats::Client, trogon_nats::ConnectError> {
    let config = NatsConfig::from_url(server.address()).with_tls(NatsTls::Disabled);
    trogon_nats::connect(&config, CONNECT_TIMEOUT).await
}

struct SayHandler;

impl EndpointHandler for SayHandler {
    fn handle<'a>(
        &'a self,
        request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            let request: SayRequest = content_type
                .decode(request_bytes)
                .map_err(|error| ServiceFault::invalid_argument(error.to_string()))?;
            let reply = SayResponse {
                message: request.message,
            };
            content_type
                .encode(&reply)
                .map_err(|error| ServiceFault::internal(error.to_string()))
        })
    }
}

struct FailHandler;

impl EndpointHandler for FailHandler {
    fn handle<'a>(
        &'a self,
        request_bytes: &'a [u8],
        content_type: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            let request: FailRequest = content_type
                .decode(request_bytes)
                .map_err(|error| ServiceFault::invalid_argument(error.to_string()))?;
            let code = request.code.and_then(|value| value.as_known()).unwrap_or(Code::UNKNOWN);
            let detail = ErrorInfo {
                reason: FAIL_DETAIL_REASON.to_string(),
                domain: FAIL_DETAIL_DOMAIN.to_string(),
                ..Default::default()
            };
            Err(ServiceFault::new(Status {
                code: code.to_i32(),
                message: request.message.unwrap_or_default(),
                details: vec![Any::pack(&detail, ErrorInfo::TYPE_URL)],
            })
            .expect("FailRequest carries a service error code"))
        })
    }
}

fn echo_service_binding() -> ServiceBinding {
    binding_with_policy(ServiceOptions::default())
}

fn service_binding(options: ServiceOptions) -> ServiceBinding {
    ServiceBinding::from_options(
        ServiceName::from_input(&ServiceNameInput::new(SERVICE_NAME)).expect("valid service name"),
        ServiceVersion::from_input(&ServiceVersionInput::new(SERVICE_VERSION)).expect("valid service version"),
        Some(grpc_nats_micro::ProtobufPackage::new("trogonai.grpc_nats_micro.v1").expect("package")),
        Some(SubjectPrefix::from_input(&SubjectPrefixInput::new(SUBJECT_PREFIX)).expect("valid subject prefix")),
        options,
    )
    .expect("valid service options")
}

fn binding_with_policy(options: ServiceOptions) -> ServiceBinding {
    service_binding(options)
        .with_description(SERVICE_DESCRIPTION)
        .with_metadata(metadata([(SERVICE_METADATA_KEY, SERVICE_METADATA_VALUE)]))
        .with_method(method(SAY_METHOD), DiscoveryMetadata::default())
        .expect("derive Say subject")
        .with_method(
            method(FAIL_METHOD),
            metadata([(FAIL_METADATA_KEY, FAIL_METADATA_VALUE)]),
        )
        .expect("derive Fail subject")
}

fn method(name: &str) -> MethodName {
    MethodName::from_input(&MethodNameInput::new(name)).expect("valid method name")
}

fn metadata<const N: usize>(entries: [(&str, &str); N]) -> DiscoveryMetadata {
    DiscoveryMetadata::from_input(&DiscoveryMetadataInput::new(entries)).expect("valid discovery metadata")
}

/// Keeps the NATS container, the client, the service registration, and the
/// derived subject binding alive together: dropping the [`Service`] handle
/// closes its internal shutdown broadcast, which stops every endpoint task
/// started by [`grpc_nats_micro::serve`].
struct EchoFixture {
    _server: CoreTestServer,
    client: async_nats::Client,
    binding: ServiceBinding,
    _service: Service,
}

async fn start_fixture() -> EchoFixture {
    start_fixture_with_policy(ServiceOptions::default()).await
}

async fn start_fixture_with_policy(content_type_policy: ServiceOptions) -> EchoFixture {
    let server = CoreTestServer::start().await;
    let client = connect(&server).await.expect("connect to the NATS testcontainer");

    let binding = binding_with_policy(content_type_policy);
    let handlers: Vec<Box<dyn EndpointHandler>> = vec![Box::new(SayHandler), Box::new(FailHandler)];

    let service = grpc_nats_micro::serve(&client, &binding, handlers)
        .await
        .expect("start EchoService");

    EchoFixture {
        _server: server,
        client,
        binding,
        _service: service,
    }
}

async fn say(fixture: &EchoFixture, content_type: ContentType, message: &str) -> async_nats::Message {
    let endpoint = endpoint(fixture, SAY_METHOD);

    let request = SayRequest {
        message: Some(message.to_string()),
    };
    let body = content_type.encode(&request).expect("encode SayRequest");
    let mut headers = HeaderMap::new();
    headers.insert(
        grpc_nats_micro::constants::HEADER_CONTENT_TYPE,
        content_type.header_value(),
    );

    let subject = endpoint.subject().as_str().to_string();
    tokio::time::timeout(
        REQUEST_TIMEOUT,
        RequestClient::request_with_headers(&fixture.client, subject, headers, body.into()),
    )
    .await
    .expect("Say request did not time out")
    .expect("Say request succeeded")
}

async fn fail(fixture: &EchoFixture, content_type: ContentType, code: Code, message: &str) -> async_nats::Message {
    let endpoint = endpoint(fixture, FAIL_METHOD);

    let request = FailRequest {
        code: Some(code.into()),
        message: Some(message.to_string()),
    };
    let body = content_type.encode(&request).expect("encode FailRequest");
    let mut headers = HeaderMap::new();
    headers.insert(
        grpc_nats_micro::constants::HEADER_CONTENT_TYPE,
        content_type.header_value(),
    );

    let subject = endpoint.subject().as_str().to_string();
    tokio::time::timeout(
        REQUEST_TIMEOUT,
        RequestClient::request_with_headers(&fixture.client, subject, headers, body.into()),
    )
    .await
    .expect("Fail request did not time out")
    .expect("Fail request succeeded")
}

async fn assert_say_round_trips(content_type: ContentType) {
    let fixture = start_fixture().await;

    let response = say(&fixture, content_type, "hello").await;

    assert!(
        response
            .headers
            .as_ref()
            .and_then(|headers| headers.get(HEADER_ERROR_CODE))
            .is_none(),
        "successful Say reply must not carry {HEADER_ERROR_CODE}"
    );
    let reply: SayResponse = content_type.decode(&response.payload).expect("decode SayResponse");
    assert_eq!(reply.message, Some("hello".to_string()));
}

async fn assert_fail_reports_status(content_type: ContentType) {
    let fixture = start_fixture().await;

    let response = fail(&fixture, content_type, Code::ALREADY_EXISTS, "already exists").await;

    let headers = response.headers.as_ref().expect("error reply carries headers");
    let error_code_header = headers
        .get(HEADER_ERROR_CODE)
        .expect("error reply must carry Nats-Service-Error-Code")
        .as_str();
    assert_eq!(error_code_header, Code::ALREADY_EXISTS.to_i32().to_string());

    let status: Status = content_type
        .decode(&response.payload)
        .expect("decode complete Status body");
    assert_eq!(status.code, Code::ALREADY_EXISTS.to_i32());
    assert_eq!(status.message, "already exists");
    assert_eq!(error_info(&status).reason, FAIL_DETAIL_REASON);
}

/// ADR 0016 §3 makes the body the only place `Status.details` is readable, so
/// the client decode path must surface them rather than reduce the fault to
/// code and message.
async fn assert_fail_details_reach_the_client(content_type: ContentType) {
    let fixture = start_fixture_with_policy(ServiceOptions::default()).await;
    let endpoint = endpoint(&fixture, FAIL_METHOD);

    let request = FailRequest {
        code: Some(Code::RESOURCE_EXHAUSTED.into()),
        message: Some("out of quota".to_string()),
    };
    let error = grpc_nats_micro::client::request::<_, FailRequest, FailResponse>(
        &fixture.client,
        &endpoint,
        content_type,
        &request,
        REQUEST_TIMEOUT,
    )
    .await
    .expect_err("Fail must surface a service error");

    let service_error = service_error(error);
    assert_eq!(service_error.code().code(), Code::RESOURCE_EXHAUSTED);
    assert_eq!(service_error.message(), "out of quota");
    let detail = error_info(service_error.status());
    assert_eq!(detail.reason, FAIL_DETAIL_REASON);
    assert_eq!(detail.domain, FAIL_DETAIL_DOMAIN);
}

fn error_info(status: &Status) -> ErrorInfo {
    status
        .details
        .first()
        .expect("Status carries an error detail")
        .unpack_if::<ErrorInfo>(ErrorInfo::TYPE_URL)
        .expect("decode ErrorInfo detail")
        .expect("detail is an ErrorInfo")
}

fn service_error(
    error: grpc_nats_micro::client::RequestError<async_nats::client::RequestError>,
) -> grpc_nats_micro::ServiceError {
    match error {
        grpc_nats_micro::client::RequestError::Reply(ReplyError::Service(service_error)) => service_error,
        other => panic!("expected a micro service error, got {other:?}"),
    }
}

fn endpoint(fixture: &EchoFixture, method_name: &str) -> EndpointBinding {
    fixture.binding.endpoint(method_name, None).expect("sole endpoint")
}

#[tokio::test]
async fn fail_details_reach_the_client_over_protobuf() {
    assert_fail_details_reach_the_client(ContentType::Protobuf).await;
}

#[tokio::test]
async fn fail_details_reach_the_client_over_json() {
    assert_fail_details_reach_the_client(ContentType::Json).await;
}

/// The service's own `$SRV.INFO` record, decoded.
async fn service_info(client: &async_nats::Client) -> serde_json::Value {
    let response = tokio::time::timeout(
        REQUEST_TIMEOUT,
        client.request(format!("$SRV.INFO.{SERVICE_NAME}"), bytes::Bytes::new()),
    )
    .await
    .expect("$SRV.INFO did not time out")
    .expect("$SRV.INFO responded");

    serde_json::from_slice(&response.payload).expect("decode $SRV.INFO record")
}

/// ADR 0016 §2: the endpoint name is the rpc method name, so discovery reports
/// the method rather than the subject micro would otherwise name it after.
#[tokio::test]
async fn discovery_names_endpoints_after_rpc_methods() {
    let fixture = start_fixture().await;

    let info = service_info(&fixture.client).await;
    assert_eq!(info["description"].as_str(), Some(SERVICE_DESCRIPTION));
    let mut names: Vec<&str> = info["endpoints"]
        .as_array()
        .expect("$SRV.INFO carries endpoints")
        .iter()
        .map(|endpoint| endpoint["name"].as_str().expect("endpoint name is a string"))
        .collect();
    names.sort_unstable();
    assert_eq!(names, vec![FAIL_METHOD, SAY_METHOD]);
}

/// ADR 0016 §1: `ServiceOptions.metadata` populates the service's discovery
/// record and `MethodOptions.metadata` populates its endpoint's, so an
/// annotation such as `Fail`'s `always-faults` has to survive the binding and
/// reach `$SRV.INFO`.
#[tokio::test]
async fn discovery_carries_the_annotated_metadata() {
    let fixture = start_fixture().await;

    let info = service_info(&fixture.client).await;

    assert_eq!(
        info["metadata"][SERVICE_METADATA_KEY].as_str(),
        Some(SERVICE_METADATA_VALUE)
    );
    let fail = info["endpoints"]
        .as_array()
        .expect("$SRV.INFO carries endpoints")
        .iter()
        .find(|endpoint| endpoint["name"].as_str() == Some(FAIL_METHOD))
        .expect("Fail endpoint in $SRV.INFO");
    assert_eq!(fail["metadata"][FAIL_METADATA_KEY].as_str(), Some(FAIL_METADATA_VALUE));

    let say = info["endpoints"]
        .as_array()
        .expect("$SRV.INFO carries endpoints")
        .iter()
        .find(|endpoint| endpoint["name"].as_str() == Some(SAY_METHOD))
        .expect("Say endpoint in $SRV.INFO");
    assert!(
        say["metadata"][FAIL_METADATA_KEY].is_null(),
        "a method that declares no metadata must not inherit another's, got {say}"
    );
}

/// A caller the content-type policy turns away must be able to read the
/// rejection: encoding it in a type the caller does not speak would surface as
/// a decode failure instead of the policy's `Status`.
#[tokio::test]
async fn rejected_content_type_reports_the_policy_status() {
    let fixture = start_fixture_with_policy(ServiceOptions {
        content_type: ProtoContentType::CONTENT_TYPE_PROTOBUF.into(),
        ..Default::default()
    })
    .await;
    let endpoint = endpoint(&fixture, SAY_METHOD);

    let request = SayRequest {
        message: Some("hello".to_string()),
    };
    let error = grpc_nats_micro::client::request::<_, SayRequest, SayResponse>(
        &fixture.client,
        &endpoint,
        ContentType::Json,
        &request,
        REQUEST_TIMEOUT,
    )
    .await
    .expect_err("a JSON caller must be rejected by a protobuf-only service");

    let service_error = service_error(error);
    assert_eq!(service_error.code().code(), Code::INVALID_ARGUMENT);
}

#[tokio::test]
async fn say_round_trips_over_protobuf() {
    assert_say_round_trips(ContentType::Protobuf).await;
}

#[tokio::test]
async fn say_round_trips_over_json() {
    assert_say_round_trips(ContentType::Json).await;
}

#[tokio::test]
async fn fail_reports_status_over_protobuf() {
    assert_fail_reports_status(ContentType::Protobuf).await;
}

#[tokio::test]
async fn fail_reports_status_over_json() {
    assert_fail_reports_status(ContentType::Json).await;
}

/// A handler list that does not line up with the binding's endpoints would be
/// silently truncated by `zip`, leaving declared methods unserved.
#[tokio::test]
async fn a_handler_count_mismatch_is_rejected_before_startup() {
    let server = CoreTestServer::start().await;
    let client = connect(&server).await.expect("connect to the NATS testcontainer");
    let binding = echo_service_binding();

    let error = grpc_nats_micro::serve(
        &client,
        &binding,
        vec![Box::new(SayHandler) as Box<dyn EndpointHandler>],
    )
    .await
    .expect_err("a short handler list must be rejected");

    assert!(matches!(
        error,
        grpc_nats_micro::ServeError::HandlerCount {
            methods: 2,
            handlers: 1
        }
    ));
}

/// Stopping the service unsubscribes its endpoints, which ends the dispatch
/// task each one runs on and leaves the subject without a responder.
#[tokio::test]
async fn stopping_the_service_leaves_its_subjects_without_a_responder() {
    let server = CoreTestServer::start().await;
    let client = connect(&server).await.expect("connect to the NATS testcontainer");
    let binding = echo_service_binding();
    let handlers: Vec<Box<dyn EndpointHandler>> = vec![Box::new(SayHandler), Box::new(FailHandler)];
    let service = grpc_nats_micro::serve(&client, &binding, handlers)
        .await
        .expect("start EchoService");

    service.stop().await.expect("stop EchoService");

    let endpoint = binding.endpoint(SAY_METHOD, None).expect("Say subject");
    wait_for_no_responder(&client, &endpoint).await;
}

fn confirms_unsubscription(failure: &RequestError<async_nats::client::RequestError>) -> bool {
    matches!(
        failure,
        RequestError::Transport { error, .. }
            if error.kind() == RequestErrorKind::NoResponders
    )
}

#[test]
fn only_no_responders_confirms_unsubscription() {
    let transport = |kind: RequestErrorKind| RequestError::Transport {
        subject: SAY_METHOD.to_owned(),
        error: kind.into(),
    };
    assert!(!confirms_unsubscription(&transport(RequestErrorKind::TimedOut)));
    assert!(!confirms_unsubscription(&transport(RequestErrorKind::Other)));
    assert!(confirms_unsubscription(&transport(RequestErrorKind::NoResponders)));
}

// A stopped handler can leave an unread subscription until the broker processes
// the unsubscribe. Either the client deadline or the NATS request may time out
// during that interval. Only the broker can confirm that the subject is clear.
async fn wait_for_no_responder(client: &async_nats::Client, endpoint: &EndpointBinding) {
    let deadline = tokio::time::Instant::now() + STOPPED_SERVICE_DEADLINE;
    let request = SayRequest {
        message: Some("hello".to_string()),
    };

    loop {
        let outcome = grpc_nats_micro::client::request::<_, SayRequest, SayResponse>(
            client,
            endpoint,
            ContentType::Protobuf,
            &request,
            STOPPED_SERVICE_TIMEOUT,
        )
        .await;

        match outcome {
            Err(error) if confirms_unsubscription(&error) => return,
            settling => assert!(
                tokio::time::Instant::now() < deadline,
                "the stopped service still had a subscription after {STOPPED_SERVICE_DEADLINE:?}, \
                 last attempt: {:?}",
                settling.map(|_: SayResponse| "answered")
            ),
        }

        tokio::time::sleep(STOPPED_SERVICE_POLL).await;
    }
}

#[tokio::test]
async fn round3_cancelling_partial_registration_retires_discovery() {
    let server = CoreTestServer::start().await;
    let observer = connect(&server).await.expect("observer");
    // On the current-thread runtime, registration must yield when the command
    // queue fills. Leave room for discovery replies while a send is waiting.
    let client = async_nats::ConnectOptions::new()
        .client_capacity(4)
        .connect(server.address())
        .await
        .expect("connect");
    let mut binding = echo_service_binding();
    let mut handlers: Vec<Box<dyn EndpointHandler>> = vec![Box::new(SayHandler), Box::new(FailHandler)];
    for index in 0..16 {
        binding = binding
            .with_method(method(&format!("Echo{index}")), DiscoveryMetadata::default())
            .expect("additional endpoint");
        handlers.push(Box::new(SayHandler));
    }
    let mut registration = Box::pin(grpc_nats_micro::serve(&client, &binding, handlers));
    let subject = format!("$SRV.INFO.{SERVICE_NAME}");
    tokio::time::timeout(REQUEST_TIMEOUT, async {
        loop {
            assert!(futures_util::poll!(&mut registration).is_pending());
            client.flush().await.expect("flush pending subscriptions");
            if let Ok(Ok(reply)) = tokio::time::timeout(
                STOPPED_SERVICE_TIMEOUT,
                observer.request(subject.clone(), bytes::Bytes::new()),
            )
            .await
            {
                let info: serde_json::Value = serde_json::from_slice(&reply.payload).expect("service info");
                if info["endpoints"].as_array().is_some_and(|eps| !eps.is_empty()) {
                    break;
                }
            }
        }
    })
    .await
    .expect("registered first endpoint");
    drop(registration);
    tokio::time::timeout(STOPPED_SERVICE_DEADLINE, async {
        loop {
            if let Ok(Err(error)) = tokio::time::timeout(
                STOPPED_SERVICE_TIMEOUT,
                observer.request(subject.clone(), bytes::Bytes::new()),
            )
            .await
                && error.kind() == RequestErrorKind::NoResponders
            {
                break;
            }
            tokio::time::sleep(STOPPED_SERVICE_POLL).await;
        }
    })
    .await
    .expect("partial discovery responder was not stopped");
}

// Match the service and method annotations in grpc_nats_micro/v1/echo.proto.
fn multi_route_binding() -> ServiceBinding {
    service_binding(ServiceOptions {
        version: Some(SERVICE_VERSION.to_owned()),
        subject_layouts: vec![
            SubjectLayout::PrefixServiceMethod.into(),
            SubjectLayout::PackageMethod.into(),
        ],
        ..Default::default()
    })
    .with_method_options(method(SAY_METHOD), MethodOptions::default())
    .expect("derive both Say routes")
    .with_method_options(
        method(FAIL_METHOD),
        MethodOptions {
            endpoint_subjects: vec!["echo.fail".to_owned(), "legacy.echo.fail".to_owned()],
            metadata: [(FAIL_METADATA_KEY.to_owned(), FAIL_METADATA_VALUE.to_owned())]
                .into_iter()
                .collect(),
        },
    )
    .expect("override the Fail routes")
}

#[tokio::test]
async fn one_handler_serves_each_announced_route_and_stops_with_the_service() {
    let server = CoreTestServer::start().await;
    let client = connect(&server).await.expect("NATS connection");
    let binding = multi_route_binding();
    let service = grpc_nats_micro::serve(&client, &binding, vec![Box::new(SayHandler), Box::new(FailHandler)])
        .await
        .expect("start multi-route EchoService");
    let info = service_info(&client).await;
    let endpoints = info["endpoints"].as_array().expect("discovery endpoints");
    let routes = [
        ("Say-1", "echo.v1.EchoService.Say", SAY_METHOD),
        ("Say-2", "trogonai.grpc_nats_micro.v1.Say", SAY_METHOD),
        ("Fail-1", "echo.fail", FAIL_METHOD),
        ("Fail-2", "legacy.echo.fail", FAIL_METHOD),
    ];
    assert_eq!(endpoints.len(), routes.len());
    assert!(binding.endpoint(FAIL_METHOD, Some("echo.v1.EchoService.Fail")).is_err());
    assert!(binding.endpoint(SAY_METHOD, None).is_err());
    for (name, subject, rpc) in routes {
        let record = endpoints
            .iter()
            .find(|entry| entry["name"] == name)
            .expect("route advertised");
        assert_eq!(record["subject"], subject);
        let endpoint = binding.endpoint(rpc, Some(subject)).expect("select advertised route");
        if rpc == SAY_METHOD {
            let sent = SayRequest {
                message: Some(subject.to_owned()),
            };
            let reply: SayResponse =
                grpc_nats_micro::client::request(&client, &endpoint, ContentType::Protobuf, &sent, REQUEST_TIMEOUT)
                    .await
                    .expect("reply on selected route");
            assert_eq!(reply.message, sent.message);
        } else {
            assert_eq!(record["metadata"][FAIL_METADATA_KEY], FAIL_METADATA_VALUE);
            let sent = FailRequest {
                code: Some(Code::RESOURCE_EXHAUSTED.into()),
                message: Some(subject.to_owned()),
            };
            let error = grpc_nats_micro::client::request::<_, _, FailResponse>(
                &client,
                &endpoint,
                ContentType::Json,
                &sent,
                REQUEST_TIMEOUT,
            )
            .await
            .expect_err("typed fault on selected route");
            let fault = service_error(error);
            assert_eq!(fault.code().code(), Code::RESOURCE_EXHAUSTED);
            assert_eq!(fault.message(), subject);
        }
    }
    service.stop().await.expect("stop service");
    for (_, subject, rpc) in routes {
        let endpoint = binding.endpoint(rpc, Some(subject)).unwrap();
        wait_for_no_responder(&client, &endpoint).await;
    }
}
