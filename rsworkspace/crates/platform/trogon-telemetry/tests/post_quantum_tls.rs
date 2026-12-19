#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Each scenario runs in a child process because the providers are
//! process-global and the OTLP endpoint is read from the environment.

mod support;

use std::time::Duration;

use rustls::NamedGroup;
use support::{init_test_logger, rerun_as_child};
use trogon_std::env::SystemEnv;
use trogon_std::fs::MemFs;
use trogon_std::tls::test_support::KeyExchangeRecorder;
use trogon_telemetry::{ServiceName, init_embedded, meter, shutdown_otel};

const CHILD: &str = "TROGON_TELEMETRY_POST_QUANTUM_CHILD";

/// Any of these inherited from the caller would send an export past the recorder.
const ENDPOINTS: [&str; 4] = [
    "OTEL_EXPORTER_OTLP_ENDPOINT",
    "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
    "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
    "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
];

/// Runs `scenario` in a child whose `variable` names a TLS collector, and asserts
/// the group the child's first connection negotiated.
fn assert_post_quantum_exporter(variable: &str, scenario: impl FnOnce()) {
    let mut collector = None;
    let child = rerun_as_child(CHILD, |command| {
        let server = KeyExchangeRecorder::start();
        for inherited in ENDPOINTS {
            command.env_remove(inherited);
        }
        command.env(variable, format!("https://localhost:{}", server.address().port()));
        collector = Some(server);
        command
    });
    let Some(output) = child else {
        return scenario();
    };
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(collector.unwrap().next_group(), Some(NamedGroup::X25519MLKEM768));
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        telemetry_metric_construction,
        telemetry_metric_name_literal,
        reason = "the probe emits a throwaway metric that no semantic convention describes"
    )
)]
fn export_one_metric() {
    meter("probe").u64_counter("probe_total").build().add(1, &[]);
    // The collector refuses the certificate, so the flush reports a failure.
    let _ = shutdown_otel();
}

#[test]
fn init_logger_exporters_negotiate_post_quantum_key_exchange() {
    assert_post_quantum_exporter("OTEL_EXPORTER_OTLP_ENDPOINT", || {
        init_test_logger("/logs", &MemFs::new());
        export_one_metric();
    });
}

#[test]
fn init_embedded_exporters_negotiate_post_quantum_key_exchange() {
    assert_post_quantum_exporter("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", || {
        init_embedded(ServiceName::AcpNatsStdio, &SystemEnv, Duration::from_secs(60)).unwrap();
        export_one_metric();
    });
}
