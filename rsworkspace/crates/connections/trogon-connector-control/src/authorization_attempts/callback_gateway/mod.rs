//! Native Connector OAuth callback ingress.
//!
//! This module is the production composition boundary between the gateway and
//! [`CallbackService`](super::callback::CallbackService). It does not implement
//! the gateway's HTTP router or its platform session store; the gateway must
//! pass a [`VerifiedGatewaySession`] and the raw `Cookie` header, and must map
//! [`CallbackIngressReply::Neutral`] to one fixed response.
//!
//! Production composition requirements:
//! - clone the secrets service's `OAuthStateKeyRingAdapter` into
//!   [`SharedStateAuthority`] so consent signing and callback verification
//!   share rotation/revocation, then bind the verifier to the authenticated
//!   tenant with [`SingleTenantStateAuthority`] or [`TenantStateAuthorities`];
//! - register the attempt-to-project mapping in [`KvAttemptProjectDirectory`]
//!   before returning the consent redirect;
//! - connect the exchange caller with [`connect_exchange_client`] so its replies
//!   use `_INBOX.{tenant}.service.{caller}`, and back [`XkeyRegistration`] with
//!   the secrets service's registered connections-service xkey;
//! - map `Claimed` to a server-computed `303` from the verified connection and
//!   outcome, never from a request parameter, with `Cache-Control: no-store`
//!   and `Referrer-Policy: no-referrer`.

mod binding;
mod constants;
mod directory;
mod exchange;
mod ingress;
mod state;

pub use binding::{
    BROWSER_COOKIE_MAX_AGE_SECONDS, BROWSER_COOKIE_NAME, BindingKeyError, BrowserBindingKey, BrowserCookie,
    HmacCallbackBindings, InitiatorBindingKeys,
};
pub(crate) use directory::validate_tenant;
pub use directory::{
    AttemptDirectoryError, AttemptProjectDirectory, KvAttemptProjectDirectory, StaticAttemptProjectDirectory,
};
pub use exchange::{
    ConnectionsServiceXkey, DEFAULT_EXCHANGE_TIMEOUT, ExchangeClientError, ExchangeConnectError, ExchangeRoute,
    ExchangeRouteError, ExchangeXkeyError, GuardedAuthorizationCodeExchanger, GuardedExchangeError,
    NatsAuthorizationCodeExchanger, SecretsServiceXkey, StaticXkeyRegistration, XkeyCallbackSealer, XkeyRegistration,
    connect_exchange_client,
};
pub use ingress::{
    CallbackIngress, CallbackIngressError, CallbackIngressReply, CallbackQuery, CallbackQueryError,
    CallbackServicePool, CallbackServicePoolError, GatewayCallbackRequest, GatewaySessionError,
    StagedCallbackContinuation, VerifiedGatewaySession, browser_cookie_max_age,
};
pub use state::{
    CallbackStateAuthority, Ed25519StateSigner, RotatingStateVerifier, SharedStateAuthority,
    SingleTenantStateAuthority, StateCodecError, StateKeyError, StateKeyring, StateSigningKey, StateVerifyingKey,
    TenantStateAuthorities, TenantStateAuthorityError,
};
