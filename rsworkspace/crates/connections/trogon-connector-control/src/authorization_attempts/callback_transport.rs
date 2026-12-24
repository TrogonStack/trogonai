//! Protected gateway-to-connections OAuth callback handoff.
//!
//! The console gateway is absent in this checkout, so this module supplies the
//! two embeddable halves of the handoff described by ADR#0094 Decision 7:
//!
//! - [`TrustedCallbackEdge`] runs at the trusted edge. It seals the verified
//!   session, raw Cookie header and raw callback query to the connections
//!   service's registered receiver xkey and sends one bounded Core NATS
//!   request/reply.
//! - [`CallbackHandoffServer`] runs in the connections service. It admits only
//!   registered gateway callers, opens the sealed request with the registered
//!   caller xkey, binds the sealed session to the caller's exact tenant, and
//!   dispatches through
//!   [`CallbackIngress`](crate::authorization_attempts::callback_gateway::CallbackIngress).
//!   It seals the reply to the same
//!   registered caller xkey.
//!
//! Neither half logs or captures callback payloads, neither takes a principal
//! or tenant from a raw subject or header, and neither publishes callback
//! material to JetStream. The gateway's HTTP route and platform session store
//! remain outside this module.

mod constants;
mod edge;
mod keys;
mod receiver;
mod route;
mod wire;

#[cfg(test)]
mod tests;

pub use edge::{CallbackEdgeError, DEFAULT_CALLBACK_HANDOFF_TIMEOUT, TrustedCallbackEdge};
pub use keys::{
    CallbackCallerRegistry, CallbackKeyError, CallbackReceiverKeyPin, CallbackReceiverXkey, CallbackRegistrationError,
    GatewayCallbackXkey, GatewayCallbackXkeyPin, RegisteredCallbackCaller, StaticCallbackCallerRegistry,
};
pub use receiver::{CallbackHandoffHandler, CallbackHandoffServer, CallbackHandoffServerError};
pub use route::{
    CALLBACK_DELIVER_METHOD, CALLBACK_HANDOFF_SERVICE_NAME, CALLBACK_HANDOFF_SUBJECT_DOMAIN,
    CALLBACK_HANDOFF_SUBSCRIPTION, CallbackEdgeConnectError, CallbackHandoffRoute, CallbackHandoffRouteError,
    CallbackHandoffSubject, connect_callback_edge,
};
pub use wire::{
    MAX_DELIVER_CALLBACK_REQUEST_BYTES, MAX_DELIVER_CALLBACK_RESPONSE_BYTES, MAX_HANDOFF_COOKIE_HEADER_BYTES,
    MAX_HANDOFF_QUERY_BYTES, MAX_HANDOFF_REPLY_CIPHERTEXT_BYTES, MAX_HANDOFF_REPLY_PLAINTEXT_BYTES,
    MAX_HANDOFF_REQUEST_CIPHERTEXT_BYTES, MAX_HANDOFF_REQUEST_PLAINTEXT_BYTES,
};
