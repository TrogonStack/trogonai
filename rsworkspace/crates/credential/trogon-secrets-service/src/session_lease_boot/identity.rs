//! Detect reuse of configured identities before opening the broker. The
//! operator must still ensure distinct credentials map to distinct principals.

use std::path::Path;

use trogon_nats::{CredentialValue, Location, NKeySeed, NatsAuth, NatsConfig, NatsTls};

#[cfg(feature = "connector-authority")]
use super::{SessionLeaseBootConfig, SessionLeaseBootError};

pub(super) fn overlap(first: &NatsConfig, second: &NatsConfig) -> bool {
    let ids = selectors(first);
    selectors(second).iter().any(|value| ids.contains(value))
}

#[cfg(feature = "connector-authority")]
impl SessionLeaseBootConfig {
    pub(crate) fn require_separate_release(&self, release: &NatsConfig) -> Result<(), SessionLeaseBootError> {
        for config in [&self.issuer_nats, &self.monitor_nats] {
            if overlap(config, release) {
                return Err(SessionLeaseBootError::SharedReleaseIdentity);
            }
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
enum Selector<'a> {
    File(&'a Path),
    Variable(&'a str),
    User(&'a str),
    Inline(&'a str),
}

fn selectors(config: &NatsConfig) -> Vec<Selector<'_>> {
    let mut ids = Vec::new();
    if let Ok(NatsTls::Enabled {
        client_cert: Some(cert),
        ..
    }) = &config.tls
    {
        ids.extend([&cert.cert, &cert.key].into_iter().filter_map(file));
    }
    match &config.auth {
        NatsAuth::Credentials(location) | NatsAuth::NKey(NKeySeed::File(location)) => ids.extend(file(location)),
        NatsAuth::NKey(NKeySeed::Env(variable)) => ids.push(Selector::Variable(variable)),
        NatsAuth::NKey(NKeySeed::Inline(seed)) => ids.push(Selector::Inline(seed.as_str())),
        NatsAuth::UserPassword { user, .. } => ids.push(Selector::User(user)),
        NatsAuth::Jwt { jwt, seed } => {
            ids.extend(credential(jwt));
            ids.extend(seed.as_ref().and_then(credential));
        }
        NatsAuth::Token(token) => ids.extend(credential(token)),
        NatsAuth::None => {}
    }
    ids
}

fn file(location: &Location) -> Option<Selector<'_>> {
    location.path().ok().map(Selector::File)
}

fn credential(value: &CredentialValue) -> Option<Selector<'_>> {
    match value {
        CredentialValue::File(path) => Some(Selector::File(path)),
        CredentialValue::Env(name) => Some(Selector::Variable(name)),
        CredentialValue::Literal(secret) => Some(Selector::Inline(secret.as_str())),
        CredentialValue::Unsupported(_) => None,
    }
}
