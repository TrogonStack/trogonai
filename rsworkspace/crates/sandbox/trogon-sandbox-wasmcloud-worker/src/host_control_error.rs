use http::StatusCode;

/// Why a call to the workload host failed.
#[derive(Debug, thiserror::Error)]
pub enum HostControlError {
    /// A namespace or name would not be a safe URL path segment.
    #[error("{0:?} is not a valid namespace or workload name")]
    InvalidSegment(String),
    /// The request could not be built.
    #[error("failed to build the request: {0}")]
    Build(#[from] http::Error),
    /// The workload could not be encoded.
    #[error("failed to encode the workload: {0}")]
    Encode(serde_json::Error),
    /// The host socket could not be reached or the exchange failed.
    #[error("the host request failed: {0}")]
    Request(hyper_util::client::legacy::Error),
    /// The response body could not be read.
    #[error("failed to read the host response: {0}")]
    Body(hyper::Error),
    /// The host did not answer in time.
    #[error("the host did not answer within the deadline")]
    Timeout,
    /// The host refused the request.
    #[error("the host answered {status}: {code}: {message}")]
    Rejected {
        status: StatusCode,
        /// The host's error code, or `unknown` when the body was not the host's error shape.
        code: String,
        /// The host's message, or the raw body.
        message: String,
    },
    /// The host answered with a body this crate cannot decode.
    #[error("failed to decode the host response: {0}")]
    Decode(serde_json::Error),
    /// `$HOME` is not set, so the default socket path is unknown.
    #[error("HOME is not set, so the Cosmonic Desktop socket path is unknown")]
    NoHome,
    /// The NATS request to a washlet failed.
    #[error("the NATS request on {subject} failed: {source}")]
    Nats {
        subject: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The heartbeat subscription that finds washlets could not be opened.
    #[error("failed to subscribe to host heartbeats: {0}")]
    Subscribe(Box<dyn std::error::Error + Send + Sync>),
    /// No washlet matching the selection sent a heartbeat within the freshness window.
    #[error("no fresh host heartbeat for {selection} within {window:?}")]
    NoFreshHost {
        selection: String,
        window: std::time::Duration,
    },
    /// The washlet answered, but reports it did not do what was asked.
    #[error("the host reported {state}: {message}")]
    Refused { state: String, message: String },
    /// The host has no way to list its workloads.
    #[error("the host cannot list workloads")]
    ListUnsupported,
    #[error("no confirmed host placement for workload {0}")]
    UnknownPlacement(String),
    #[error("could not access durable workload placement: {0}")]
    Placement(#[source] std::io::Error),
}
