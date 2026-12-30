//! Resolve store-specific private issuer material from secret references.
use super::JournalLeaseBootError;
use crate::lease_nats::layered;
use nkeys::XKey;
use std::env::VarError;
use trogon_service_config::SecretReference;
use trogon_std::{SecretString, env::ReadEnv, fs::ReadFile};

pub(super) fn load_issuer_xkey(
    role: &'static str,
    seed_env: &'static str,
    wire: Option<String>,
    env: &impl ReadEnv,
    fs: &impl ReadFile,
) -> Result<XKey, JournalLeaseBootError> {
    let raw = layered(env, seed_env, wire)?.ok_or(JournalLeaseBootError::MissingXkeySeed { role })?;
    let reference: SecretReference = raw
        .parse()
        .map_err(|source| JournalLeaseBootError::SecretReference { role, source })?;
    let seed = read_reference(role, &reference, env, fs)?;
    let key = XKey::from_seed(seed.as_str()).map_err(|_| JournalLeaseBootError::NotAPrivateCurveSeed { role })?;
    key.seal(&[], &XKey::new())
        .map_err(|_| JournalLeaseBootError::NotAPrivateCurveSeed { role })?;
    Ok(key)
}

fn read_reference(
    role: &'static str,
    reference: &SecretReference,
    env: &impl ReadEnv,
    fs: &impl ReadFile,
) -> Result<SecretString, JournalLeaseBootError> {
    let raw = match reference {
        SecretReference::Env(variable) => env.var(variable.as_str()).map_err(|error| match error {
            VarError::NotPresent => JournalLeaseBootError::XkeySeedUnset {
                role,
                variable: variable.to_string(),
            },
            VarError::NotUnicode(_) => JournalLeaseBootError::XkeySeedNotUnicode {
                role,
                variable: variable.to_string(),
            },
        })?,
        SecretReference::File(path) => {
            fs.read_to_string(path)
                .map_err(|source| JournalLeaseBootError::XkeySeedUnreadable {
                    role,
                    path: path.display().to_string(),
                    source,
                })?
        }
    };
    SecretString::new(raw.trim()).map_err(|_| JournalLeaseBootError::XkeySeedEmpty {
        role,
        reference: reference.clone(),
    })
}
