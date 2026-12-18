//! The guards that keep the dev Board gateway (`board-dev`) off real systems.
//!
//! `board-dev` accepts one static bearer token and grants whoever holds it the
//! operator role. That is only safe on a developer's machine, so it exists
//! only in this binary: `board-server`, the gateway a deployment runs, has no
//! static-token path to switch on. These checks cover the remaining ways to
//! point `board-dev` at something real: a non-loopback listen address, a
//! non-loopback NATS server, or a production gateway's settings still in the
//! environment.

use std::net::{IpAddr, SocketAddr};
use std::str::FromStr as _;

use anyhow::{Result, bail, ensure};
use async_nats::ServerAddr;
use trogon_std::env::{ReadEnv, non_blank_var};

/// Settings only a production gateway has. When one is set, this process is
/// probably running with a deployment's environment.
pub const PRODUCTION_SETTINGS: &[&str] = &[
    "BOARD_TENANT",
    "BOARD_OIDC_ISSUER",
    "BOARD_SPICEDB_ENDPOINT",
    "BOARD_NATS_CREDS",
];

/// The shortest static token `board-dev` accepts.
pub const MIN_TOKEN_LEN: usize = 16;

/// Refuse to start when a production gateway's settings are in the environment.
pub fn ensure_not_production(env: &impl ReadEnv) -> Result<()> {
    if let Some(name) = PRODUCTION_SETTINGS
        .iter()
        .find(|name| non_blank_var(env, name).is_some())
    {
        bail!(
            "{name} is set: this looks like a production gateway's environment, and board-dev serves one static \
             token for development only. Run it in a shell without Board gateway settings."
        );
    }
    Ok(())
}

/// Refuse a listen address that is not loopback.
pub fn ensure_loopback_listen(listen: SocketAddr) -> Result<()> {
    ensure!(
        listen.ip().is_loopback(),
        "board-dev listens on loopback only, not {listen}: the static token grants the operator role to anyone who \
         can reach it"
    );
    Ok(())
}

/// Refuse a NATS server that is not loopback: the dev gateway would write its
/// boards, and grant its operator, into a shared server.
pub fn ensure_loopback_nats(urls: &str) -> Result<()> {
    let mut count = 0;
    for url in urls.split(',').map(str::trim).filter(|url| !url.is_empty()) {
        let address = ServerAddr::from_str(url).map_err(|error| anyhow::anyhow!("invalid NATS URL {url}: {error}"))?;
        let host = address.host().trim_matches(['[', ']']);
        let loopback =
            host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
        ensure!(
            loopback,
            "board-dev uses a NATS server on loopback only, not {host}: it would write boards into a shared server"
        );
        count += 1;
    }
    ensure!(count > 0, "no NATS URL given");
    Ok(())
}

/// The token to serve: the one given, if long enough, or a fresh random one.
pub fn token_or_generate(supplied: Option<String>) -> Result<String> {
    match supplied
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
    {
        Some(token) => {
            ensure!(
                token.len() >= MIN_TOKEN_LEN,
                "the token must be at least {MIN_TOKEN_LEN} characters"
            );
            ensure!(
                token.chars().all(|c| c.is_ascii_graphic()),
                "the token must be printable ASCII without spaces"
            );
            Ok(token)
        }
        None => Ok(format!(
            "dev-{}{}",
            ulid::Ulid::generate().to_string().to_ascii_lowercase(),
            ulid::Ulid::generate().to_string().to_ascii_lowercase()
        )),
    }
}

/// A new board id: `brd-` and 26 lowercase ULID characters.
pub fn new_board_id() -> String {
    format!("brd-{}", ulid::Ulid::generate().to_string().to_ascii_lowercase())
}

#[cfg(test)]
mod tests;
