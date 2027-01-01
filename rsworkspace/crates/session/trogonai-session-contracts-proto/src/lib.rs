//! Session, session plan and agent contracts, with the descriptor sets that describe them.
//!
//! `mise run proto:generate-session` generates this crate from the files
//! `.config/buf/buf.session.gen.yaml` lists. It holds its own copy of every type those
//! files import, without unknown-field support, so its types differ from the ones the
//! other generated crates own.

mod constants;
#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "Buffa emits message and view modules that reference each other"
    )
)]
mod r#gen;

pub use constants::{FILE_DESCRIPTOR_SET_JSON, PLAN_DESCRIPTOR_SET_JSON};
pub use r#gen::{trogon, trogonai};
