//! `RegisterProviderConnection` declares `NoStream`; activation and revocation
//! declare `StreamUnchanged`. Dispatch supplies the observed stream revision to
//! the decider runtime's expected-revision guard, not to the pure command.

mod activate_provider_connection;
pub mod domain;
mod register_provider_connection;
mod revoke_provider_connection;
mod state;
mod validation;
mod wire;

pub use activate_provider_connection::{ActivateProviderConnection, ActivateProviderConnectionError};
pub use register_provider_connection::{RegisterProviderConnection, RegisterProviderConnectionError};
pub use revoke_provider_connection::{RevokeProviderConnection, RevokeProviderConnectionError};
pub use state::{EvolveError, ProviderConnectionOutcome, ProviderConnectionState, evolve};
pub use validation::ProviderConnectionValidationError;
pub(crate) use validation::validate_state;
