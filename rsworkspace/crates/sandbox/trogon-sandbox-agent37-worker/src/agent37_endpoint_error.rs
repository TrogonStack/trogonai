/// An Agent37 API endpoint was refused.
#[derive(Debug, Clone, Eq, PartialEq, thiserror::Error)]
pub enum Agent37EndpointError {
    #[error("the endpoint is not a URL: {0}")]
    Unparsable(#[from] url::ParseError),
    #[error("remote Agent37 API endpoints require HTTPS")]
    InsecureScheme,
    #[error("the endpoint must not carry credentials, a query, or a fragment")]
    NotPlain,
}
