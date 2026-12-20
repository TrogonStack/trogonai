//! Browser sign-in with a Board-owned OIDC flow or an ingress-managed session.
//! Neither mode gives browser scripts a bearer token (ADR 0018).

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
pub(crate) use constants::SESSION_TAG_HEADER;
pub(crate) use cookies::has_session;
pub use cookies::{session_id, session_tag_matches};
pub use provider::{ExchangeError, ProviderError, ProviderMetadata};
pub use return_to::ReturnTo;
pub use routes::{BrowserRoutes, BrowserSignIn, SignInReadiness, SignInSetup};
pub use secrets::SessionId;
pub use startup::{Backoff, PreparedSignIn, SetupError, until_ready};
pub use store::{BrowserSessions, SessionIdentity, StoreError};
