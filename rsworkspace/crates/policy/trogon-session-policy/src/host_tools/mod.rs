//! Host-owned admission for tools that act outside an agent's sandbox.
//!
//! Grants bound what an adapter can do. Model reviews can narrow those grants.
//! The adapter retains native handles and checks them again at the effect boundary.
//! This module creates no transport, credential store, telemetry sink, or native executor.

mod broker;
mod ports;
mod reports;
mod selection;
mod types;

pub use broker::HostToolBroker;
pub use ports::*;
pub use reports::*;
pub use selection::ReviewSelection;
pub use types::*;
