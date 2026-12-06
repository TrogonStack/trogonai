/// What the model is told the tool is for.
pub(super) const MEMORY_DESCRIPTION: &str = "Save, list, or clear durable user preferences for future trogonai-agent sessions. When to use: the user explicitly asks to remember, forget, save, or recall a preference. When NOT to use: store task notes, secrets, project facts, temporary context, or anything the user did not ask to persist.";

/// Answered when the profile directory is not known.
pub(super) const HOME_UNAVAILABLE: &str = "memory unavailable: HOME not set";

/// Answered when a clear left the remembered facts where they were.
pub(super) const CLEAR_FAILED: &str = "memory clear failed: saved memories were not removed; ensure ~/.trogonai-agent/memories.json is a removable file and retry";

/// The most of the file the runtime will read.
///
/// A memories file larger than that is not a memories file, and reading it in full to discover
/// that is work nobody asked for.
pub(super) const MAX_MEMORIES_BYTES: usize = 1024 * 1024;

/// Profile-relative name of the memories file.
///
/// This crate still carries the tool until that retirement lands here, so the segment stays
/// local rather than living on [`Profile`].
pub(super) const MEMORIES_FILE: &str = "memories.json";

pub(super) const WRITE_CANNOT_FAIL: &str = "writing into a String cannot fail";
