use trogonai_harness_host::env::MapEnvironment;

use super::*;

struct Fixed;

impl Entropy for Fixed {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(0xab);
    }
}

fn on() -> MapEnvironment {
    MapEnvironment::new().with(ENABLE_VARIABLE, "1")
}

fn read(environment: &MapEnvironment) -> Result<Option<ExporterConfig>, SelectionError> {
    exporter_config(environment, &Fixed, "1.2.3")
}

fn resource(config: &ExporterConfig, key: &str) -> Option<String> {
    config
        .resource
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
}

#[test]
fn an_endpoint_without_the_switch_exports_nothing() {
    let environment = MapEnvironment::new().with("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector.example");

    assert!(matches!(read(&environment), Ok(None)));
}

#[test]
fn the_switch_without_an_endpoint_exports_nothing() {
    assert!(matches!(read(&on()), Ok(None)));
}

#[test]
fn a_base_endpoint_gains_each_signal_path() {
    let environment = on().with("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector.example/");

    let config = read(&environment).unwrap().expect("exporting");

    assert_eq!(
        config.traces_endpoint.as_deref(),
        Some("https://collector.example/v1/traces")
    );
    assert_eq!(
        config.metrics_endpoint.as_deref(),
        Some("https://collector.example/v1/metrics")
    );
    assert_eq!(
        config.logs_endpoint.as_deref(),
        Some("https://collector.example/v1/logs")
    );
    assert_eq!(config.timeout, DEFAULT_TIMEOUT);
}

#[test]
fn a_signal_endpoint_is_used_exactly_as_given_and_none_turns_a_signal_off() {
    let environment = on()
        .with("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector.example")
        .with("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", "https://metrics.example/ingest")
        .with("OTEL_TRACES_EXPORTER", "none");

    let config = read(&environment).unwrap().expect("exporting");

    assert_eq!(config.traces_endpoint, None);
    assert_eq!(
        config.metrics_endpoint.as_deref(),
        Some("https://metrics.example/ingest")
    );
}

#[test]
fn a_protocol_named_for_a_signal_with_nowhere_to_go_is_ignored() {
    let environment = on()
        .with("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", "https://traces.example/ingest")
        .with("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL", "http/protobuf")
        .with("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc")
        .with("OTEL_METRICS_EXPORTER", "none");

    let config = read(&environment)
        .expect("traces have an endpoint and a protocol")
        .expect("traces export");
    assert_eq!(config.traces_endpoint.as_deref(), Some("https://traces.example/ingest"));
    assert_eq!(config.logs_endpoint, None);
}

#[test]
fn a_protocol_other_than_http_protobuf_is_refused() {
    let environment = on()
        .with("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector.example")
        .with("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc");

    assert!(matches!(
        read(&environment),
        Err(SelectionError::UnsupportedProtocol { signal: "traces", .. })
    ));
}

#[test]
fn sdk_disabled_wins_over_everything() {
    let environment = on()
        .with("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector.example")
        .with("OTEL_SDK_DISABLED", "TRUE");

    assert!(matches!(read(&environment), Ok(None)));
}

#[test]
fn headers_and_resource_attributes_are_percent_decoded_pairs() {
    let environment = on()
        .with("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector.example")
        .with("OTEL_EXPORTER_OTLP_HEADERS", "authorization=Bearer%20token, x-team=a")
        .with(
            "OTEL_RESOURCE_ATTRIBUTES",
            "deployment.environment=staging,service.name=ignored",
        )
        .with("OTEL_SERVICE_NAME", "my-agent");

    let config = read(&environment).unwrap().expect("exporting");

    assert_eq!(
        config.headers,
        [
            ("authorization".to_owned(), "Bearer token".to_owned()),
            ("x-team".to_owned(), "a".to_owned()),
        ]
    );
    assert_eq!(resource(&config, "service.name").as_deref(), Some("my-agent"));
    assert_eq!(resource(&config, "deployment.environment").as_deref(), Some("staging"));
}

#[test]
fn each_process_is_its_own_instance_of_a_named_service() {
    let environment = on().with("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector.example");

    let config = read(&environment).unwrap().expect("exporting");

    assert_eq!(resource(&config, "service.name").as_deref(), Some("trogonai"));
    assert_eq!(
        resource(&config, "service.instance.id").as_deref(),
        Some("abababababababababababababababab")
    );
    assert_eq!(resource(&config, "service.version").as_deref(), Some("1.2.3"));
}

#[test]
fn a_timeout_that_is_not_milliseconds_is_refused() {
    let environment = on()
        .with("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector.example")
        .with("OTEL_EXPORTER_OTLP_TIMEOUT", "10s");

    assert!(matches!(read(&environment), Err(SelectionError::Timeout(_))));
}

#[test]
fn a_named_component_that_cannot_be_read_stops_the_launch() {
    let environment = on().with(COMPONENT_VARIABLE, "/nonexistent/trogonai-otlp-exporter.wasm");

    let error = exporter_component(
        &environment,
        Some(EmbeddedComponent::new("trogonai-otlp-exporter", b"embedded")),
    )
    .unwrap_err();

    assert!(matches!(error, SelectionError::UnreadableComponent { .. }));
    assert!(error.stops_launch());
}

#[test]
fn without_a_named_component_the_embedded_one_is_used() {
    let code = exporter_component(
        &on(),
        Some(EmbeddedComponent::new("trogonai-otlp-exporter", b"embedded")),
    );
    assert!(matches!(code, Ok(ComponentCode::Embedded(embedded)) if embedded.wasm() == b"embedded"));
    let missing = exporter_component(&on(), None).unwrap_err();
    assert!(matches!(missing, SelectionError::NoComponent));
    assert!(!missing.stops_launch());
}

#[test]
fn logs_alone_are_enough_to_export_and_none_turns_them_off() {
    let only_logs = on().with("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT", "https://logs.example/ingest");
    let config = read(&only_logs).unwrap().expect("exporting");
    assert_eq!(config.logs_endpoint.as_deref(), Some("https://logs.example/ingest"));
    assert_eq!(config.traces_endpoint, None);

    let without_logs = on()
        .with("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector.example")
        .with("OTEL_LOGS_EXPORTER", "none");
    assert_eq!(read(&without_logs).unwrap().expect("exporting").logs_endpoint, None);
}
