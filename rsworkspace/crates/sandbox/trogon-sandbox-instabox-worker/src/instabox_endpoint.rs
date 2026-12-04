use url::Url;

use crate::InstaboxEndpointError;

/// The base URL of the InstaBox API.
///
/// Remote endpoints must use HTTPS; plain HTTP is accepted only for a loopback host. The URL carries no
/// credentials, query, or fragment.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct InstaboxEndpoint(Url);

impl InstaboxEndpoint {
    pub fn new(url: Url) -> Result<Self, InstaboxEndpointError> {
        let secure = url.scheme() == "https"
            || (url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")));
        if !secure {
            return Err(InstaboxEndpointError::InsecureScheme);
        }
        let plain =
            url.username().is_empty() && url.password().is_none() && url.query().is_none() && url.fragment().is_none();
        if !plain {
            return Err(InstaboxEndpointError::NotPlain);
        }
        Ok(Self(url))
    }

    pub fn parse(value: &str) -> Result<Self, InstaboxEndpointError> {
        Self::new(Url::parse(value)?)
    }

    pub(crate) fn url(&self) -> &Url {
        &self.0
    }
}
