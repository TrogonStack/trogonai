#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Board issue protobuf types with their event and snapshot codecs.

mod codec;
mod constants;
#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "buffa-codegen emits each message's view module beside the message it views, so the generated tree is cyclic by construction and is not edited here"
    )
)]
mod r#gen;
mod transfer_identity;

pub use r#gen::trogonai::board::issues::state::v1 as state_v1;
pub use r#gen::trogonai::board::issues::v1;

pub use codec::{
    IssueBookEventPayloadError, IssueBookStateSnapshotPayloadError, TransferContentPayloadError, ledger_event_kind,
    ledger_event_type,
};
pub use constants::ISSUE_BOOK_SNAPSHOT_TYPE;
pub use transfer_identity::transfer_identity_digest;
pub use v1::__buffa::oneof::issue_book_event::Event as IssueBookEventCase;

pub type LedgerEvent = v1::IssueBookEvent;
pub type LedgerEventCase = IssueBookEventCase;
