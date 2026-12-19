//! Opening a NATS connection from a single URL that may carry credentials.

use std::path::Path;

pub use trogon_nats::redact_server_userinfo;
use trogon_nats::{CredentialValue, Location, NatsAuth, NatsConfig, NatsTls, connect_once, connect_or_fail};

use trogon_std::secret_string::SecretString;

use crate::constants::CONNECT_TIMEOUT;
use crate::nats_connect_error::NatsConnectError;

/// Connects to the server at `nats_url`.
///
/// Credentials in the URL's userinfo authenticate as user and password and
/// are removed from the URL before it is handed to the client, so they never
/// reach logs or error messages. A user without a password is refused. Transport security follows the scheme: `tls`
/// requires TLS and every other scheme connects in the clear.
pub async fn connect(nats_url: &str) -> Result<async_nats::Client, NatsConnectError> {
    let (config, auth) = server_and_auth(nats_url, None)?;
    Ok(connect_once(&config, auth, CONNECT_TIMEOUT).await?)
}

/// Connects to the server at `nats_url` for as long as the process runs.
///
/// `creds_file`, a NATS user credentials file holding a user JWT and its
/// seed, authenticates against a server that uses JWT accounts; it cannot be
/// combined with userinfo in the URL, which otherwise authenticates as in
/// [`connect`]. The first connection must succeed, so a worker that cannot
/// reach or authenticate to NATS stops with the reason; after that the
/// connection reconnects in the background for good.
pub async fn connect_persistent(
    nats_url: &str,
    creds_file: Option<&Path>,
) -> Result<async_nats::Client, NatsConnectError> {
    let (config, auth) = server_and_auth(nats_url, creds_file)?;
    Ok(connect_or_fail(&NatsConfig { auth, ..config }, CONNECT_TIMEOUT).await?)
}

/// The server `nats_url` names, without its userinfo, and how to authenticate to it.
fn server_and_auth(nats_url: &str, creds_file: Option<&Path>) -> Result<(NatsConfig, NatsAuth), NatsConnectError> {
    let url = url::Url::parse(nats_url)?;
    let tls = if url.scheme() == "tls" {
        NatsTls::default()
    } else {
        NatsTls::Disabled
    };
    let username = url.username();
    let auth = match (username.is_empty(), creds_file) {
        (true, None) => NatsAuth::None,
        (true, Some(path)) => NatsAuth::Credentials(Location::Path(path.to_path_buf())),
        (false, None) => NatsAuth::UserPassword {
            user: username.to_owned(),
            password: CredentialValue::Literal(SecretString::new(url.password().unwrap_or(""))?),
        },
        (false, Some(_)) => return Err(NatsConnectError::ConflictingCredentials),
    };
    let mut clean = url.clone();
    // Both setters fail only for a URL that cannot carry userinfo, which has none to remove.
    let _ = clean.set_username("");
    let _ = clean.set_password(None);
    let config = NatsConfig::new(vec![clean.to_string()], NatsAuth::None).with_tls(tls);
    Ok((config, auth))
}
