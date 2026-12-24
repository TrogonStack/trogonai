use std::collections::BTreeSet;

pub mod jetstream;
mod journal;
pub mod proof;
pub use journal::{AppendError, Journal, Stored, valid_token};
pub use wire::Work;

pub mod wire;

#[derive(Clone, Debug)]
pub struct Context<'a> {
    pub actor: &'a str,
    pub role: &'a str,
    pub now: u64,
    pub key: &'a str,
    pub kind: &'a str,
    pub policy: &'a str,
    pub withdrawn: &'a BTreeSet<String>,
    pub command_id: &'a str,
}
mod authority;
pub mod delivery;
pub mod lifecycle;
mod project;
mod service;
pub use authority::{Principal, owner};
pub use project::Project;
pub use service::{Repository, Service, now};
pub mod report;

pub mod edge;
#[cfg(feature = "scheduler-target")]
pub mod target;

#[cfg(feature = "scheduler-target")]
pub mod review;
#[cfg(feature = "scheduler-target")]
pub mod target_worker;
#[cfg(feature = "scheduler-target")]
pub mod workflow;
