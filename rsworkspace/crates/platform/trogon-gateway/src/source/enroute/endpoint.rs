use std::fmt;

use url::Url;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnrouteEndpointError {
    #[error("endpoint_url is not a valid URL: {0}")]
    Invalid(String),
    #[error("endpoint_url must use http or https")]
    UnsupportedScheme,
    #[error("endpoint_url must name a host")]
    MissingHost,
    #[error("endpoint_url must not carry credentials")]
    Credentials,
}

/// The URL Enroute is configured to call, reduced to the two parts its signature covers.
///
/// Enroute signs `@authority` and `@path` of `hooks.endpoint_url`, and a proxy may rewrite the
/// `Host` or the path before a request arrives here, so the gateway checks against what is
/// configured rather than what is delivered. The authority includes a port only when the URL does.
#[derive(Clone, PartialEq, Eq)]
pub struct EnrouteEndpoint {
    authority: String,
    path: String,
}

impl EnrouteEndpoint {
    pub fn new(value: impl AsRef<str>) -> Result<Self, EnrouteEndpointError> {
        let url =
            Url::parse(value.as_ref().trim()).map_err(|error| EnrouteEndpointError::Invalid(error.to_string()))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(EnrouteEndpointError::UnsupportedScheme);
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(EnrouteEndpointError::Credentials);
        }
        let Some(host) = url.host_str() else {
            return Err(EnrouteEndpointError::MissingHost);
        };
        let authority = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        Ok(Self {
            authority,
            path: url.path().to_owned(),
        })
    }

    pub fn authority(&self) -> &str {
        &self.authority
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

impl fmt::Debug for EnrouteEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EnrouteEndpoint({}{})", self.authority, self.path)
    }
}

#[cfg(test)]
mod tests;
