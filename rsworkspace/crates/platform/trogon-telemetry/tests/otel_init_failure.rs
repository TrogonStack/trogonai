#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! The OTLP exporters read their endpoint from the process environment, which a test
//! cannot change safely in-process. The test re-runs itself as a child process with an
//! unusable endpoint, and the child does the logging setup.

mod support;

use opentelemetry_otlp::{
    OTEL_EXPORTER_OTLP_ENDPOINT, OTEL_EXPORTER_OTLP_LOGS_ENDPOINT, OTEL_EXPORTER_OTLP_METRICS_ENDPOINT,
    OTEL_EXPORTER_OTLP_TRACES_ENDPOINT,
};
use trogon_std::fs::MemFs;

const CHILD_MARKER: &str = "TROGON_TELEMETRY_INIT_FAILURE_CHILD";

#[test]
fn logging_starts_without_otel_when_the_exporters_cannot_be_built() {
    let Some(output) = support::rerun_as_child(CHILD_MARKER, |command| {
        command
            .env(OTEL_EXPORTER_OTLP_ENDPOINT, "not a uri")
            // Signal-specific endpoints override the generic one, and RUST_LOG could filter out
            // the warning this test looks for, so neither may leak in from the caller.
            .env_remove(OTEL_EXPORTER_OTLP_TRACES_ENDPOINT)
            .env_remove(OTEL_EXPORTER_OTLP_METRICS_ENDPOINT)
            .env_remove(OTEL_EXPORTER_OTLP_LOGS_ENDPOINT)
            .env("RUST_LOG", "info")
    }) else {
        support::init_test_logger("/tmp/test-otel-init-failure", &MemFs::new());
        trogon_telemetry::shutdown_otel().expect("shutdown succeeds after exporter setup fails");
        trogon_telemetry::shutdown_otel().expect("failed setup leaves no providers to shut down twice");
        return;
    };
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(output.status.success(), "the child must set up logging: {stderr}");
    assert!(
        stderr.contains("Logger initialized without OpenTelemetry"),
        "an unusable exporter endpoint must fall back to logging without OpenTelemetry: {stderr}"
    );
}
