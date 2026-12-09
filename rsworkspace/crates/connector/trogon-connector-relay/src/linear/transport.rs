use std::future::Future;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderHttpResponse {
    status: u16,
    body: Vec<u8>,
}

impl ProviderHttpResponse {
    pub fn new(status: u16, body: Vec<u8>) -> Self {
        Self { status, body }
    }

    pub const fn status(&self) -> u16 {
        self.status
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }
}

/// The trusted provider HTTP call site used by the read-only acceptance path.
///
/// The caller supplies the verified credential bytes; the transport cannot
/// select a different credential, destination, or query.
pub trait LinearProviderTransport: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn post_graphql(
        &self,
        bearer: &[u8],
        query: &'static str,
    ) -> impl Future<Output = Result<ProviderHttpResponse, Self::Error>> + Send;
}
