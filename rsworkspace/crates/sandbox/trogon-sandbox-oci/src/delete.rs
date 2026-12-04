use oci_client::secrets::RegistryAuth;
use tracing::instrument;
use trogon_sandbox_contract::OciArtifactRef;

use crate::constants::ERROR_BODY_SNIPPET_CHARS;
use crate::loopback::resolve_localhost_names;
use crate::references::digest_reference;
use crate::registry_route::RegistryRoute;
use crate::{OciClient, OciError};

impl OciClient {
    /// Deletes the manifest the artifact is pinned to.
    #[instrument(skip(self), fields(registry = %target.registry, repository = %target.repository, digest = %target.digest))]
    pub async fn delete_artifact(&self, target: &OciArtifactRef) -> Result<(), OciError> {
        let reference = digest_reference(target)?;
        let registry = reference.resolve_registry();
        let route = self.route(registry);
        let url = format!(
            "{}://{registry}/v2/{}/manifests/{}",
            route.scheme(),
            reference.repository(),
            target.digest
        );
        let http = if route == RegistryRoute::LoopbackHttp {
            resolve_localhost_names(reqwest::Client::builder(), registry)
                .build()
                .map_err(request_error)?
        } else {
            self.http.clone()
        };
        let request = apply_registry_auth(http.delete(&url), &self.registry_auth(registry)?);

        let response = request.send().await.map_err(request_error)?;

        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let body = response.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(ERROR_BODY_SNIPPET_CHARS).collect();
        Err(OciError::RegistryRejected(format!(
            "delete manifest {} returned HTTP {}: {snippet}",
            target.digest,
            status.as_u16()
        )))
    }
}

fn request_error(error: reqwest::Error) -> OciError {
    if error.is_timeout() || error.is_connect() {
        OciError::Network(oci_client::errors::OciDistributionError::IoError(
            std::io::Error::other(error.without_url().to_string()),
        ))
    } else {
        OciError::RegistryRejected(format!("delete request failed: {}", error.without_url()))
    }
}

fn apply_registry_auth(request: reqwest::RequestBuilder, auth: &RegistryAuth) -> reqwest::RequestBuilder {
    match auth {
        RegistryAuth::Anonymous => request,
        RegistryAuth::Basic(user, password) => request.basic_auth(user, Some(password)),
        RegistryAuth::Bearer(token) => request.bearer_auth(token),
    }
}

#[cfg(test)]
mod tests;
