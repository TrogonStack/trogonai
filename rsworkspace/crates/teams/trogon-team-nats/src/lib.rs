//! Tenant-bound JetStream storage for Team membership histories.

mod agent_directory;
mod authority;
mod config;
mod constants;
mod error;
mod hierarchy;
mod policy;
mod profile;
mod store;
mod subjects;

pub use agent_directory::ProjectAgentDirectory;
pub use config::TeamStoreConfig;
pub use error::TeamStoreError;
pub use hierarchy::LiveTeamHierarchy;
pub use policy::{ProjectTeamPolicy, TeamHierarchy};
pub use store::TeamJetStreamStore;
pub use subjects::TeamSubjectError;
