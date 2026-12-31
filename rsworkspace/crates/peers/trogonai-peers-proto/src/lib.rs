#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Peer application protobuf types with their event codec.

// Keep payload conversion errors typed at the peer contract boundary.
mod codec;
#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "buffa-codegen emits each message's view module beside the message it views, so the generated tree is cyclic by construction and is not edited here"
    )
)]
mod r#gen;

pub use r#gen::trogonai::peers::state::v1alpha1 as state_v1alpha1;
pub use r#gen::trogonai::peers::v1alpha1;

pub use codec::PeerEventPayloadError;
pub use v1alpha1::__buffa::oneof::peer_event::Event as PeerEventCase;

#[cfg(test)]
mod wire_contract_tests;
