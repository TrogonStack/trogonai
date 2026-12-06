//! A generation's authoritative account: how it is looked up and written down.

#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the lookup drives a provider whose answers are the lookup's own outcome type, so the two name each other by design"
    )
)]

pub mod lookup;
pub mod provider;
pub mod record_codec;
