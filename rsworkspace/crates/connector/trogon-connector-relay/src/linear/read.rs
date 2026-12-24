use serde::Deserialize;

use super::{LINEAR_IDENTITY_QUERY, LinearProviderTransport};
use crate::acquisition::{CredentialMaterial, VerifiedCredential};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinearIdentity {
    viewer_id: String,
    organization_id: String,
}

impl LinearIdentity {
    pub fn viewer_id(&self) -> &str {
        &self.viewer_id
    }

    pub fn organization_id(&self) -> &str {
        &self.organization_id
    }
}

#[derive(Debug, Deserialize)]
struct GraphQlResponse {
    data: Option<GraphQlData>,
    errors: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct GraphQlData {
    viewer: Option<GraphQlViewer>,
}

#[derive(Debug, Deserialize)]
struct GraphQlViewer {
    id: Option<String>,
    organization: Option<GraphQlOrganization>,
}

#[derive(Debug, Deserialize)]
struct GraphQlOrganization {
    id: Option<String>,
}

pub struct LinearReadClient<T> {
    transport: T,
}

impl<T> LinearReadClient<T>
where
    T: LinearProviderTransport,
{
    pub const fn new(transport: T) -> Self {
        Self { transport }
    }

    pub const fn transport(&self) -> &T {
        &self.transport
    }

    /// Runs the reviewed read-only identity query with a credential that was
    /// acquired for this invocation.
    pub async fn read_identity(
        &self,
        credential: &VerifiedCredential,
    ) -> Result<LinearIdentity, LinearReadError<T::Error>> {
        let bearer = credential
            .material()
            .as_bearer()
            .filter(|_| matches!(credential.material(), CredentialMaterial::AccessCredential(_)))
            .ok_or(LinearReadError::UnsupportedCredential)?;
        let response = self
            .transport
            .post_graphql(bearer, LINEAR_IDENTITY_QUERY)
            .await
            .map_err(LinearReadError::Transport)?;
        if response.status() != 200 {
            return Err(LinearReadError::ProviderStatus(response.status()));
        }
        if response.body().len() > MAX_IDENTITY_RESPONSE_BYTES {
            return Err(LinearReadError::ResponseTooLarge);
        }
        let parsed: GraphQlResponse =
            serde_json::from_slice(response.body()).map_err(|_| LinearReadError::InvalidJson)?;
        if parsed.errors.is_some() {
            return Err(LinearReadError::GraphQlErrors);
        }
        let viewer = parsed
            .data
            .and_then(|data| data.viewer)
            .ok_or(LinearReadError::MissingIdentity)?;
        let viewer_id = viewer.id.ok_or(LinearReadError::MissingIdentity)?;
        let organization_id = viewer
            .organization
            .and_then(|organization| organization.id)
            .ok_or(LinearReadError::MissingIdentity)?;
        if viewer_id.is_empty() || organization_id.is_empty() {
            return Err(LinearReadError::MissingIdentity);
        }
        Ok(LinearIdentity {
            viewer_id,
            organization_id,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LinearReadError<E>
where
    E: std::error::Error + 'static,
{
    #[error("provider transport failed")]
    Transport(#[source] E),
    #[error("credential is not a bearer access credential")]
    UnsupportedCredential,
    #[error("provider returned HTTP {0}")]
    ProviderStatus(u16),
    #[error("provider response exceeded the identity bound")]
    ResponseTooLarge,
    #[error("provider response is not valid JSON")]
    InvalidJson,
    #[error("provider returned GraphQL errors")]
    GraphQlErrors,
    #[error("provider response is missing the declared identity fields")]
    MissingIdentity,
}

mod constants;
use constants::MAX_IDENTITY_RESPONSE_BYTES;
