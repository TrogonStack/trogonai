//! Typed client for a Files fetch through the connector relay.
//!
//! The Files worker resolves the current connection, grant and binding, then
//! builds one [`RelayFetch`] per provider request. The client signs the exact
//! request with the replica's confirmation key and sends it to the relay
//! origin. It never sees a provider credential.
//!
//! # How Files fetchers call it
//!
//! 1. Resolve the import's current `ConnectionRef`, the FILE_IMPORT grant and
//!    the grant's `ProxyBinding` from connector control.
//! 2. Build a [`RelayFetch`]. For a GET, use [`RelayFetch::get`], passing the
//!    grant, binding id, a fresh invocation id, the provider path and query,
//!    and the proof's `created`/`expires` seconds.
//! 3. Call [`RelayFetchClient::fetch`]. The client adds the signed
//!    `Trogon-Connection-Context`, `Content-Digest`, `Signature-Input` and
//!    `Signature` headers and sends the request to
//!    `{relay_origin}/v1/connection-proxy{path_and_query}`.
//! 4. Map the response onto the Files fetch outcome. A relay failure has a
//!    `Trogon-Connection-Response: proxy` header and an empty body; a
//!    provider response has `Trogon-Connection-Response: upstream`.
//!
//! For a FILE_IMPORT fetch, set `file_import_id` and, on a credentialed
//! hop, `provider_account`.
//!
//! # Redirects to signed storage URLs
//!
//! GitHub can redirect a release asset download to a signed storage URL.
//! Resolve the separate `Authentication.none` connection in the same custody
//! project and connector release. Match the URL to an approved storage host
//! and path. Use the URL's path and query to sign a fresh GET to the relay
//! under the storage binding's FILE_IMPORT grant. Keep the import ID, use a
//! new invocation ID and omit the provider account. Never forward the first
//! request's headers. The relay adds no provider credential to the storage GET.

mod constants;
mod signing;
mod transport;

pub use signing::{RelayConfirmationKey, RelayRequestError, SignedRelayRequest};
pub use transport::{HttpsRelayTransport, RelayFetchResponse, RelayTransport, RelayTransportError};

use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionGrantRef, InvocationId, ProviderAccountRef, ProxyBindingId,
};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::FileImportId;

/// One provider request to send through the relay under a workload grant.
#[derive(Clone, Debug, PartialEq)]
pub struct RelayFetch {
    pub grant_ref: ConnectionGrantRef,
    pub binding_id: ProxyBindingId,
    pub invocation_id: InvocationId,
    pub method: String,
    pub path_and_query: String,
    pub content_type: String,
    /// Extra signed header names may contain only lowercase ASCII letters, digits and hyphens.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub created_at: i64,
    pub expires_at: i64,
    pub file_import_id: Option<FileImportId>,
    pub provider_account: Option<ProviderAccountRef>,
}

impl RelayFetch {
    /// A bodiless GET, the shape of every FILE_IMPORT provider request.
    #[must_use]
    pub fn get(
        grant_ref: ConnectionGrantRef,
        binding_id: ProxyBindingId,
        invocation_id: InvocationId,
        path_and_query: impl Into<String>,
        created_at: i64,
        expires_at: i64,
    ) -> Self {
        Self {
            grant_ref,
            binding_id,
            invocation_id,
            method: "GET".to_owned(),
            path_and_query: path_and_query.into(),
            content_type: constants::DEFAULT_CONTENT_TYPE.to_owned(),
            headers: vec![("accept".to_owned(), "*/*".to_owned())],
            body: Vec::new(),
            created_at,
            expires_at,
            file_import_id: None,
            provider_account: None,
        }
    }

    #[must_use]
    pub fn with_file_import_id(mut self, file_import_id: FileImportId) -> Self {
        self.file_import_id = Some(file_import_id);
        self
    }

    #[must_use]
    pub fn with_provider_account(mut self, provider_account: ProviderAccountRef) -> Self {
        self.provider_account = Some(provider_account);
        self
    }
}

/// Signs and sends Files fetches through one relay origin.
#[derive(Clone, Debug)]
pub struct RelayFetchClient<T> {
    relay_origin: String,
    confirmation_key: RelayConfirmationKey,
    transport: T,
}

impl<T> RelayFetchClient<T>
where
    T: RelayTransport,
{
    pub fn new(
        relay_origin: impl Into<String>,
        confirmation_key: RelayConfirmationKey,
        transport: T,
    ) -> Result<Self, RelayRequestError> {
        let relay_origin = relay_origin.into();
        signing::validate_relay_origin(&relay_origin)?;
        Ok(Self {
            relay_origin,
            confirmation_key,
            transport,
        })
    }

    /// Builds the signed request without sending it.
    pub fn sign(&self, fetch: &RelayFetch) -> Result<SignedRelayRequest, RelayRequestError> {
        signing::sign_fetch(&self.relay_origin, &self.confirmation_key, fetch)
    }

    /// Signs and sends one fetch.
    pub async fn fetch(&self, fetch: RelayFetch) -> Result<RelayFetchResponse, RelayClientError<T::Error>> {
        let signed = self.sign(&fetch)?;
        self.transport.send(signed).await.map_err(RelayClientError::Transport)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RelayClientError<E>
where
    E: std::error::Error + 'static,
{
    #[error(transparent)]
    Request(#[from] RelayRequestError),
    #[error("the relay transport failed")]
    Transport(#[source] E),
}
