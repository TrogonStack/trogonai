//! Durable team multicast channel Decider: membership, sealed posts and reader cursors.

mod advance_cursor;
mod archive;
mod constants;
mod create;
mod domain;
mod error;
mod events;
mod join;
mod leave;
mod post;
mod rotate;
mod state;

pub use advance_cursor::AdvanceReaderCursor;
pub use archive::ArchiveChannel;
pub use constants::{CHANNEL_HISTORY_LIMIT, CHANNEL_POST_CAPACITY_LOW_MAX};
pub use create::CreateChannel;
pub use domain::{ChannelPrincipal, ChannelScope, ChannelStreamId, IdempotencyKey, MessageId, SealedPayloadRef};
pub use error::ChannelError;
pub use events::{
    ChannelArchived, ChannelCreated, ChannelEvent, ChannelRotated, MemberJoined, MemberLeft, MessagePosted,
    ReaderCursorAdvanced,
};
pub use join::JoinChannel;
pub use leave::LeaveChannel;
pub use post::PostToChannel;
pub use rotate::RotateChannel;
pub use state::{
    ChannelPostCapacity, ChannelState, ChannelStateSnapshot, DedupRecord, PostedMeta, filter_visible_events,
};
