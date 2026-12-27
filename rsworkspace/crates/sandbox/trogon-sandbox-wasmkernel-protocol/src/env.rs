use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::EnvVarName;

use crate::EnvError;

/// The variables a command runs with, added to the guest account's own. No value holds a NUL byte. `Debug` shows how
/// many there are and never a value.
#[derive(Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "BTreeMap<EnvVarName, String>", into = "BTreeMap<EnvVarName, String>")]
pub struct Env(BTreeMap<EnvVarName, String>);

impl Env {
    pub fn new(vars: BTreeMap<EnvVarName, String>) -> Result<Self, EnvError> {
        match vars.iter().find(|(_, value)| value.contains('\0')) {
            Some((name, _)) => Err(EnvError::Nul(name.clone())),
            None => Ok(Self(vars)),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&EnvVarName, &str)> {
        self.0.iter().map(|(name, value)| (name, value.as_str()))
    }
}

impl TryFrom<BTreeMap<EnvVarName, String>> for Env {
    type Error = EnvError;

    fn try_from(vars: BTreeMap<EnvVarName, String>) -> Result<Self, Self::Error> {
        Self::new(vars)
    }
}

impl From<Env> for BTreeMap<EnvVarName, String> {
    fn from(env: Env) -> Self {
        env.0
    }
}

impl fmt::Debug for Env {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Env({} variables)", self.0.len())
    }
}
