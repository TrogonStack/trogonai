use anyhow::{Context, Result, ensure};
use axum::{Router, body::Bytes, http::StatusCode, routing::post};
use opentelemetry::metrics::MeterProvider as _;
use opentelemetry_proto::tonic::{collector::metrics::v1::ExportMetricsServiceRequest, common::v1::any_value};
use prost::Message as _;
use std::process::Command;
use tokio::{net::TcpListener, sync::mpsc};
use trogon_semconv::metric::build_board_rpc_requests;
use trogon_std::env::{ReadEnv as _, SystemEnv};

#[tokio::test]
async fn exports_board_metrics_with_resource_identity() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}/v1/metrics", listener.local_addr()?);
    let (send, mut received) = mpsc::unbounded_channel();
    let routes = Router::new().route(
        "/v1/metrics",
        post(move |body: Bytes| async move {
            let _ = send.send(body);
            StatusCode::OK
        }),
    );
    tokio::spawn(async move { axum::serve(listener, routes).await });

    for (resource_attributes, service_name, expected_name, expected_namespace) in [
        ("", "", "trogon-board", "trogonai"),
        (
            "service.name=resource-board,service.namespace=tenant,deployment.environment.name=test",
            "",
            "resource-board",
            "tenant",
        ),
        (
            "service.name=resource-board",
            "deployed-board",
            "deployed-board",
            "trogonai",
        ),
    ] {
        let executable = std::env::current_exe()?;
        let endpoint = endpoint.clone();
        let child = tokio::task::spawn_blocking(move || {
            let mut command = Command::new(executable);
            command
                .args(["--exact", "emit_metrics_in_isolated_process", "--ignored"])
                .env_clear()
                .env("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", endpoint)
                .env("OTEL_EXPORTER_OTLP_METRICS_PROTOCOL", "http/protobuf")
                .env("OTEL_RESOURCE_ATTRIBUTES", resource_attributes)
                .env("OTEL_SERVICE_NAME", service_name);
            if let Some(profile) = SystemEnv.var_os("LLVM_PROFILE_FILE") {
                command.env("LLVM_PROFILE_FILE", profile);
            }
            command.output()
        })
        .await??;
        ensure!(
            child.status.success(),
            "metrics child failed: {}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        let body = received.try_recv().context("collector did not receive metrics")?;
        let request = ExportMetricsServiceRequest::decode(body)?;
        let resource = request
            .resource_metrics
            .first()
            .and_then(|metrics| metrics.resource.as_ref())
            .context("export did not include resource attributes")?;
        let attribute = |key: &str| {
            resource.attributes.iter().find_map(|attribute| {
                if attribute.key != key {
                    return None;
                }
                match attribute.value.as_ref()?.value.as_ref()? {
                    any_value::Value::StringValue(value) => Some(value.as_str()),
                    _ => None,
                }
            })
        };
        assert_eq!(attribute("service.name"), Some(expected_name));
        assert_eq!(attribute("service.namespace"), Some(expected_namespace));
        assert_eq!(attribute("telemetry.sdk.language"), Some("rust"));
        if resource_attributes.contains("deployment.environment.name=test") {
            assert_eq!(attribute("deployment.environment.name"), Some("test"));
        }
    }
    Ok(())
}

#[test]
#[ignore = "Runs in a subprocess to isolate the OpenTelemetry environment"]
fn emit_metrics_in_isolated_process() -> Result<()> {
    let provider = board_server::telemetry::init_metrics()?.context("the metrics endpoint should enable export")?;
    build_board_rpc_requests(&provider.meter("board-server")).add(1, &[]);
    provider.shutdown()?;
    Ok(())
}
