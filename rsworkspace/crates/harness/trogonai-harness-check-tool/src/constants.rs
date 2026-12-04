pub(crate) const NAME: &str = "run_check";
pub(crate) const DESCRIPTION: &str = "Run a check the user declared in settings, such as a formatter \
    or lint check, on the current workspace. Pass the check's name. When the check's \
    program, arguments and declared input files are unchanged since a run that passed, \
    the earlier result is returned without running it again, and the result says so. A \
    check whose program is unavailable reports that instead of a result.";
pub(crate) const SCHEMA: &str = r#"{"type":"object","properties":{"name":{"type":"string","description":"The declared check to run."}},"required":["name"],"additionalProperties":false}"#;
pub(crate) const FINGERPRINT_DOMAIN: &[u8] = b"trogonai-check-receipt/1";
pub(crate) const MAX_OUTPUT_BYTES: usize = 16 * 1024;
