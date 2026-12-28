//! Pure decisions for a project team's membership in existing Agents.

mod channel;
mod commands;

pub use channel::{
    AdvanceReaderCursor, ArchiveChannel, CHANNEL_HISTORY_LIMIT, ChannelArchived, ChannelCreated, ChannelError,
    ChannelEvent, ChannelPrincipal, ChannelScope, ChannelState, ChannelStateSnapshot, ChannelStreamId, CreateChannel,
    DedupRecord, IdempotencyKey, JoinChannel, LeaveChannel, MemberJoined, MemberLeft, MessageId, MessagePosted,
    PostToChannel, PostedMeta, ReaderCursorAdvanced, SealedPayloadRef, filter_visible_events,
};
pub use commands::{AddMember, CreateTeam, MemberId, RemoveMember, TeamError, TeamState, TeamStreamId};
