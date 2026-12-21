use super::*;
use opentelemetry::metrics::MeterProvider as _;
use opentelemetry_sdk::metrics::{
    InMemoryMetricExporter,
    data::{AggregatedMetrics, MetricData},
};
use std::collections::BTreeMap;
use trogon_semconv::metric::{BOARD_AUTHENTICATION_ATTEMPTS, BOARD_RPC_REQUESTS, BOARD_TAIL_ERRORS};
#[test]
fn exports_registry_counters_with_only_closed_attributes() {
    let exporter = InMemoryMetricExporter::default();
    let provider = SdkMeterProvider::builder()
        .with_periodic_exporter(exporter.clone())
        .build();
    // A private meter provider, not the process-global one: the counters must not bind to the
    // noop meter another test may have already captured through `METRICS`.
    let metrics = BoardMetrics::from_meter(&provider.meter(SERVICE_NAME));
    let failure = ConnectError::new(connectrpc::ErrorCode::PermissionDenied, "private error detail");
    // The same shape `telemetry::rpc` and `telemetry::authenticate` record in production: an
    // authentication scoped inside an RPC, then a failing RPC and its tail error.
    let get_board = {
        let authentication: Result<&str, ConnectError> = Ok("private response");
        metrics.record_authentication(&authentication);
        authentication
    };
    metrics.record_rpc("GetBoard", &get_board);
    assert!(matches!(get_board, Ok("private response")));
    let write_message: Result<(), ConnectError> = Err(failure.clone());
    metrics.record_rpc("WriteMessage", &write_message);
    assert!(write_message.is_err());
    metrics.record_tail_error(&failure);
    provider.force_flush().unwrap();

    let mut observed = BTreeMap::<String, Vec<Vec<(String, String)>>>::new();
    for resource in exporter.get_finished_metrics().unwrap() {
        for scope in resource.scope_metrics() {
            assert_eq!(scope.scope().name(), "trogonai-board");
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
    observed.get_mut(BOARD_RPC_REQUESTS).unwrap().sort();
    assert_eq!(
        observed,
        BTreeMap::from([
            (
                BOARD_RPC_REQUESTS.into(),
                vec![
                    labels(&[(OPERATION, "GetBoard"), (OUTCOME, "ok")]),
                    labels(&[(OPERATION, "WriteMessage"), (OUTCOME, "permission_denied")])
                ]
            ),
            (BOARD_AUTHENTICATION_ATTEMPTS.into(), vec![labels(&[(OUTCOME, "ok")])]),
            (
                BOARD_TAIL_ERRORS.into(),
                vec![labels(&[(OUTCOME, "permission_denied")])]
            ),
        ])
    );
    provider.shutdown().unwrap();
}

#[tokio::test]
async fn production_entry_points_pass_results_through() {
    // In this binary the process-global METRICS bind to the noop meter, so the wrappers'
    // counters are not observable here; the recording they delegate to is asserted by the
    // test above through a private provider. This pins the pass-through behaviour.
    let failure = ConnectError::new(connectrpc::ErrorCode::PermissionDenied, "private error detail");
    rpc("GetBoard", authenticate(async { Ok("private response") }))
        .await
        .unwrap();
    rpc("WriteMessage", async { Err::<(), _>(failure.clone()) })
        .await
        .unwrap_err();
    tail_error(&failure);
}
