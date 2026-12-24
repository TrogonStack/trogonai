//! Query endpoints on the decider host.
//!
//! Commands use one fixed `Decide` endpoint because their command set is
//! open. A query is a normal protobuf method with its own request and response
//! types, so it gets its own `{prefix}.{kind}.{id}.{service}.{method}` subject.
//! The transport stays the same: the principal comes from the delivered
//! subject, and every answer is either the method's response or one
//! `google.rpc.Status` under `Nats-Service-Error-Code`.

mod endpoint;
mod handler;
mod reply;
mod request;

pub use endpoint::{QueryEndpoint, QueryEndpointError, QuerySubjectError};
pub use handler::{QueryDispatcher, QueryHandler};
pub use reply::QueryReply;
pub use request::{QueryRequest, QueryRequestError};
