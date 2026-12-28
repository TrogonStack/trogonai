//! Team membership commands and queries over one tenant's event store.

mod access;
mod constants;
mod error;
mod replay;
mod service;

pub use access::{AgentDirectory, ScopedTeamStore, TeamCaller, TeamOperation, TeamPolicy};
pub use error::TeamServiceError;
pub use replay::replay_team;
pub use service::TeamService;
