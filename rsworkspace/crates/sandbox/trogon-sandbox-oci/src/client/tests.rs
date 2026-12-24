use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use futures_util::StreamExt;
use oci_client::secrets::RegistryAuth;
use secrecy::SecretString;
use tokio::net::TcpSocket;
use tokio::task::JoinHandle;
use trogon_sandbox_contract::ArtifactType;
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::registry_client;
use crate::registry_route::RegistryRoute;
use crate::{
    Annotations, DockerConfigSource, Layer, OciClient, OciClientConfig, OciError, PushReceipt, RegistryCredentials,
    RegistryHost, build_push_target,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn client(insecure: &[&str], credentials: &[&str]) -> Result<OciClient, Box<dyn std::error::Error>> {
    let mut config = OciClientConfig {
        insecure_registries: insecure
            .iter()
            .map(|host| RegistryHost::new(*host))
            .collect::<Result<_, _>>()?,
        docker_config: DockerConfigSource::Disabled,
        credentials: BTreeMap::new(),
    };
    for registry in credentials {
        config.credentials.insert(
            RegistryHost::new(*registry)?,
            RegistryCredentials::new("operator", SecretString::from("secret")),
        );
    }
    Ok(OciClient::new(config)?)
}

#[test]
fn loopback_routing_and_name_pinning_need_the_opt_in() -> TestResult {
    let strict = client(&[], &[])?;
    let opted_in = strict.clone().allow_loopback_http();
    for loopback in ["oci.localhost:8200", "localhost:5000", "127.0.0.1:5000", "[::1]:5000"] {
        assert_eq!(strict.route(loopback), RegistryRoute::Https, "{loopback}");
        assert_eq!(opted_in.route(loopback), RegistryRoute::LoopbackHttp, "{loopback}");
    }
    assert_eq!(opted_in.route("ghcr.io"), RegistryRoute::Https);
    assert_eq!(opted_in.route("10.0.0.5:5000"), RegistryRoute::Https);
    Ok(())
}

#[test]
fn a_configured_insecure_registry_is_not_the_loopback_route() -> TestResult {
    let configured = client(&["oci.localhost:8200"], &[])?.allow_loopback_http();
    assert_eq!(configured.route("oci.localhost:8200"), RegistryRoute::ConfiguredHttp);
    Ok(())
}

#[test]
fn loopback_http_is_anonymous_even_with_credentials() -> TestResult {
    let registry = "127.0.0.1:5000";
    let strict = client(&[], &[registry])?;
    assert!(matches!(strict.registry_auth(registry)?, RegistryAuth::Basic(..)));
    let opted_in = strict.allow_loopback_http();
    assert!(matches!(opted_in.registry_auth(registry)?, RegistryAuth::Anonymous));
    Ok(())
}

#[tokio::test]
async fn a_push_to_a_registry_that_stops_answering_fails() -> TestResult {
    // Passes the version check, then holds every other request far longer than the client is told to wait.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v2/"))
        .respond_with(ResponseTemplate::new(200))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(60)))
        .mount(&server)
        .await;
    let registry = server.address().to_string();
    let mut client = client(&[&registry], &[])?;
    client.inner = registry_client(&client.insecure_registries, Duration::from_secs(1));
    let layers = vec![Layer {
        data: b"rootfs".to_vec(),
        media_type: "application/octet-stream".into(),
        annotations: Annotations::default(),
    }];
    let annotations = Annotations::default();
    let target = build_push_target(&registry, "repo", ArtifactType::SandboxRootfsV1, &layers, &annotations)?;

    let pushed = tokio::time::timeout(
        Duration::from_secs(20),
        client.push_artifact(&target, layers, annotations),
    )
    .await;

    assert!(matches!(&pushed, Ok(Err(error)) if error.is_transient()), "{pushed:?}");
    Ok(())
}

/// How [`paced_registry`] reads the body of a layer upload.
#[derive(Clone, Copy)]
enum Pace {
    /// 10 MiB per second, from start to end.
    Steady,
    /// The first MiB, and then nothing.
    Stalls,
}

/// A registry that accepts blobs only as one request each, and reads layers at `pace`. The small receive buffer keeps
/// the kernel from taking what the registry has not read.
async fn paced_registry(pace: Pace) -> Result<(String, JoinHandle<()>), Box<dyn std::error::Error>> {
    let socket = TcpSocket::new_v4()?;
    socket.set_recv_buffer_size(64 * 1024)?;
    socket.bind(([127, 0, 0, 1], 0).into())?;
    let listener = socket.listen(16)?;
    let registry = listener.local_addr()?.to_string();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| async move {
        let status = match request.method().as_str() {
            "POST" => StatusCode::ACCEPTED,
            "GET" => StatusCode::OK,
            _ => StatusCode::CREATED,
        };
        let mut body = request.into_body().into_data_stream();
        let mut unpaced = 0;
        while let Some(Ok(data)) = body.next().await {
            unpaced += data.len();
            if unpaced >= 1024 * 1024 {
                unpaced = 0;
                match pace {
                    Pace::Steady => tokio::time::sleep(Duration::from_millis(100)).await,
                    Pace::Stalls => std::future::pending().await,
                }
            }
        }
        (status, [("location", "/v2/repo/blobs/uploads/1")])
    });
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((registry, task))
}

/// Pushes one 32 MiB layer with a 1 s idle deadline to a registry that reads it at `pace`.
async fn push_paced(pace: Pace) -> Result<Result<PushReceipt, OciError>, Box<dyn std::error::Error>> {
    let (registry, server) = paced_registry(pace).await?;
    let mut client = client(&[&registry], &[])?;
    client.inner = registry_client(&client.insecure_registries, Duration::from_secs(1));
    let layers = vec![Layer {
        data: vec![7; 32 * 1024 * 1024],
        media_type: "application/octet-stream".into(),
        annotations: Annotations::default(),
    }];
    let annotations = Annotations::default();
    let target = build_push_target(&registry, "repo", ArtifactType::SandboxRootfsV1, &layers, &annotations)?;
    let pushed = tokio::time::timeout(
        Duration::from_secs(60),
        client.push_artifact(&target, layers, annotations),
    )
    .await;
    server.abort();
    Ok(pushed?)
}

#[tokio::test]
async fn a_slow_upload_that_keeps_moving_outlasts_the_idle_deadline() -> TestResult {
    let started = Instant::now();

    push_paced(Pace::Steady).await??;

    assert!(started.elapsed() > Duration::from_secs(3), "{:?}", started.elapsed());
    Ok(())
}

#[tokio::test]
async fn an_upload_that_stalls_fails_after_the_idle_deadline() -> TestResult {
    let started = Instant::now();

    let pushed = push_paced(Pace::Stalls).await?;

    assert!(
        matches!(&pushed, Err(OciError::Unreachable(reason)) if reason.contains("made no progress for 1s")),
        "{pushed:?}"
    );
    assert!(started.elapsed() >= Duration::from_secs(1), "{:?}", started.elapsed());
    Ok(())
}
