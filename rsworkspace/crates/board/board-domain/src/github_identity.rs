use serde::{Deserialize, Serialize};

/// Claims retained after the gateway verifies a GitHub Actions credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubIdentity {
    pub repository: String,
    pub repository_id: String,
    pub workflow_ref: Option<String>,
    pub git_ref: Option<String>,
    pub event: Option<String>,
}
