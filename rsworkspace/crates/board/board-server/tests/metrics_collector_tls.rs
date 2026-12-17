#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt as _;
use std::{ffi::OsStr, process::Command};

use anyhow::{Context, Result};
use axum::{Router, body::Bytes, http::StatusCode, routing::post};
use axum_server::tls_rustls::RustlsConfig;
use opentelemetry::metrics::MeterProvider as _;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use prost::Message as _;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair, KeyUsagePurpose};
use tokio::sync::mpsc;
use trogon_semconv::metric::{BOARD_RPC_REQUESTS, build_board_rpc_requests};
use trogon_std::env::{InMemoryEnv, ReadEnv as _, SystemEnv};

const METRICS_INITIALIZED: &str = "board metrics initialized";

struct PrivateCollector {
    endpoint: String,
    ca: String,
    received: mpsc::UnboundedReceiver<Bytes>,
}

async fn private_collector() -> Result<PrivateCollector> {
    trogon_std::tls::install_default_crypto_provider();
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate()?)?;
    let key = KeyPair::generate()?;
    let certificate = CertificateParams::new(vec!["localhost".into()])?.signed_by(&key, &*ca)?;
    let tls = RustlsConfig::from_pem(certificate.pem().into_bytes(), key.serialize_pem().into_bytes()).await?;

    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let (send, received) = mpsc::unbounded_channel();
    let routes = Router::new().route(
        "/v1/metrics",
        post(move |body: Bytes| async move {
            let _ = send.send(body);
            StatusCode::OK
        }),
    );
    let server = axum_server::from_tcp_rustls(listener, tls)?;
    tokio::spawn(async move { server.serve(routes.into_make_service()).await });
    Ok(PrivateCollector {
        endpoint: format!("https://localhost:{port}/v1/metrics"),
        ca: ca.pem(),
        received,
    })
}

async fn export_in_child(endpoint: &str, certificate: &[(&str, &OsStr)]) -> Result<std::process::Output> {
    let executable = std::env::current_exe()?;
    let endpoint = endpoint.to_owned();
    let certificate = certificate
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_os_string()))
        .collect::<Vec<_>>();
    Ok(tokio::task::spawn_blocking(move || {
        let mut command = Command::new(executable);
        command
            .args([
                "--exact",
                "export_metrics_in_isolated_process",
                "--ignored",
                "--nocapture",
            ])
            .env_clear()
            .env("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", endpoint)
            .env("OTEL_EXPORTER_OTLP_METRICS_PROTOCOL", "http/protobuf")
            .envs(certificate);
        if let Some(profile) = SystemEnv.var_os("LLVM_PROFILE_FILE") {
            command.env("LLVM_PROFILE_FILE", profile);
        }
        command.output()
    })
    .await??)
}

fn exported_metric_names(body: Bytes) -> Result<Vec<String>> {
    let request = ExportMetricsServiceRequest::decode(body)?;
    Ok(request
        .resource_metrics
        .iter()
        .flat_map(|resource| &resource.scope_metrics)
        .flat_map(|scope| &scope.metrics)
        .map(|metric| metric.name.clone())
        .collect())
}

#[tokio::test]
async fn a_collector_behind_a_private_ca_receives_metrics_with_its_bundle() -> Result<()> {
    let mut collector = private_collector().await?;
    let bundle = tempfile::NamedTempFile::new()?;
    std::fs::write(bundle.path(), &collector.ca)?;
    let bundle_path = bundle.path().as_os_str();

    let child = export_in_child(&collector.endpoint, &[("OTEL_EXPORTER_OTLP_CERTIFICATE", bundle_path)]).await?;

    let body = collector.received.try_recv().with_context(|| {
        format!(
            "collector did not receive metrics: {}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        )
    })?;
    assert_eq!(exported_metric_names(body)?, vec![BOARD_RPC_REQUESTS.to_string()]);
    Ok(())
}

#[tokio::test]
async fn the_metrics_certificate_takes_precedence_over_the_shared_one() -> Result<()> {
    let mut collector = private_collector().await?;
    let bundle = tempfile::NamedTempFile::new()?;
    std::fs::write(bundle.path(), &collector.ca)?;
    let bundle_path = bundle.path().as_os_str();

    export_in_child(
        &collector.endpoint,
        &[
            ("OTEL_EXPORTER_OTLP_METRICS_CERTIFICATE", bundle_path),
            ("OTEL_EXPORTER_OTLP_CERTIFICATE", OsStr::new("/nonexistent/otlp-ca.pem")),
        ],
    )
    .await?;

    assert!(collector.received.try_recv().is_ok(), "the metrics bundle must be used");
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_bundle_path_that_is_not_utf8_is_still_read() -> Result<()> {
    let mut collector = private_collector().await?;
    let directory = tempfile::tempdir()?;
    let bundle_path = directory.path().join(OsStr::from_bytes(b"otlp-ca-\xff.pem"));
    std::fs::write(&bundle_path, &collector.ca)?;

    export_in_child(
        &collector.endpoint,
        &[("OTEL_EXPORTER_OTLP_CERTIFICATE", bundle_path.as_os_str())],
    )
    .await?;

    assert!(
        collector.received.try_recv().is_ok(),
        "the bundle at a non-UTF-8 path must be used"
    );
    Ok(())
}

#[tokio::test]
async fn a_collector_behind_a_private_ca_is_refused_without_its_bundle() -> Result<()> {
    let mut collector = private_collector().await?;

    let child = export_in_child(&collector.endpoint, &[]).await?;

    assert!(
        String::from_utf8_lossy(&child.stdout).contains(METRICS_INITIALIZED),
        "metrics must initialize before the export is refused: {}",
        String::from_utf8_lossy(&child.stderr)
    );
    assert!(collector.received.try_recv().is_err());
    Ok(())
}

#[test]
fn a_collector_bundle_without_certificates_is_rejected() -> Result<()> {
    let bundle = tempfile::NamedTempFile::new()?;
    std::fs::write(bundle.path(), "not a certificate")?;
    let env = InMemoryEnv::new();
    env.set(
        "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
        "https://localhost:4318/v1/metrics",
    );
    env.set(
        "OTEL_EXPORTER_OTLP_CERTIFICATE",
        bundle.path().to_str().context("temporary path is not UTF-8")?,
    );
    assert!(board_server::telemetry::init_metrics_with_env(&env).is_err());
    Ok(())
}

#[test]
fn a_missing_collector_bundle_is_rejected() {
    let env = InMemoryEnv::new();
    env.set(
        "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
        "https://localhost:4318/v1/metrics",
    );
    env.set("OTEL_EXPORTER_OTLP_CERTIFICATE", "/nonexistent/otlp-ca.pem");
    assert!(board_server::telemetry::init_metrics_with_env(&env).is_err());
}

#[test]
#[ignore = "Runs in a subprocess to isolate the OpenTelemetry environment"]
fn export_metrics_in_isolated_process() -> Result<()> {
    let provider = board_server::telemetry::init_metrics()?.context("the metrics endpoint should enable export")?;
    println!("{METRICS_INITIALIZED}");
    build_board_rpc_requests(&provider.meter("trogonai-board")).add(1, &[]);
    provider.shutdown()?;
    Ok(())
}
