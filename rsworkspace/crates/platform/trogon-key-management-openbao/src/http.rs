pub trait ExecuteHttp {
    type Error: std::error::Error + Send + Sync + 'static;

    fn execute(&self, request: reqwest::Request)
    -> impl Future<Output = Result<reqwest::Response, Self::Error>> + Send;
}

impl ExecuteHttp for reqwest::Client {
    type Error = reqwest::Error;

    async fn execute(&self, request: reqwest::Request) -> Result<reqwest::Response, Self::Error> {
        self.execute(request).await
    }
}

/// Builds the transport used by `OpenBaoTransit::new`. Redirects are disabled
/// so the `X-Vault-Token` header cannot be forwarded to another origin.
/// Callers injecting a transport through `with_http` must preserve that
/// property.
pub fn no_redirect_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
}
