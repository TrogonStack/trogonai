//! The environment a lease's egress proxy hands to a command started after a runtime binding.
//!
//! A runtime binding (see `trogon-sandbox-egress-proxy`) masks a secret behind a sentinel. A process only uses the
//! sentinel if it finds it in its environment, so the worker that starts a command asks the lease's proxy for the
//! current bindings and layers them under the command's own environment. Only sentinels travel on this channel:
//! [`RuntimeEnvironment`] is built from `&Sentinel`, and decoding refuses any value that is not sentinel-shaped, so a
//! real value cannot be put on it nor accepted from it. A process that is already running keeps the environment it
//! started with and never sees a binding made later.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use trogon_sandbox_contract::{EnvVarName, LeaseId};

use crate::Sentinel;
use crate::subjects::egress_runtime_environment;

/// Why a runtime environment could not be built, decoded or fetched.
#[derive(Debug, Error)]
pub enum RuntimeEnvironmentError {
    #[error("runtime environment variable name is invalid: {0}")]
    Variable(#[from] trogon_sandbox_contract::EnvVarNameError),
    #[error("runtime environment value for `{variable}` is not a sentinel")]
    NotASentinel { variable: String },
    #[error("runtime environment payload is malformed")]
    Malformed,
    #[error("runtime environment request failed: {0}")]
    Request(String),
}

#[derive(Serialize, Deserialize)]
struct Wire {
    env: Vec<(String, String)>,
}

/// Variable and sentinel pairs, validated on the way in and on the way out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeEnvironment {
    entries: Vec<(EnvVarName, Sentinel)>,
}

impl RuntimeEnvironment {
    pub fn new<'a>(entries: impl IntoIterator<Item = (EnvVarName, &'a Sentinel)>) -> Self {
        Self {
            entries: entries
                .into_iter()
                .map(|(variable, sentinel)| (variable, sentinel.clone()))
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn encode(&self) -> Vec<u8> {
        let wire = Wire {
            env: self
                .entries
                .iter()
                .map(|(variable, sentinel)| (variable.as_str().to_owned(), sentinel.as_str().to_owned()))
                .collect(),
        };
        serde_json::to_vec(&wire).unwrap_or_default()
    }

    /// Accepts the payload only when every variable is a valid name and every value is sentinel-shaped.
    pub fn decode(payload: &[u8]) -> Result<Self, RuntimeEnvironmentError> {
        let wire: Wire = serde_json::from_slice(payload).map_err(|_| RuntimeEnvironmentError::Malformed)?;
        let mut entries = Vec::with_capacity(wire.env.len());
        for (variable, value) in wire.env {
            let name = EnvVarName::new(variable.clone())?;
            let sentinel = Sentinel::restore(value).ok_or(RuntimeEnvironmentError::NotASentinel { variable })?;
            entries.push((name, sentinel));
        }
        Ok(Self { entries })
    }

    /// The pairs as process environment entries.
    pub fn into_env(self) -> Vec<(String, String)> {
        self.entries
            .into_iter()
            .map(|(variable, sentinel)| (variable.as_str().to_owned(), sentinel.as_str().to_owned()))
            .collect()
    }
}

/// Asks the lease's egress proxy for its runtime environment. No responder (a lease without runtime bindings)
/// means an empty environment; any other failure is an error.
pub async fn fetch_runtime_environment(
    client: &async_nats::Client,
    lease: &LeaseId,
    timeout: Duration,
) -> Result<RuntimeEnvironment, RuntimeEnvironmentError> {
    let request = client.request(egress_runtime_environment(lease), bytes::Bytes::new());
    match tokio::time::timeout(timeout, request).await {
        Err(_) => Err(RuntimeEnvironmentError::Request("timed out".to_owned())),
        Ok(Err(error)) if error.kind() == async_nats::RequestErrorKind::NoResponders => {
            Ok(RuntimeEnvironment::default())
        }
        Ok(Err(error)) => Err(RuntimeEnvironmentError::Request(error.to_string())),
        Ok(Ok(message)) => RuntimeEnvironment::decode(&message.payload),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RealValue;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn round_trips_sentinels_and_never_carries_the_real_value() -> TestResult {
        let real = RealValue::new("sk-live-super-secret-value-0123456789".to_owned());
        let sentinel = Sentinel::mint(&real);
        let environment = RuntimeEnvironment::new([(EnvVarName::new("OPENAI_API_KEY")?, &sentinel)]);
        let payload = environment.encode();
        assert!(!String::from_utf8_lossy(&payload).contains(real.expose()));
        let decoded = RuntimeEnvironment::decode(&payload)?;
        assert_eq!(
            decoded.into_env(),
            vec![("OPENAI_API_KEY".to_owned(), sentinel.as_str().to_owned())]
        );
        Ok(())
    }

    #[test]
    fn decode_rejects_a_value_that_is_not_a_sentinel() {
        let payload = br#"{"env":[["TOKEN","sk-live-real-looking-value"]]}"#;
        assert!(matches!(
            RuntimeEnvironment::decode(payload),
            Err(RuntimeEnvironmentError::NotASentinel { .. })
        ));
    }

    #[test]
    fn decode_rejects_bad_names_and_garbage() {
        let bad_name = br#"{"env":[["1 BAD","fake_value_abc"]]}"#;
        assert!(matches!(
            RuntimeEnvironment::decode(bad_name),
            Err(RuntimeEnvironmentError::Variable(_))
        ));
        assert!(matches!(
            RuntimeEnvironment::decode(b"not json"),
            Err(RuntimeEnvironmentError::Malformed)
        ));
    }

    #[test]
    fn empty_environment_round_trips() -> TestResult {
        let decoded = RuntimeEnvironment::decode(&RuntimeEnvironment::default().encode())?;
        assert!(decoded.is_empty());
        Ok(())
    }
}
