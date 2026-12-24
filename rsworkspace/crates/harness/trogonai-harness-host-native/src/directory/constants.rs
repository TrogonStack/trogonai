use super::FilePermissions;

/// What a new directory is created carrying, before the process mask narrows it.
pub(super) const DEFAULT_DIR: FilePermissions = FilePermissions::from_mode(0o777);
