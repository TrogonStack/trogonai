#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Board, artifact and relationship protobuf types with their event and snapshot codecs.

pub mod artifacts;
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
pub mod relationships;

pub use r#gen::trogonai;
pub use trogonai::board::board::state::v1 as state_v1;
pub use trogonai::board::board::v1;

pub use codec::{BoardEventPayloadError, BoardStateSnapshotPayloadError, board_event_kind, board_event_type_kind};
pub use v1::__buffa::oneof::board_event::Event as BoardEventCase;
