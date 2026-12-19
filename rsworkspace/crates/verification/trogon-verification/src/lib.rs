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
pub mod lifecycle;
