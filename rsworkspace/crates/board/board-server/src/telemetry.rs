use connectrpc::ConnectError;
use opentelemetry::{KeyValue, global, metrics::Counter};
use opentelemetry_sdk::{Resource, metrics::SdkMeterProvider};
use std::{future::Future, sync::LazyLock};
use trogon_semconv::attribute::{OPERATION, OUTCOME};

const REQUESTS: &str = "board.rpc.requests";
const AUTHENTICATIONS: &str = "board.authentication.attempts";
const TAIL_ERRORS: &str = "board.tail.errors";

fn counter(name: &'static str, unit: &'static str) -> Counter<u64> {
    global::meter("board-server").u64_counter(name).with_unit(unit).build()
}
static RPC: LazyLock<Counter<u64>> = LazyLock::new(|| counter(REQUESTS, "{request}"));
static AUTH: LazyLock<Counter<u64>> = LazyLock::new(|| counter(AUTHENTICATIONS, "{attempt}"));
static TAIL: LazyLock<Counter<u64>> = LazyLock::new(|| counter(TAIL_ERRORS, "{error}"));

pub fn init_metrics() -> anyhow::Result<Option<SdkMeterProvider>> {
    if ["OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", "OTEL_EXPORTER_OTLP_ENDPOINT"]
        .iter()
        .all(|name| std::env::var_os(name).is_none())
    {
        return Ok(None);
    }
    let exporter = opentelemetry_otlp::MetricExporter::builder().with_http().build()?;
    let provider = SdkMeterProvider::builder()
        .with_periodic_exporter(exporter)
        .with_resource(Resource::builder().with_service_name("board-server").build())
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
mod tests {
    use super::*;
    #[tokio::test]
    async fn exports_registry_counters_with_only_closed_attributes() {
        use opentelemetry_sdk::metrics::{
            InMemoryMetricExporter,
            data::{AggregatedMetrics, MetricData},
        };
        use std::collections::BTreeMap;

        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_periodic_exporter(exporter.clone())
            .build();
        global::set_meter_provider(provider.clone());
        let failure = ConnectError::new(connectrpc::ErrorCode::PermissionDenied, "private error detail");
        rpc("GetBoard", async {
            authenticate(async { Ok("private response") }).await
        })
        .await
        .unwrap();
        rpc("WriteMessage", async { Err::<(), _>(failure.clone()) })
            .await
            .unwrap_err();
        tail_error(&failure);
        provider.force_flush().unwrap();

        let mut observed = BTreeMap::<String, Vec<Vec<(String, String)>>>::new();
        for resource in exporter.get_finished_metrics().unwrap() {
            for scope in resource.scope_metrics() {
                for metric in scope.metrics() {
                    let AggregatedMetrics::U64(MetricData::Sum(sum)) = metric.data() else {
                        panic!("expected a counter");
                    };
                    for point in sum.data_points() {
                        assert_eq!(point.value(), 1);
                        let mut labels = point
                            .attributes()
                            .map(|kv| (kv.key.to_string(), kv.value.to_string()))
                            .collect::<Vec<_>>();
                        labels.sort();
                        observed.entry(metric.name().into()).or_default().push(labels);
                    }
                }
            }
        }
        let labels = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<Vec<_>>()
        };
        observed.get_mut(REQUESTS).unwrap().sort();
        assert_eq!(
            observed,
            BTreeMap::from([
                (
                    REQUESTS.into(),
                    vec![
                        labels(&[(OPERATION, "GetBoard"), (OUTCOME, "ok")]),
                        labels(&[(OPERATION, "WriteMessage"), (OUTCOME, "permission_denied")])
                    ]
                ),
                (AUTHENTICATIONS.into(), vec![labels(&[(OUTCOME, "ok")])]),
                (TAIL_ERRORS.into(), vec![labels(&[(OUTCOME, "permission_denied")])]),
            ])
        );
        provider.shutdown().unwrap();
    }
}
