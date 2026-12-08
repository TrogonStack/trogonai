//! Dead letters of push watcher deliveries, one stream subject per watcher.
//!
//! A delivery that exhausts its retries is dead-lettered by a command that is
//! idempotent by delivery id, so a retried step never records it twice.

use thiserror::Error;

mod command;
mod legacy;
mod proto;
mod state;
#[cfg(test)]
mod tests;
mod values;

pub use command::DeadLetterDelivery;
pub use legacy::LegacyDeadLetter;
pub use state::DeadLetters;
pub use trogonai_proto::board::watchers::{DeadLetterEventCase, v1};
pub use values::DeadLetter;

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum DeadLetterEvolveError {
    #[error("dead letter event field {0} is invalid")]
    Invalid(&'static str),
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum DeadLetterDecideError {
    #[error("delivery is already dead-lettered")]
    AlreadyDeadLettered,
}
