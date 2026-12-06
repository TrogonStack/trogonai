use url::Url;

use crate::Agent37EndpointError;

/// The base URL of the Agent37 API.
///
/// Remote endpoints must use HTTPS; plain HTTP is accepted only for a loopback host. The URL carries no
/// credentials, query, or fragment, and its own path is ignored.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Agent37Endpoint(Url);

impl Agent37Endpoint {
    pub fn new(url: Url) -> Result<Self, Agent37EndpointError> {
        let secure = url.scheme() == "https"
            || (url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")));
        if !secure {
            return Err(Agent37EndpointError::InsecureScheme);
        }
        let plain =
            url.username().is_empty() && url.password().is_none() && url.query().is_none() && url.fragment().is_none();
        if !plain {
            return Err(Agent37EndpointError::NotPlain);
        }
        Ok(Self(url))
    }

    pub fn parse(value: &str) -> Result<Self, Agent37EndpointError> {
        Self::new(Url::parse(value)?)
    }

    pub(crate) fn url(&self) -> &Url {
        &self.0
    }
}
