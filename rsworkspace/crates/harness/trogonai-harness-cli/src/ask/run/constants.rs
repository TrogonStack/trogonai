//! Constants for the `ask::run` module.

/// How many notification cues may wait to be played before a further cue is dropped.
pub(super) const NOTIFICATION_QUEUE_CAPACITY: usize = 1024;

/// Byte ceiling for a prompt read from stdin.
pub(crate) const STDIN_PROMPT_RESOURCE_BYTE_LIMIT: usize = 8 * 1024 * 1024;

pub(super) const PERMISSION_RULES_UNREADABLE_NOTICE: &str = "The permission rules in settings could not be read, so every call stays refused and --allow cannot change that. Fix the settings file, then retry.";

/// What trogonai says when a deny rule is given to a full-access run.
pub(super) const DENY_RULE_IGNORED_IN_FULL_ACCESS_NOTICE: &str = "Full access disables permission rules, so a --deny rule would not be enforced. Run in ask or auto mode to keep the deny.";

/// The most bytes a `--contract` file may hold.
pub(super) const CONTRACT_FILE_BYTE_LIMIT: u64 = 256 * 1024;

/// The error name a `--contract` file that could not be read reports.
pub(super) const CONTRACT_FILE_READ_FAILED: &str = "ContractFileReadFailed";

/// The error name a `--contract` file that is not a contract reports.
pub(super) const INVALID_CONTRACT_FILE: &str = "InvalidContractFile";

/// The error name a `--contract` run with no checker component reports.
pub(super) const CONTRACT_CHECKER_UNAVAILABLE: &str = "ContractCheckerUnavailable";

/// The error name a contract whose protected files could not be digested reports.
pub(super) const CONTRACT_BASELINE_FAILED: &str = "ContractBaselineFailed";

/// The error name a run held to a contract it did not meet reports.
pub(super) const CONTRACT_UNMET: &str = "ContractUnmet";

/// The error name a `--contract` that rewrites the session's contract under the
/// same name reports.
pub(super) const CONTRACT_CONFLICT: &str = "ContractConflict";

/// What trogonai says when an image attachment could not be prepared for upload.
pub(super) const IMAGE_PREPARATION_FAILED_NOTICE: &str =
    "Unable to prepare this image for upload. Use a smaller image.";

/// What trogonai says when image support for the selected model could not be verified.
pub(super) const MODEL_IMAGE_CAPABILITY_UNAVAILABLE_NOTICE: &str = "Unable to verify image support for this model, so the image was not sent. Try again later, choose another model, or remove the image.";

/// Picks the presentation an `trogonai-agent ask` invocation writes through. JSON and quiet both take precedence over the terminal check, a non-tty stdout always falls back to raw, and a tty stdout picks between the two terminal variants on `no_color` alone. The name `runWithDeps` tests a failed run against before it explains that a one-off child cannot take another prompt.
///
/// See `crate::ask::bridge::external_prompt_error_name`.
pub(crate) const ONE_OFF_SESSION_NOT_RESUMABLE: &str = "OneOffSessionNotResumable";
