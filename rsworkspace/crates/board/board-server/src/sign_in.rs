//! Browser sign-in: an OIDC authorization code flow with PKCE in which Board is the confidential client and
//! the browser only ever holds an opaque, HttpOnly session cookie (ADR 0018).

mod config;
mod constants;
mod cookies;
mod provider;
mod return_to;
mod routes;
mod secrets;
mod startup;
mod store;

#[cfg(test)]
mod tests;

pub use config::{
    BrowserAccess, ClientAuthentication, ClientId, ClientSecret, PublicUrl, SessionLifetime, SignInConfig,
    SignInConfigError, TokenEntry,
};
pub(crate) use cookies::has_session;
pub use cookies::{session_id, session_tag_matches};
pub use provider::{ExchangeError, ProviderError, ProviderMetadata};
pub use return_to::ReturnTo;
pub use routes::{BrowserRoutes, BrowserSignIn, SignInReadiness, SignInSetup, mount_public_authentication};
pub use secrets::SessionId;
pub use startup::{Backoff, PreparedSignIn, SetupError, until_ready};
pub use store::{BrowserSessions, SessionIdentity, StoreError};
