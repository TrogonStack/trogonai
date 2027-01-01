/// The shared WIT diagnostic payload, independent of the operation that failed.
#[derive(Debug, PartialEq, Eq)]
pub struct ErrorDetails {
    /// Human-readable description of the failure.
    pub message: String,
    /// Ordered causes, starting with the immediate source.
    pub details: Vec<(String, String)>,
}

impl ErrorDetails {
    pub(crate) fn from_error(error: &dyn std::error::Error) -> Self {
        Self {
            message: error.to_string(),
            details: causal_chain(error.source()),
        }
    }
}

/// Flattens a `#[source]` chain into ordered `("cause.N", text)` pairs, starting one level
/// below the error whose `Display` produced [`ErrorDetails::message`].
fn causal_chain(mut source: Option<&(dyn std::error::Error + 'static)>) -> Vec<(String, String)> {
    let mut details = Vec::new();
    let mut depth = 0usize;
    while let Some(error) = source {
        details.push((format!("cause.{depth}"), error.to_string()));
        source = error.source();
        depth += 1;
    }
    details
}
