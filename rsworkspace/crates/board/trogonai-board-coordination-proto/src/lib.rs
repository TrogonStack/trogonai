#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Protobuf types for how board work is assigned, watched and scheduled, with their event and snapshot codecs.

pub mod forms;
pub mod gateway_ingress;
#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "buffa-codegen emits each message's view module beside the message it views, so the generated tree is cyclic by construction and is not edited here"
    )
)]
mod r#gen;
pub mod handles;
pub mod inbox;
pub mod pull_watchers;
pub mod reactors;
pub mod requests;
pub mod reservations;
pub mod schedules;
pub mod subscriptions;
pub mod tasks;
pub mod tenants;
pub mod views;
pub mod watchers;
