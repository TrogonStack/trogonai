// Match the Console's answer and error budgets. A limit stops observation only.
pub(super) const MAX_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_ERROR_BYTES: usize = 16 * 1024;
pub(super) const MAX_PARTS: usize = 4096;
