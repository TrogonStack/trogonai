use std::time::Duration;

/// What the settings file is called inside the profile's durable home.
pub(crate) const PRIMARY_NAME: &str = "settings.json";

/// What the lock a change takes is called.
pub(crate) const LOCK_NAME: &str = "settings.lock";

/// How long a change waits for whoever else is changing the same file.
pub(crate) const LOCK_DEADLINE: Duration = Duration::from_millis(2000);

/// How many times a change is re-read and re-applied before it gives up.
///
/// A change is a compare-and-set against what the file held when it was read,
/// so somebody else committing in between means starting over rather than
/// writing over them. Three, because a file two other writers keep beating this
/// one to is a file this one should stop fighting for.
pub(crate) const COMMIT_ATTEMPTS: usize = 3;

/// The scope trace lines about settings are recorded under.
pub(crate) const TRACE_SCOPE: &str = "config";
