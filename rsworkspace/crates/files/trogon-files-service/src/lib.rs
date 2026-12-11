//! The Files service (ADR#0108): the command and query host, the import
//! worker and the sweeper, over NATS JetStream.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

pub mod client;
pub mod constants;
pub mod fetcher;
pub mod host;
pub mod last_delivery;
pub mod lifecycle;
pub mod reader;
pub mod redelivery;
pub mod refusal;
pub mod reply;
pub mod serve;
pub mod strict_store;
pub mod subjects;
pub mod sweeper;
pub mod topology;
pub mod wire;
pub mod worker;
