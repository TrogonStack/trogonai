use serde::Deserialize;

/// The result of a command run inside an instance through the exec endpoint.
#[derive(Debug, Clone, Deserialize)]
pub struct ExecOutput {
    pub exit_code: i32,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
    #[serde(default)]
    pub truncated: bool,
}
