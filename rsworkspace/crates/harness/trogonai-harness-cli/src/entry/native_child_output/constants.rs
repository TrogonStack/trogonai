//! Constants for the `entry::native_child_output` module.

use std::time::Duration;

pub(super) const USAGE: &str = "trogonai-agent child-output capture --registry DIR --id ID --parent DIR --child DIR --base REV --validation-policy ID [--json] -- /ABS/PROGRAM [ARG...]\ntrogonai-agent child-output review --registry DIR --id ID [--max-bytes BYTES] [--json]\ntrogonai-agent child-output apply --registry DIR --id ID --parent DIR\n";

pub(super) const MAX_ARGUMENTS: usize = 256;

pub(super) const MAX_ARGUMENT_BYTES: usize = 64 * 1024;

pub(super) const DEFAULT_REVIEW_BYTES: usize = 64 * 1024;

pub(super) const MAX_REVIEW_BYTES: usize = 256 * 1024;

pub(super) const MAX_TERMINAL_REVIEW_BYTES: usize = 2 * 1024 * 1024;

pub(super) const MAX_CONFIRMATION_BYTES: u64 = 256;

pub(super) const OPERATION_TIME: Duration = Duration::from_secs(30);

pub(super) const VALIDATION_TIME: Duration = Duration::from_secs(10);
