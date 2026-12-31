//! Pure decisions for a project team's membership in existing Agents.

mod commands;

pub use commands::{
    AddMember, CreateTeam, MemberId, RemoveMember, TeamError, TeamSnapshotError, TeamState, TeamStreamId,
};
