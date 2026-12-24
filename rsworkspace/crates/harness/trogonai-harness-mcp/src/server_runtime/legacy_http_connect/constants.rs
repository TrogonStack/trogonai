/// What the runtime sends once a server has answered the handshake.
pub(crate) const INITIALIZED_NOTIFICATION: &str =
    r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}"#;
