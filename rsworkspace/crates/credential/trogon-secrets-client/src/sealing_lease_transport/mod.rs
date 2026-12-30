//! Shared holder-side transport checks for stream sealing-lease calls.
//!
//! Session and journal clients reuse these primitives for the outer
//! `SealingLeaseReply`, xkv1 box bounds, wrap bounds, and lifetime window.
//! Store subjects, inboxes, request/grant message types, and series pins stay
//! in each specialized client so Session authority is never widened.

mod constants;
mod grant_box;
mod lifetime;
mod refusal;
mod wraps;

pub(crate) use constants::{
    MAX_GRANT_BYTES, MAX_REPLY_BYTES, MAX_REQUEST_BYTES, REQUIRED_CUTOVER_SEQUENCE, WIRE_DEPTH, WIRE_FIELDS,
};
pub(crate) use grant_box::{GrantBoxError, open_xkv1_grant, xkv1_box_framing_ok};
pub(crate) use lifetime::grant_lifetime_secs;
pub(crate) use refusal::KnownLeaseRefusal;
pub(crate) use wraps::share_wraps_within_lease_bounds;
