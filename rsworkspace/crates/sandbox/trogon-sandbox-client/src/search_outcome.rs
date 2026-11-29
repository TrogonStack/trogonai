use trogon_sandbox_contract::{FileResultTruncation, SearchMatch, SkippedFile};

/// Reply of [`SandboxClient::search`](crate::SandboxClient::search).
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct SearchOutcome {
    pub matches: Vec<SearchMatch>,
    pub truncated: FileResultTruncation,
    pub skipped: Vec<SkippedFile>,
    pub files_scanned: u64,
}
