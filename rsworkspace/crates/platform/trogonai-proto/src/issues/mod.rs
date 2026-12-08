mod codec;
mod constants;
mod legacy_json;
mod transfer_identity;
pub use transfer_identity::transfer_identity_digest;

pub use crate::r#gen::trogonai::board::issues::state::v1 as state_v1;
pub use crate::r#gen::trogonai::board::issues::v1;
pub use codec::{
    IssueBookEventPayloadError, IssueBookStateSnapshotPayloadError, TransferContentPayloadError, ledger_event_kind,
    ledger_event_type,
};
pub use constants::ISSUE_BOOK_SNAPSHOT_TYPE;
pub use v1::__buffa::oneof::issue_book_event::Event as IssueBookEventCase;

pub type LedgerEvent = v1::IssueBookEvent;
pub type LedgerEventCase = IssueBookEventCase;

pub use legacy_json::{decode_legacy_owner, decode_legacy_tombstone};
