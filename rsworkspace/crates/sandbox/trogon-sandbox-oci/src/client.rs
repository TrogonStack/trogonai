use std::time::Duration;

use oci_client::Reference;
use oci_client::client::{Client, ClientProtocol};
use oci_client::secrets::RegistryAuth;
use tokio::time::Instant;
use trogon_std::env::SystemEnv;

use crate::auth::AuthResolver;
use crate::constants::{METADATA_DEADLINE, REGISTRY_IDLE_TIMEOUT};
use crate::loopback::is_loopback_registry;
use crate::registry_route::RegistryRoute;
use crate::transport::BoundedRegistry;
use crate::{OciClientConfig, OciError, OciMetrics, RegistryClient, RegistryHost};

/// The handle behind pushes and unbounded pulls, failing a request that makes no progress for `idle`.
fn registry_client(insecure_registries: &[RegistryHost], idle: Duration) -> RegistryClient {
    let protocol = if insecure_registries.is_empty() {
        ClientProtocol::Https
    } else {
        ClientProtocol::HttpsExcept(insecure_registries.iter().map(ToString::to_string).collect())
    };
    RegistryClient::new(protocol, idle)
}

/// A digest-verifying client for OCI registries.
///
/// Push, pull, referrer, readiness, container-image, and tag operations are implemented in
/// separate modules and share this handle. Cloning is cheap: the HTTP clients share their pools.
#[derive(Clone)]
pub struct OciClient {
    inner: RegistryClient,
    auth: AuthResolver,
    pub(crate) metrics: Option<OciMetrics>,
    pub(crate) http: reqwest::Client,
    insecure_registries: Vec<RegistryHost>,
    loopback_http: bool,
}

impl OciClient {
    /// A client that fails when the Docker config cannot be read or parsed, or when a path that
    /// was configured explicitly does not exist. Only a missing config at the default location
    /// yields a client without stored credentials.
    pub fn new(config: OciClientConfig) -> Result<Self, OciError> {
        Self::with_metrics(config, None)
    }

    /// Like [`Self::new`], recording transfer metrics when `metrics` is set.
    pub fn with_metrics(config: OciClientConfig, metrics: Option<OciMetrics>) -> Result<Self, OciError> {
        let auth = AuthResolver::new(&config, &SystemEnv)?;
        Ok(Self::assemble(config, auth, metrics))
    }

    fn assemble(config: OciClientConfig, auth: AuthResolver, metrics: Option<OciMetrics>) -> Self {
        let inner = registry_client(&config.insecure_registries, REGISTRY_IDLE_TIMEOUT);
        Self {
            inner,
            auth,
            metrics,
            http: reqwest::Client::new(),
            insecure_registries: config.insecure_registries,
            loopback_http: false,
        }
    }

    /// Reaches loopback registries (`localhost`, `*.localhost`, `127.0.0.0/8`, `::1`) over plain
    /// HTTP, in addition to the configured insecure registries. Other registries stay HTTPS-only.
    /// Applies to the bounded transport and to deletes, which cover pulls of guests and images.
    ///
    /// Requests on this path are always anonymous: stored or explicit credentials are never sent
    /// over plain HTTP. `*.localhost` names are pinned to the loopback addresses on this path only.
    /// A loopback registry that is also listed in the configured insecure registries keeps the
    /// operator's setting and its credentials.
    #[must_use]
    pub fn allow_loopback_http(mut self) -> Self {
        self.loopback_http = true;
        self
    }

    /// Sends requests anonymously when the Docker config delegates a registry to a credential
    /// helper or store that this client cannot run, instead of failing. The helper error is logged
    /// as a warning. A registry that needs credentials then answers 401, which is reported as such.
    #[must_use]
    pub fn with_anonymous_fallback(mut self) -> Self {
        self.auth.anonymous_on_helper_error = true;
        self
    }

    pub(crate) fn transport(
        &self,
        reference: &Reference,
        auth: RegistryAuth,
        deadline: Instant,
    ) -> Result<BoundedRegistry, OciError> {
        let registry = reference.resolve_registry();
        if self.route(registry) == RegistryRoute::LoopbackHttp {
            let mut insecure = self.insecure_registries.clone();
            insecure.push(RegistryHost::new(registry)?);
            return BoundedRegistry::new(reference, RegistryAuth::Anonymous, &insecure, deadline, true);
        }
        BoundedRegistry::new(reference, auth, &self.insecure_registries, deadline, false)
    }

    pub(crate) fn inner(&self) -> &Client {
        self.inner.requests()
    }

    /// The handle that pushes images. Everything else goes through [`Self::inner`].
    pub(crate) fn pusher(&self) -> &RegistryClient {
        &self.inner
    }

    /// The credentials for `registry`, or anonymous when the request will go over loopback HTTP.
    /// Skips the credential lookup entirely on that route.
    pub(crate) fn registry_auth(&self, registry: &str) -> Result<RegistryAuth, OciError> {
        if self.route(registry) == RegistryRoute::LoopbackHttp {
            return Ok(RegistryAuth::Anonymous);
        }
        self.auth.auth_for_registry(registry)
    }

    pub(crate) fn route(&self, registry: &str) -> RegistryRoute {
        if self
            .insecure_registries
            .iter()
            .any(|insecure| insecure.as_str() == registry)
        {
            RegistryRoute::ConfiguredHttp
        } else if self.loopback_http && is_loopback_registry(registry) {
            RegistryRoute::LoopbackHttp
        } else {
            RegistryRoute::Https
        }
    }
}

pub(crate) fn metadata_deadline() -> Instant {
    Instant::now() + METADATA_DEADLINE
}

#[cfg(test)]
mod tests;
