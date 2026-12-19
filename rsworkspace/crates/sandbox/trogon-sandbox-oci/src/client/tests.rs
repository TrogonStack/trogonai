use std::collections::BTreeMap;
use std::time::Duration;

use oci_client::secrets::RegistryAuth;
use secrecy::SecretString;
use trogon_sandbox_contract::ArtifactType;
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::registry_client;
use crate::registry_route::RegistryRoute;
use crate::{
    Annotations, DockerConfigSource, Layer, OciClient, OciClientConfig, OciError, RegistryCredentials, RegistryHost,
    build_push_target,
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

    assert!(matches!(pushed, Ok(Err(OciError::Network(_)))), "{pushed:?}");
    Ok(())
}
