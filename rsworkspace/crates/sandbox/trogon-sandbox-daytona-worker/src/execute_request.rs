use serde::{Serialize, Serializer};

/// A shell command to run to completion through `POST /processes`.
#[derive(Debug, Clone)]
pub struct ExecuteRequest {
    pub command: String,
    pub cwd: Option<String>,
    /// Seconds the sandbox gives the command before it ends it.
    pub timeout: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExecBody<'a> {
    kind: &'static str,
    shell_command: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<u64>,
    stdin: &'static str,
    keep_logs: &'static str,
}

impl Serialize for ExecuteRequest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ExecBody {
            kind: "exec",
            shell_command: &self.command,
            cwd: self.cwd.as_deref(),
            timeout_ms: self.timeout.map(|seconds| seconds.saturating_mul(1000)),
            stdin: "closed",
            keep_logs: "on_exit_ttl",
        }
        .serialize(serializer)
    }
}
