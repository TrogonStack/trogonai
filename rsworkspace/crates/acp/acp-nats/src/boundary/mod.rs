//! Adapters between the SDK's ACP connections and the bridge-owned
//! [`AgentHandler`](crate::AgentHandler) / [`ClientHandler`](crate::ClientHandler)
//! traits (ADR#0020).

/// Implements a bridge trait for a connection adapter (a `cx` field) as a
/// zero-cost passthrough to the connection (ADR#0020): each request is sent
/// and awaited, each notification sent, and an extension call carries its
/// `_`-prefixed method.
macro_rules! passthrough {
    (
        $handler:ident for $adapter:ty;
        requests { $($request:ident($req:ty) -> $res:ty;)* }
        notifications { $($notify:ident($note:ty);)* }
        $($extra:tt)*
    ) => {
        #[async_trait::async_trait]
        impl $handler for $adapter {
            $(async fn $request(&self, args: $req) -> Result<$res> {
                self.cx.send_request(args).block_task().await
            })*

            $(async fn $notify(&self, args: $note) -> Result<()> {
                self.cx.send_notification(args)
            })*

            async fn ext_method(&self, args: ExtRequest) -> Result<ExtResponse> {
                let wire_method = ext_protocol_method(&args.method);
                let request = UntypedMessage::new(&wire_method, args.params)?;
                let value = self.cx.send_request(request).block_task().await?;
                let raw_value = serde_json::value::to_raw_value(&value).map_err(Error::into_internal_error)?;
                Ok(ExtResponse::new(raw_value.into()))
            }

            async fn ext_notification(&self, args: ExtNotification) -> Result<()> {
                let wire_method = ext_protocol_method(&args.method);
                self.cx.send_notification(UntypedMessage::new(&wire_method, args.params)?)
            }

            $($extra)*
        }
    };
}

mod abort_on_drop;
mod connect_agent_boundary;
mod connect_client_boundary;
mod connection_agent;
mod connection_client;
mod eof_signal_reader;

pub use abort_on_drop::AbortOnDrop;
pub use connect_agent_boundary::{connect_agent_boundary, connect_agent_boundary_with};
pub use connect_client_boundary::connect_client_boundary_with;
pub use connection_agent::ConnectionAgent;
pub use connection_client::ConnectionClient;

use agent_client_protocol::v1::{ConnectionTo, Responder};
use agent_client_protocol::{Error, ErrorCode, JsonRpcMessage, JsonRpcRequest, Result, Role, UntypedMessage};
use std::future::Future;

/// How a boundary connection ended.
#[derive(Debug, PartialEq, Eq)]
pub enum BoundaryExit<T> {
    /// The caller's main function returned.
    Main(T),
    /// The peer closed the transport byte stream.
    TransportClosed,
}

/// A request as a boundary sees it: one the SDK's method table `R` knows, or
/// an unknown method kept so the boundary can answer `method_not_found`
/// instead of failing the connection.
#[derive(Debug, Clone)]
enum BoundaryRequest<R> {
    Routed(Box<R>),
    Unsupported(UntypedMessage),
}

impl<R> BoundaryRequest<R> {
    fn routed(self) -> Option<R> {
        match self {
            Self::Routed(request) => Some(*request),
            Self::Unsupported(_) => None,
        }
    }
}

impl<R: JsonRpcMessage> JsonRpcMessage for BoundaryRequest<R> {
    fn matches_method(_method: &str) -> bool {
        true
    }

    fn method(&self) -> &str {
        match self {
            Self::Routed(request) => request.method(),
            Self::Unsupported(request) => request.method(),
        }
    }

    fn to_untyped_message(&self) -> Result<UntypedMessage> {
        match self {
            Self::Routed(request) => request.to_untyped_message(),
            Self::Unsupported(request) => request.to_untyped_message(),
        }
    }

    fn parse_message(method: &str, params: &serde_json::Value) -> Result<Self> {
        match R::parse_message(method, params) {
            Ok(request) => Ok(Self::Routed(Box::new(request))),
            Err(error) if error.code == ErrorCode::METHOD_NOT_FOUND => {
                UntypedMessage::parse_message(method, params).map(Self::Unsupported)
            }
            Err(error) => Err(error),
        }
    }
}

impl<R: JsonRpcMessage> JsonRpcRequest for BoundaryRequest<R> {
    type Response = serde_json::Value;
}

/// Spawns `work` onto the connection's task actor and responds with the
/// serialized result when it settles, honoring `$/cancel_request`.
///
/// Handler callbacks run inline on the SDK dispatch loop, so awaiting bridge
/// work there would block every subsequent message on the connection,
/// including the cancellation notification itself (and, on the client side,
/// the agent's own `session/update` stream for the prompt waiting on this
/// answer). If the peer cancels first, `work` is dropped and the response is
/// the SDK's standard `Error::request_cancelled`.
///
/// The responder is typed `serde_json::Value` because the SDK request enums'
/// response type is `serde_json::Value`; typed responses serialize to the same
/// JSON the SDK's per-type `into_json` produces.
fn respond_in_task<P: Role, T: serde::Serialize + Send + 'static>(
    cx: &ConnectionTo<P>,
    responder: Responder<serde_json::Value>,
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<()> {
    cx.spawn(async move {
        let cancellation = responder.cancellation();
        let work = async move {
            let response = work.await?;
            serde_json::to_value(response).map_err(Error::into_internal_error)
        };
        responder.respond_with_result(cancellation.run_until_cancelled(work).await)
    })
}

fn log_notification_error(method: &'static str, result: Result<()>) {
    if let Err(error) = result {
        tracing::warn!(error = %error, method, "notification handler failed");
    }
}
