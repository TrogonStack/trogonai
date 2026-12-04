use std::collections::BTreeMap;

use oci_client::secrets::RegistryAuth;
use secrecy::SecretString;

use crate::registry_route::RegistryRoute;
use crate::{DockerConfigSource, OciClient, OciClientConfig, RegistryCredentials, RegistryHost};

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
