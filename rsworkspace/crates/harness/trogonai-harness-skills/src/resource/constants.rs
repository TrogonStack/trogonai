/// How many bytes are looked at per pass when deciding a resource is text.
pub(super) const VALIDATION_CHUNK_BYTES: usize = 16 * 1024;

/// How many bytes are pulled in per pass while reading a resource's content.
pub(super) const READ_CHUNK_BYTES: usize = 64 * 1024;

/// The file a skill's own metadata lives in.
pub(super) const SKILL_FILE_NAME: &str = "SKILL.md";
