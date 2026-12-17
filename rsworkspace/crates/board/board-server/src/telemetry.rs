mod constants;

use self::constants::{CERTIFICATE_VARIABLES, DEFAULT_TIMEOUT, SERVICE_NAME, TIMEOUT_VARIABLES};
use anyhow::{Context as _, anyhow, ensure};
use connectrpc::ConnectError;
use opentelemetry::{KeyValue, global, metrics::Counter};
use opentelemetry_otlp::WithHttpConfig as _;
use opentelemetry_sdk::{
    Resource,
    metrics::SdkMeterProvider,
    resource::{EnvResourceDetector, TelemetryResourceDetector},
};
use std::{future::Future, path::PathBuf, sync::LazyLock, time::Duration};
use trogon_semconv::attribute::{OPERATION, OUTCOME, SERVICE_NAMESPACE};
use trogon_std::env::{ReadEnv, SystemEnv};

use trogon_semconv::metric::{build_board_authentication_attempts, build_board_rpc_requests, build_board_tail_errors};

static RPC: LazyLock<Counter<u64>> = LazyLock::new(|| build_board_rpc_requests(&global::meter(SERVICE_NAME)));
static AUTH: LazyLock<Counter<u64>> =
    LazyLock::new(|| build_board_authentication_attempts(&global::meter(SERVICE_NAME)));
static TAIL: LazyLock<Counter<u64>> = LazyLock::new(|| build_board_tail_errors(&global::meter(SERVICE_NAME)));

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
    let mut builder = opentelemetry_otlp::MetricExporter::builder().with_http();
    if let Some(roots) = CollectorRoots::from_env(env)? {
        builder = builder.with_http_client(collector_client(roots, collector_timeout(env))?);
    }
    let exporter = builder.build()?;
    let resource = Resource::builder_empty()
        .with_attribute(KeyValue::new(SERVICE_NAMESPACE, "trogonai"))
        .with_detectors(&[
            Box::new(TelemetryResourceDetector),
            Box::new(EnvResourceDetector::new()),
        ])
        .with_service_name(SERVICE_NAME)
        .build();
    let provider = SdkMeterProvider::builder()
        .with_periodic_exporter(exporter)
        .with_resource(resource)
        .build();
    global::set_meter_provider(provider.clone());
    Ok(Some(provider))
}

struct CollectorRoots(Vec<otlp_reqwest::Certificate>);

impl CollectorRoots {
    fn from_pem(pem: &[u8]) -> anyhow::Result<Self> {
        let certificates = otlp_reqwest::Certificate::from_pem_bundle(pem)?;
        ensure!(!certificates.is_empty(), "the OTLP CA bundle holds no PEM certificates");
        Ok(Self(certificates))
    }

    fn from_env(env: &impl ReadEnv) -> anyhow::Result<Option<Self>> {
        let Some((variable, path)) = CERTIFICATE_VARIABLES.iter().find_map(|variable| {
            env.var_os(variable)
                .filter(|path| path.to_str().is_none_or(|path| !path.trim().is_empty()))
                .map(|path| (*variable, PathBuf::from(path)))
        }) else {
            return Ok(None);
        };
        let pem = std::fs::read(&path).with_context(|| format!("read {variable} at {}", path.display()))?;
        Self::from_pem(&pem)
            .with_context(|| format!("parse {variable}"))
            .map(Some)
    }
}

fn collector_timeout(env: &impl ReadEnv) -> Duration {
    TIMEOUT_VARIABLES
        .iter()
        .find_map(|variable| env.var(variable).ok()?.parse().ok())
        .map_or(DEFAULT_TIMEOUT, Duration::from_millis)
}

// reqwest's blocking client owns a runtime, which panics when it is built
// inside the async runtime that calls this, so it is built on its own thread.
fn collector_client(roots: CollectorRoots, timeout: Duration) -> anyhow::Result<otlp_reqwest::blocking::Client> {
    let client = std::thread::spawn(move || {
        otlp_reqwest::blocking::Client::builder()
            .timeout(timeout)
            .tls_certs_merge(roots.0)
            .build()
    })
    .join()
    .map_err(|_| anyhow!("building the OTLP HTTP client panicked"))?;
    Ok(client?)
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
