#![doc = include_str!("../README.md")]
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod agent_permissions;
mod client_gate;
mod connection;
pub mod constants;

pub use agent_permissions::{AgentPermissions, AgentPermissionsError};
pub use client_gate::{AdmitAll, ClientGate};
pub use connection::{AgentSideNatsConnection, CommandsMessagesError, ConnectionError};
