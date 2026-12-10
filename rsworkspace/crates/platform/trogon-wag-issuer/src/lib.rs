//! Signs Workload Authorization Grants (draft-carleton-workload-authz-grant)
//! for this platform's agents, with a key custody holds, and builds the
//! issuer's discovery document and key set (ADR#0106 Decision 3), served
//! over HTTP by [`router`].
//!
//! An agent names a resource an administrator let it reach; the grant's
//! audience is the authorization server pinned for that resource, never one
//! the agent chooses. Grants live [`constants::GRANT_LIFETIME`] and are
//! minted fresh for every exchange. A new key version is published
//! [`constants::PUBLISH_LEAD`] before it signs.

#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

pub mod constants;

mod agent_subject;
pub use agent_subject::{AgentSubject, AgentSubjectError};
mod issuer_url;
pub use issuer_url::{IssuerUrl, IssuerUrlError};
mod grant_target;
pub use grant_target::{GrantPolicy, GrantTarget, StaticGrantPolicy};
mod jwk;
mod key_selection;
pub use jwk::JwkError;
mod issuer;
pub use issuer::{DiscoveryDocument, Grant, GrantRequest, IssueError, IssuerDocuments, KeySet, WagIssuer};
mod routes;
pub use routes::router;
