use serde::Deserialize;

/// The result of a command run inside an instance through the exec endpoint.
#[derive(Debug, Clone, Deserialize)]
pub struct ExecOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}
