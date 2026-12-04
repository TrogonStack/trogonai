pub(super) const OMISSION_MARKER: &str = "\n... bytes omitted; use full_output_handle for exact output ...\n";

pub(super) const UNSAVED_OMISSION_MARKER: &str = "\n... bytes omitted; the full output was not saved ...\n";

pub(super) const ZSH_PARSE_RETRY_GUIDANCE: &str = "The shell could not parse this command (unmatched quote or syntax error), so nothing executed. Rewrite the command with corrected quoting or escaping and submit the full corrected command instead of rerunning the same text.";

pub(super) const LINE_SHELL_PARSE_RETRY_GUIDANCE: &str = "The shell could not parse this command (unmatched quote or syntax error). This shell runs a command line by line, so other lines may already have run. Check the output, then submit a corrected command instead of rerunning the same text, without repeating side effects that already happened.";

pub(super) const USAGE_ERROR_RETRY_GUIDANCE: &str = "The command exited with a usage error (missing or invalid arguments). Rebuild the command with the required arguments explicitly set, then submit the corrected command instead of rerunning it unchanged.";

pub(super) const LINE_SHELL_NAMES: [&str; 3] = ["bash", "sh", "dash"];

/// How a line opens when it reports a failure: test runners' verdicts, a
/// compiler's diagnostics, a Python traceback, pytest's error lines.
pub(super) const FAILURE_LINE_PREFIXES: [&[u8]; 7] = [
    b"FAIL",
    b"ERROR",
    b"error:",
    b"error[",
    b"Traceback (most recent call last)",
    b"E   ",
    b"thread '",
];

/// What a failure line carries anywhere in it: an exception and its message,
/// a Rust panic, a summary verdict.
pub(super) const FAILURE_LINE_INFIXES: [&[u8]; 4] = [b"Error:", b"Exception:", b"panicked at", b"FAILED"];

/// How a line ends when a runner marks one test as failed, as unittest's
/// `test_x (module.Case) ... FAIL` does.
pub(super) const FAILURE_LINE_SUFFIXES: [&[u8]; 2] = [b" FAIL", b" ERROR"];

/// Lines kept before and after each failure line, so a verdict comes with the
/// test name above it and the assertion below it.
pub(super) const FAILURE_CONTEXT_LINES: usize = 2;
