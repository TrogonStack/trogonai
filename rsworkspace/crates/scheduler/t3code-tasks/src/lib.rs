//! Owns T3 Code's scheduled tasks: an event-sourced aggregate per owner and
//! task, the NATS command and query hosts over it, and the processor that keeps
//! `t3code-scheduler` holding each task's timer.
//!
//! The owner is always the principal named by the delivered subject (ADR#0082).
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

pub mod command_host;
pub mod commands;
pub mod constants;
pub mod projection;
pub mod query_host;
mod reply_subject;
pub mod store;
pub mod timers;
