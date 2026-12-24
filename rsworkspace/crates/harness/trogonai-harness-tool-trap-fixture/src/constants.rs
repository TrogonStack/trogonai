pub(crate) const READ_FILE: &str = "read_file";
pub(crate) const READ_SCHEMA: &str = concat!(
    r#"{"type":"object","properties":{"path":{"type":"string"}},"#,
    r#""required":["path"],"additionalProperties":false}"#
);
