pub(super) const SERVICE_NAME: &str = "trogonai-board";
pub(super) const CERTIFICATE_VARIABLES: [&str; 2] = [
    "OTEL_EXPORTER_OTLP_METRICS_CERTIFICATE",
    "OTEL_EXPORTER_OTLP_CERTIFICATE",
];
pub(super) const TIMEOUT_VARIABLES: [&str; 2] = ["OTEL_EXPORTER_OTLP_METRICS_TIMEOUT", "OTEL_EXPORTER_OTLP_TIMEOUT"];
pub(super) const DEFAULT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
