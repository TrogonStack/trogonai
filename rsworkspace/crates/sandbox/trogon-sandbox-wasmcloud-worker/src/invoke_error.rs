use http::StatusCode;

/// Why a run did not produce an outcome.
#[derive(Debug, thiserror::Error)]
pub enum InvokeError {
    /// The ingress URL or host could not form a request.
    #[error("the request could not be built: {0}")]
    Build(reqwest::Error),
    #[error("the deadline expired while the run may have been in flight")]
    TimedOut,
    #[error("the deadline expired without connecting to ingress")]
    ConnectDeadline,
    /// The guest trapped: the runner answered 500.
    #[error("the guest trapped or exited")]
    GuestTrap,
    /// The runner rejected the invocation token.
    #[error("the runner rejected the invocation token")]
    TokenRejected,
    /// The connection failed after the request may have been sent, so the guest may have run.
    /// Retrying could run the guest twice.
    #[error("the connection failed after the request may have been sent: {0}")]
    Ambiguous(reqwest::Error),
    #[error("ingress answered {0} after the request may have been forwarded")]
    AmbiguousStatus(StatusCode),
    /// The runner answered a status this client does not map.
    #[error("the runner answered {0}")]
    Rejected(StatusCode),
    /// The response body exceeded the read bound.
    #[error("the run response exceeded {limit} bytes")]
    TooLarge { limit: usize },
    /// The response is not the runner's JSON shape.
    #[error("failed to decode the run response: {0}")]
    Decode(serde_json::Error),
    /// A stream in the response is not valid base64.
    #[error("a stream in the run response is not valid base64: {0}")]
    Base64(base64::DecodeError),
}
