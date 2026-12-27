use trogonai_harness_text::DIRECT_OUTPUT_LIMIT_BYTES;

/// The most of a command's output a program is given, its two ends when there
/// is more.
///
/// What a read-only command run without a shell may print at all, and several
/// times what a model is shown. A program that spends its whole call budget on
/// commands this talkative holds little over a megabyte of text, far inside its
/// memory limit, and the session journal, which keeps every answer so a rerun
/// can give it again, stays inside the size of one record.
pub const SCRIPT_COMMAND_OUTPUT_BYTES: usize = DIRECT_OUTPUT_LIMIT_BYTES;

/// How much of a running command's output is held before the middle is dropped.
///
/// Well above [`SCRIPT_COMMAND_OUTPUT_BYTES`], so where this cut falls is never
/// part of what the program is given: a secret is only recognized whole.
pub const SCRIPT_COMMAND_RETAINED_BYTES: usize = 1024 * 1024;

/// What a shell adds to a signal's number to make a status of it.
pub(super) const SIGNAL_STATUS_BASE: i64 = 128;
