use oci_client::secrets::RegistryAuth;
use tracing::instrument;
use trogon_sandbox_contract::OciArtifactRef;

use crate::constants::{ERROR_BODY_SNIPPET_CHARS, MANIFEST_DELETE_TIMEOUT};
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
        let request = apply_registry_auth(
            http.delete(&url).timeout(MANIFEST_DELETE_TIMEOUT),
            &self.registry_auth(registry)?,
        );

        let response = request.send().await.map_err(request_error)?;

        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let body = response.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(ERROR_BODY_SNIPPET_CHARS).collect();
        let code = status.as_u16();
        let message = format!("delete manifest {} returned HTTP {code}: {snippet}", target.digest);
        // A gateway that gave up on the registry does not know whether the delete was applied.
        if matches!(code, 502 | 504) {
            return Err(OciError::Unanswered(message));
        }
        Err(OciError::from_status(code, message))
    }
}

/// Only a request that was never sent is known not to have deleted anything: one that could not be built or could not
/// connect. Any other failure, a timeout, a reset, or an unreadable answer, leaves the outcome unknown.
fn request_error(error: reqwest::Error) -> OciError {
    let error = error.without_url();
    if error.is_builder() {
        OciError::RegistryRejected(format!("delete request could not be built: {error}"))
    } else if error.is_connect() && !error.is_timeout() {
        OciError::Unreachable(format!("delete request failed: {error}"))
    } else {
        OciError::Unanswered(format!("delete request got no answer: {error}"))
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
