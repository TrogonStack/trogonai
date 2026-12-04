/// How requests to one registry travel, decided once per request from the client's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegistryRoute {
    /// HTTPS, with stored credentials.
    Https,
    /// Plain HTTP because the operator listed the registry as insecure, with stored credentials.
    ConfiguredHttp,
    /// Plain HTTP to a loopback registry because the client opted in with
    /// [`OciClient::allow_loopback_http`](crate::OciClient::allow_loopback_http). Always anonymous,
    /// so no credential ever crosses plain HTTP on that path, and the only route on which
    /// `*.localhost` names are pinned to the loopback addresses.
    LoopbackHttp,
}

impl RegistryRoute {
    pub(crate) fn scheme(self) -> &'static str {
        match self {
            Self::Https => "https",
            Self::ConfiguredHttp | Self::LoopbackHttp => "http",
        }
    }
}
