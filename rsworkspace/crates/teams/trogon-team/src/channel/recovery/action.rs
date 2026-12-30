use super::super::domain::{ChannelPrincipal, ChannelStreamId};

/// Recovery decision against a frozen legacy channel at the hard history limit.
///
/// Joins and posts are intentionally absent: recovery only archives or links a successor,
/// advances a member to the final visible post, or lets them leave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelRecoveryAction {
    Archive,
    Rotate(ChannelStreamId),
    Leave(ChannelPrincipal),
    Advance(ChannelPrincipal, u64),
}
