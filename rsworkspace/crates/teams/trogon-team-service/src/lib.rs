//! Team membership commands and queries over one tenant's event store.

mod access;
mod constants;
mod error;
mod service;

pub use access::{AgentDirectory, ScopedTeamStore, TeamCaller, TeamOperation, TeamPolicy};
pub use error::TeamServiceError;
pub use service::TeamService;
