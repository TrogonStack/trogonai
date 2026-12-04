/// The trace scope every step of a load, a save or a delete is recorded under.
pub(super) const TRACE_SCOPE: &str = "auth";

/// The file whose lock says who is allowed to change the session.
pub(super) const LOCK_FILE_NAME: &str = "auth.lock";
