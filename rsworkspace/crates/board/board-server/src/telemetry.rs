use connectrpc::ConnectError;
use opentelemetry::{KeyValue, global, metrics::Counter};
use opentelemetry_sdk::{
    Resource,
    metrics::SdkMeterProvider,
    resource::{EnvResourceDetector, TelemetryResourceDetector},
};
use std::{future::Future, sync::LazyLock};
use trogon_semconv::attribute::{OPERATION, OUTCOME, SERVICE_NAMESPACE};
use trogon_std::env::{ReadEnv, SystemEnv};

use trogon_semconv::metric::{build_board_authentication_attempts, build_board_rpc_requests, build_board_tail_errors};

static RPC: LazyLock<Counter<u64>> = LazyLock::new(|| build_board_rpc_requests(&global::meter("board-server")));
static AUTH: LazyLock<Counter<u64>> =
    LazyLock::new(|| build_board_authentication_attempts(&global::meter("board-server")));
static TAIL: LazyLock<Counter<u64>> = LazyLock::new(|| build_board_tail_errors(&global::meter("board-server")));

pub fn init_metrics() -> anyhow::Result<Option<SdkMeterProvider>> {
    init_metrics_with_env(&SystemEnv)
}

pub fn init_metrics_with_env(env: &impl ReadEnv) -> anyhow::Result<Option<SdkMeterProvider>> {
    if ["OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", "OTEL_EXPORTER_OTLP_ENDPOINT"]
        .iter()
        .all(|name| env.var_os(name).is_none())
    {
        return Ok(None);
    }
    let exporter = opentelemetry_otlp::MetricExporter::builder().with_http().build()?;
    let resource = Resource::builder_empty()
        .with_service_name("trogon-board")
        .with_attribute(KeyValue::new(SERVICE_NAMESPACE, "trogonai"))
        .with_detectors(&[
            Box::new(TelemetryResourceDetector),
            Box::new(EnvResourceDetector::new()),
        ]);
    let resource = match env.var("OTEL_SERVICE_NAME") {
        Ok(name) if !name.is_empty() => resource.with_service_name(name),
        _ => resource,
    }
    .build();
    let provider = SdkMeterProvider::builder()
        .with_periodic_exporter(exporter)
        .with_resource(resource)
        .build();
    global::set_meter_provider(provider.clone());
    Ok(Some(provider))
}

fn outcome<T>(result: &Result<T, ConnectError>) -> &'static str {
    result.as_ref().err().map_or("ok", |e| e.code.as_str())
}

pub(crate) async fn rpc<T>(
    operation: &'static str,
    future: impl Future<Output = Result<T, ConnectError>>,
) -> Result<T, ConnectError> {
    let result = future.await;
    let outcome = outcome(&result);
    RPC.add(
        1,
        &[KeyValue::new(OPERATION, operation), KeyValue::new(OUTCOME, outcome)],
    );
    tracing::info!(target: "board", operation, outcome, "Board RPC completed");
    result
}

pub(crate) async fn authenticate<T>(future: impl Future<Output = Result<T, ConnectError>>) -> Result<T, ConnectError> {
    let result = future.await;
    let outcome = outcome(&result);
    AUTH.add(1, &[KeyValue::new(OUTCOME, outcome)]);
    tracing::debug!(target: "board", outcome, "Board authentication completed");
    result
}

pub(crate) fn tail_error(error: &ConnectError) {
    let outcome = error.code.as_str();
    TAIL.add(1, &[KeyValue::new(OUTCOME, outcome)]);
    tracing::info!(target: "board", outcome, "Board tail terminated");
}

#[cfg(test)]
mod tests;
