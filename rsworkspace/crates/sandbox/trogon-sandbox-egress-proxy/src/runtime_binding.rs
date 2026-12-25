//! Masked bindings added to a lease that is already running.
//!
//! A `Mask` binding normally exists from the start of the lease: it comes in
//! the sandbox spec, the worker loads its value through the credential broker,
//! and the registry the proxy holds is fixed from then on. [`RuntimeBindings`]
//! adds one later. The caller hands it the real value, it registers the value
//! in the registry the proxy already serves from, and it returns the sentinel
//! the sandbox sees. The real value stays in the proxy. The sentinel is not
//! secret: it is what a process started afterwards gets in its environment
//! ([`RuntimeBindings::environment`]).
//!
//! # Idempotency
//!
//! Every bind carries a key. A repeat of a key returns the binding the first
//! call made, whatever else the repeat says, and registers nothing twice. A
//! repeat that names another variable or secret than the first is refused,
//! because it would otherwise be answered with a binding for something else.
//!
//! # Scope
//!
//! A runtime binding injects only at the hosts [`RuntimeBindings`] was built
//! with. The caller of a bind cannot widen them: the hosts are the lease
//! owner's decision, not the requester's. A runtime binding lives in the
//! registry under `vault.<variable>`, and a name that the lease already holds
//! from its spec is never overwritten.
//!
//! A connection or request in flight keeps the registry it started with, so a
//! binding applies from the next connection or request on.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Mutex, PoisonError};

use trogon_sandbox_contract::{EnvVarName, EnvVarNameError, InjectHosts, SecretName, SecretNameError};
use trogon_sandbox_protocol::{RealValue, Sentinel};

use crate::secret_substitution::SecretSubstitution;

mod constants;
use constants::{MAX_RUNTIME_BINDINGS, NAME_PREFIX};

/// Why a runtime bind was refused.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RuntimeBindError {
    #[error("variable name cannot name a binding: {0}")]
    InvalidName(#[from] SecretNameError),
    #[error("variable name is not a valid environment variable name: {0}")]
    InvalidVariable(#[from] EnvVarNameError),
    #[error("the value to bind is empty")]
    EmptyValue,
    #[error("the idempotency key was used for a different variable or secret")]
    KeyReused,
    #[error("the lease already holds a binding of this name that it did not add at runtime")]
    NameTaken,
    #[error("the lease holds the most runtime bindings it takes")]
    TooMany,
}

/// A binding added at runtime. Holds no secret value.
#[derive(Clone, PartialEq, Eq)]
pub struct RuntimeBinding {
    variable: String,
    name: SecretName,
    sentinel: Sentinel,
}

impl RuntimeBinding {
    /// The environment variable the sandbox reads.
    pub fn variable(&self) -> &str {
        &self.variable
    }

    /// The registry name the proxy knows the binding by.
    pub fn name(&self) -> &SecretName {
        &self.name
    }

    /// What the sandbox sees in place of the value.
    pub fn sentinel(&self) -> &Sentinel {
        &self.sentinel
    }
}

impl fmt::Debug for RuntimeBinding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RuntimeBinding")
            .field("variable", &self.variable)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

struct Recorded {
    secret: String,
    binding: RuntimeBinding,
}

#[derive(Default)]
struct State {
    by_key: HashMap<String, Recorded>,
    variables: BTreeMap<String, SecretName>,
}

/// Adds `Mask` bindings to the registry a [`SecretSubstitution`] serves from.
pub struct RuntimeBindings {
    substitution: SecretSubstitution,
    inject_hosts: InjectHosts,
    state: Mutex<State>,
}

impl RuntimeBindings {
    /// Binds into the registry behind `substitution`, injecting at
    /// `inject_hosts` only.
    pub fn new(substitution: SecretSubstitution, inject_hosts: InjectHosts) -> Self {
        Self {
            substitution,
            inject_hosts,
            state: Mutex::new(State::default()),
        }
    }

    /// The binding `key` already made, when it made one for this variable and
    /// secret. A caller that finds one need not read the value again.
    pub fn existing(
        &self,
        key: &str,
        variable: &str,
        secret: &str,
    ) -> Result<Option<RuntimeBinding>, RuntimeBindError> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match state.by_key.get(key) {
            None => Ok(None),
            Some(recorded) if recorded.binding.variable == variable && recorded.secret == secret => {
                Ok(Some(recorded.binding.clone()))
            }
            Some(_) => Err(RuntimeBindError::KeyReused),
        }
    }

    /// Binds `real` to `variable` under `key`.
    ///
    /// `secret` names where the value came from. It is kept only to refuse a
    /// repeat of `key` that means something else.
    pub fn bind(
        &self,
        key: &str,
        variable: &str,
        secret: &str,
        real: RealValue,
    ) -> Result<RuntimeBinding, RuntimeBindError> {
        if let Some(binding) = self.existing(key, variable, secret)? {
            return Ok(binding);
        }
        if real.expose().is_empty() {
            return Err(RuntimeBindError::EmptyValue);
        }
        EnvVarName::new(variable)?;
        let name = SecretName::new(format!("{NAME_PREFIX}{variable}"))?;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(recorded) = state.by_key.get(key) {
            // A concurrent bind of the same key won while the value was read.
            return if recorded.binding.variable == variable && recorded.secret == secret {
                Ok(recorded.binding.clone())
            } else {
                Err(RuntimeBindError::KeyReused)
            };
        }
        if state.by_key.len() >= MAX_RUNTIME_BINDINGS {
            return Err(RuntimeBindError::TooMany);
        }
        if self.substitution.sentinel_for(&name).is_some() && !state.variables.contains_key(variable) {
            return Err(RuntimeBindError::NameTaken);
        }
        let sentinel = self
            .substitution
            .register_binding(name.clone(), real, self.inject_hosts.clone());
        let binding = RuntimeBinding {
            variable: variable.to_owned(),
            name: name.clone(),
            sentinel,
        };
        state.variables.insert(variable.to_owned(), name);
        state.by_key.insert(
            key.to_owned(),
            Recorded {
                secret: secret.to_owned(),
                binding: binding.clone(),
            },
        );
        Ok(binding)
    }

    /// The variable and sentinel of every binding added so far: the
    /// environment a process started now should get. A process already running
    /// keeps the environment it was started with.
    pub fn environment(&self) -> Vec<(String, Sentinel)> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .variables
            .iter()
            .filter_map(|(variable, name)| {
                self.substitution
                    .sentinel_for(name)
                    .map(|sentinel| (variable.clone(), sentinel))
            })
            .collect()
    }
}

impl fmt::Debug for RuntimeBindings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("RuntimeBindings").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
