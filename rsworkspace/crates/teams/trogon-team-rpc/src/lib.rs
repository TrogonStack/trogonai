//! Team membership RPC on a shared account (ADRs 0016 and 0082).
//!
//! Broker grants must restrict each connection to the caller's own
//! `{tenant}.teams.v1.{kind}.{id}.TeamService.{method}` subjects and
//! `_INBOX.{tenant}.{kind}.{id}.{connection}.*` subscriptions.
//! Bind each instance to one tenant. Only the delivered subject identifies
//! the caller, and replies cannot be redirected to another principal.

mod acp_turn;
mod admission;
mod connection;
mod connector;
mod constants;
mod fault;
mod server;

pub use acp_turn::AcpTurn;
pub use connection::{authenticated_client, authenticated_worker};
pub use connector::run_attached;
pub use server::{TeamRpcServeError, serve_team_rpc};
