#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

/// Declares a bridge handler trait: its own items, then the methods that
/// answer `method_not_found` unless an implementation overrides them.
macro_rules! handler_trait {
    (
        $(#[$meta:meta])*
        $name:ident { $($item:tt)* }
        unsupported { $($method:ident($req:ty) -> $res:ty;)* }
    ) => {
        $(#[$meta])*
        #[async_trait::async_trait]
        pub trait $name {
            $($item)*

            $(async fn $method(&self, _args: $req) -> Result<$res> {
                Err(Error::method_not_found())
            })*
        }
    };
}

pub mod acp_prefix;
pub mod agent;
pub mod agent_handler;
pub mod boundary;
pub mod client;
pub mod client_handler;
pub mod client_identity;
pub mod client_proxy;
pub mod config;
pub mod constants;
pub mod error;
pub mod ext_method_name;
pub(crate) mod in_flight_slot_guard;
pub mod jetstream;
pub(crate) mod metrics;
pub mod nats;
pub mod req_id;
pub mod session_id;
pub(crate) mod update_feed_handle;
pub mod wire;

pub use acp_prefix::{AcpPrefix, AcpPrefixError};
pub use agent::Bridge;
pub use agent_handler::AgentHandler;
pub use client_handler::ClientHandler;
pub use client_identity::requesting_client;
pub use client_proxy::NatsClientProxy;
pub use config::{Config, DEFAULT_ACP_PREFIX, ENV_ACP_PREFIX, apply_timeout_overrides, nats_connect_timeout};
pub use constants::ACP_CLIENT_HEADER;
pub use error::AGENT_UNAVAILABLE;
pub use ext_method_name::ExtMethodName;
pub use nats::responses::ResponseSubject;
pub use nats::{FlushClient, PublishClient, RequestClient, SubscribeClient};
pub use req_id::ReqId;
pub use session_id::AcpSessionId;
pub use trogon_nats::jetstream::NatsJetStreamClient;
pub use trogon_nats::jetstream::{JetStreamGetStream, JetStreamPublisher};
pub use trogon_nats::{NatsAuth, NatsConfig};

#[cfg(test)]
mod tests;
