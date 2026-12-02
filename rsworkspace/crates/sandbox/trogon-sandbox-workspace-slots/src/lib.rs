//! Host-owned Git workspace slots.

#![cfg(unix)]

mod branch_name;
mod commit;
mod directory;
mod git;
mod git_reference;
mod pool_config;
mod repository_id;
mod repository_remote;
mod reservation;
mod reservation_id;
mod revision;
mod slot_error;
mod slot_pool;
mod slot_state;
mod tree_copy;

pub use branch_name::{BranchName, BranchNameError};
pub use commit::{Commit, CommitError};
pub use pool_config::PoolConfig;
pub use repository_id::{RepositoryId, RepositoryIdError};
pub use repository_remote::{RepositoryRemote, RepositoryRemoteError};
pub use reservation::Reservation;
pub use reservation_id::{ReservationId, ReservationIdError};
pub use revision::{Revision, RevisionError};
pub use slot_error::SlotError;
pub use slot_pool::{SlotMountGuard, SlotPool, SlotStatus, SlotStatusEntry};

/// Guest path for the host-resolved object directory of a shared Clone reservation.
pub const SHARED_OBJECTS_MOUNT_PATH: &str = "/run/trogon-workspace-objects";
