use std::collections::BTreeMap;
use std::{fmt, str::FromStr};

use serde::Deserialize;
use serde_json::Value;
use trogon_sandbox_contract::TenantId;

use super::{valid_env, valid_word};
use crate::provider_error::ProviderError;

type Grants = BTreeMap<TenantId, BTreeMap<String, Profile>>;

/// Operator grants indexed first by tenant and then by the profile name a lease may select.
#[derive(Clone, Default, Deserialize)]
#[serde(try_from = "Grants")]
pub struct TenantProfiles(Grants);

impl fmt::Debug for TenantProfiles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TenantProfiles")
            .field("tenants", &self.0.len())
            .finish_non_exhaustive()
    }
}

impl FromStr for TenantProfiles {
    type Err = &'static str;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        serde_json::from_str(input).map_err(|_| "invalid Virtax tenant profiles")
    }
}

impl TryFrom<Grants> for TenantProfiles {
    type Error = &'static str;

    fn try_from(grants: Grants) -> Result<Self, Self::Error> {
        for tenant in grants.values() {
            for (name, profile) in tenant {
                if !valid_word(name) || !profile.valid() {
                    return Err("invalid Virtax profile");
                }
            }
        }
        Ok(Self(grants))
    }
}

impl TenantProfiles {
    pub(super) fn resolve(&self, tenant: &TenantId, name: Option<&str>) -> Result<Profile, ProviderError> {
        let Some(name) = name else {
            return Ok(Profile::default());
        };
        self.0
            .get(tenant)
            .and_then(|profiles| profiles.get(name))
            .cloned()
            .ok_or(
                trogon_sandbox_protocol::NativeOptionsError::new("Virtax profile is not granted to this tenant").into(),
            )
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Profile {
    pub(crate) credentials: Option<String>,
    pub(crate) username: Option<String>,
    pub(crate) password_ref: Option<String>,
    pub(crate) on: Option<String>,
    pub(crate) services: Vec<String>,
    pub(crate) config: BTreeMap<String, Value>,
    pub(crate) blocks: Vec<String>,
    pub(crate) nets: Vec<String>,
    pub(crate) known_as: Vec<String>,
    pub(crate) egress: Vec<String>,
    pub(crate) env_secret: BTreeMap<String, String>,
    pub(crate) env_from: Vec<String>,
    pub(crate) files: Vec<String>,
}

fn secret_ref(word: &str) -> bool {
    word.split_once('/')
        .is_some_and(|(store, name)| valid_word(store) && valid_word(name))
}

fn pair(word: &str) -> Option<(&str, &str)> {
    word.split_once('=')
        .filter(|(key, value)| valid_word(key) && valid_word(value))
}

impl Profile {
    fn valid(&self) -> bool {
        let valid_credentials = match (&self.credentials, &self.username, &self.password_ref) {
            (None, None, None) => true,
            (Some(id), None, None) => valid_word(id),
            (None, Some(user), Some(reference)) => valid_word(user) && secret_ref(reference),
            _ => false,
        };
        valid_credentials
            && self.on.as_deref().is_none_or(valid_word)
            && self.services.iter().all(|name| valid_word(name) && !name.contains('='))
            && self.config.keys().all(|name| self.services.contains(name))
            && self
                .blocks
                .iter()
                .chain(&self.nets)
                .all(|device| pair(device).is_some())
            && self.known_as.iter().chain(&self.egress).all(|entry| {
                pair(entry).is_some_and(|(net, _)| {
                    self.nets
                        .iter()
                        .any(|device| pair(device).is_some_and(|(name, _)| name == net))
                })
            })
            && valid_env(&self.env_secret)
            && self.env_secret.values().all(|reference| secret_ref(reference))
            && self.env_from.iter().all(|store| valid_word(store))
            && self
                .files
                .iter()
                .all(|file| pair(file).is_some_and(|(path, reference)| path.starts_with('/') && secret_ref(reference)))
    }
}
