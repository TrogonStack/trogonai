//! Project membership service (ADR#0066, ADR#0117): the NATS command endpoint
//! over the membership decider, and the projector that maintains the
//! `PROJECT_MEMBERSHIPS` bucket the Agent Vault service reads administrators
//! from.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

pub mod authorization;
pub mod client;
pub mod constants;
pub mod error;
pub mod host;
pub mod project_creation;
pub mod projector;
pub mod serve;
pub mod service;
pub mod subjects;
pub mod topology;
