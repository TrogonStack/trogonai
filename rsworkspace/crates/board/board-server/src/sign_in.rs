//! Browser sign-in: an OIDC authorization code flow with PKCE in which Board is the confidential client and
//! the browser only ever holds an opaque, HttpOnly session cookie (ADR 0018).

mod config;
mod constants;
mod cookies;
mod provider;
mod return_to;
mod routes;
mod secrets;
mod store;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use a2a_auth_callout::{
    AudienceAccount,
    credentials::oidc::{JwksOidcVerifier, OidcIssuerUrl},
};
use anyhow::Context as _;

pub use config::{
    ClientAuthentication, ClientId, ClientSecret, PublicUrl, SessionLifetime, SignInConfig, SignInConfigError,
};
pub(crate) use cookies::has_session;
pub use cookies::{session_id, session_tag_matches};
pub use provider::{ExchangeError, ProviderError, ProviderMetadata};
pub use return_to::ReturnTo;
pub use routes::{BrowserSignIn, SignInSetup};
pub use secrets::SessionId;
pub use store::{BrowserSessions, SessionIdentity, StoreError};

impl BrowserSignIn {
    /// Reads the client secret, discovers the IdP and opens the session buckets.
    pub async fn discover(
        js: &async_nats::jetstream::Context,
        config: SignInConfig,
        issuer: &str,
        tenant: &str,
    ) -> anyhow::Result<Arc<Self>> {
        let contents = tokio::fs::read_to_string(&config.client_secret_file)
            .await
            .with_context(|| format!("reading the file named by {}", constants::CLIENT_SECRET_FILE))?;
        let client_secret = ClientSecret::parse(&contents)?;
        let issuer = OidcIssuerUrl::parse(issuer)?;
        let http = provider::http_client()?;
        let provider = ProviderMetadata::discover(&http, &issuer, config.token_auth_method).await?;
        let id_tokens = JwksOidcVerifier::discover(issuer.clone(), vec![config.client_id.as_str().to_owned()]).await?;
        let sign_in = Self::open(
            js,
            SignInSetup {
                public_url: config.public_url,
                client_id: config.client_id,
                client_secret,
                session_lifetime: config.session_lifetime,
                issuer,
                provider,
                id_tokens: Arc::new(id_tokens),
                tenant: AudienceAccount::try_new(tenant)?,
                http,
            },
        )
        .await?;
        Ok(Arc::new(sign_in))
    }
}
