/// Guest path for the host-resolved object directory of a shared Clone reservation.
pub const SHARED_OBJECTS_MOUNT_PATH: &str = "/run/trogon-workspace-objects";

/// A child forked by another thread holds a copy of every open descriptor until it execs, so a
/// lock that was just released can still look held for that instant. Only a conflict that
/// outlasts this grace period means a real holder.
pub(crate) const LOCK_GRACE: std::time::Duration = std::time::Duration::from_millis(500);
pub(crate) const LOCK_RETRY: std::time::Duration = std::time::Duration::from_millis(5);
