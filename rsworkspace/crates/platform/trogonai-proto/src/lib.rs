#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "buffa-codegen emits each message's view module beside the message it views, so the generated tree is cyclic by construction and is not edited here"
    )
)]
#[cfg(feature = "domain-codegen")]
mod r#gen;

#[cfg(feature = "domain-codegen")]
pub mod domain_codegen;

pub mod constants;

#[cfg(feature = "session-contracts")]
#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "Buffa emits message and view modules that reference each other"
    )
)]
mod session_gen;

#[cfg(feature = "session-contracts")]
pub mod session_contracts;

#[cfg(feature = "chrono")]
pub use trogonai_base_proto::convert;

#[cfg(feature = "schedules")]
pub mod scheduler;

#[cfg(feature = "decider")]
pub use trogonai_base_proto::trogonai::decider;

#[cfg(feature = "schedules")]
pub use trogonai_base_proto::trogon::content;

#[cfg(any(feature = "schedules", feature = "decider"))]
pub mod google;

#[cfg(feature = "schedules")]
pub use trogonai_scheduler_proto::{EventDecodeError, decode_event_to_json};
