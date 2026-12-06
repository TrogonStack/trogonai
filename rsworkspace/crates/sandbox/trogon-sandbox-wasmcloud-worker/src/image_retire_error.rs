use http::StatusCode;

/// Why a registry repository could not be retired.
#[derive(Debug, thiserror::Error)]
pub enum ImageRetireError {
    /// The registry could not be reached.
    #[error("the registry request failed: {0}")]
    Request(#[from] reqwest::Error),
    /// The registry refused a request.
    #[error("the registry answered {status} to {what}")]
    Rejected { status: StatusCode, what: String },
    /// The tag list was not what the registry API specifies.
    #[error("failed to decode the registry's tag list: {0}")]
    Decode(serde_json::Error),
}
