use std::collections::BTreeMap;

use oci_client::secrets::RegistryAuth;
use secrecy::ExposeSecret;
use trogon_std::env::ReadEnv;

use crate::docker_credentials::DockerCredentials;
use crate::{OciClientConfig, OciError, RegistryCredentials, RegistryHost};

#[derive(Debug, Default, Clone)]
pub(crate) struct AuthResolver {
    docker: DockerCredentials,
    overrides: BTreeMap<RegistryHost, RegistryCredentials>,
    pub(crate) anonymous_on_helper_error: bool,
}

impl AuthResolver {
    pub(crate) fn new(config: &OciClientConfig, env: &impl ReadEnv) -> Result<Self, OciError> {
        Ok(Self {
            docker: DockerCredentials::load(&config.docker_config, env)?,
            overrides: config.credentials.clone(),
            anonymous_on_helper_error: false,
        })
    }

    pub(crate) fn auth_for_registry(&self, registry: &str) -> Result<RegistryAuth, OciError> {
        let normalized = normalize_registry(registry);
        let explicit = self.overrides.get(normalized).or_else(|| self.overrides.get(registry));
        let credentials = match explicit {
            Some(credentials) => Some(credentials),
            None => match self.docker.lookup(normalized) {
                Ok(found) => found,
                Err(error) if self.anonymous_on_helper_error => {
                    tracing::warn!(registry = normalized, %error, "credential helper unavailable, using anonymous access");
                    None
                }
                Err(error) => return Err(error),
            },
        };
        Ok(credentials.map_or(RegistryAuth::Anonymous, |credentials| {
            RegistryAuth::Basic(
                credentials.username.clone(),
                credentials.password.expose_secret().to_owned(),
            )
        }))
    }
}

fn normalize_registry(registry: &str) -> &str {
    registry
        .trim_end_matches('/')
        .trim_start_matches("https://")
        .trim_start_matches("http://")
}
