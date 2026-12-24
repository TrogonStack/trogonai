use std::collections::BTreeMap;
use std::io::{self, Read};
use std::net::SocketAddr;
use std::time::Duration;

use trogonai_harness_host_native::tls_roots::ExtraTlsRoots;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

use crate::http::{Request, Response, hop_by_hop};
use crate::policy::Target;
use crate::{EgressError, MAX_RESPONSE_BYTES};

#[derive(Debug, Default)]
struct PublicResolver;

impl Resolver for PublicResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let addresses = DefaultResolver::default().resolve(uri, config, timeout)?;
        validate_addresses(&addresses).map_err(ureq::Error::Io)?;
        Ok(addresses)
    }
}

pub(crate) fn validate_addresses(addresses: &[SocketAddr]) -> io::Result<()> {
    if addresses.is_empty()
        || addresses
            .iter()
            .any(|address| !trogonai_harness_tools::url_policy::is_public_address(address.ip()))
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "resolved destination is not public",
        ));
    }
    Ok(())
}

pub(crate) struct Upstream(ureq::Agent);

impl Upstream {
    /// The production upstream: public destinations only, HTTPS only, and TLS
    /// trusting the bundled public roots plus `extra_roots` when given.
    pub fn new(extra_roots: Option<&ExtraTlsRoots>) -> Self {
        Self::build(extra_roots, PublicResolver)
    }

    fn build(extra_roots: Option<&ExtraTlsRoots>, resolver: impl Resolver + 'static) -> Self {
        // Only the root set differs: the configuration `ExtraTlsRoots` built
        // already holds the bundled roots, and verification stays on.
        let roots = extra_roots.map_or(ureq::tls::RootCerts::WebPki, |roots| {
            roots.tls_config().root_certs().clone()
        });
        // Left unset, `ureq` takes the process default provider, or `ring`,
        // which has no post-quantum group.
        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(roots)
            .unversioned_rustls_crypto_provider(crate::tls::crypto_provider())
            .build();
        let config = ureq::Agent::config_builder()
            .https_only(true)
            .proxy(None)
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .max_idle_connections(0)
            .timeout_global(Some(Duration::from_secs(15)))
            .tls_config(tls);
        Self(ureq::Agent::with_parts(
            config.build(),
            DefaultConnector::default(),
            resolver,
        ))
    }

    /// The production configuration with a test resolver, so a loopback peer
    /// can stand in for a public destination.
    #[cfg(test)]
    pub fn with_resolver(extra_roots: Option<&ExtraTlsRoots>, resolver: impl Resolver + 'static) -> Self {
        Self::build(extra_roots, resolver)
    }

    #[cfg(test)]
    pub fn with_agent(agent: ureq::Agent) -> Self {
        Self(agent)
    }

    pub fn send(&self, target: &Target, request: Request) -> Result<Response, EgressError> {
        let mut builder = ureq::http::Request::builder()
            .method(request.method.as_str())
            .uri(target.url.retrieval_url());
        let nominated = request
            .headers
            .get("connection")
            .map(|value| {
                value
                    .split(',')
                    .map(|name| name.trim().to_ascii_lowercase())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for (name, value) in request.headers {
            if !hop_by_hop(&name)
                && !matches!(name.as_str(), "host" | "content-length" | "accept-encoding")
                && !nominated.contains(&name)
            {
                builder = builder.header(name, value);
            }
        }
        let body = builder
            .header("accept-encoding", "identity")
            .body(request.body)
            .map_err(|_| EgressError::Protocol)?;
        let response = self.0.run(body).map_err(|_| EgressError::Upstream)?;
        let status = response.status().as_u16();
        if response
            .headers()
            .get("content-encoding")
            .is_some_and(|encoding| encoding != "identity")
        {
            return Err(EgressError::Upstream);
        }
        let nominated = response
            .headers()
            .get("connection")
            .and_then(|value| value.to_str().ok())
            .map(|value| {
                value
                    .split(',')
                    .map(|name| name.trim().to_ascii_lowercase())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut headers = BTreeMap::new();
        for (name, value) in response.headers() {
            if !nominated.iter().any(|nominated| nominated == name.as_str())
                && let Ok(value) = value.to_str()
            {
                headers.insert(name.as_str().into(), value.into());
            }
        }
        let mut body = Vec::new();
        response
            .into_body()
            .into_reader()
            .take(MAX_RESPONSE_BYTES as u64 + 1)
            .read_to_end(&mut body)?;
        if body.len() > MAX_RESPONSE_BYTES {
            return Err(EgressError::Limit);
        }
        Ok(Response { status, headers, body })
    }
}
