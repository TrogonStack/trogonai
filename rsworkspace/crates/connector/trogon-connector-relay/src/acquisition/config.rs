use std::time::Duration;

use grpc_nats_micro::EndpointBinding;
use nkeys::XKey;
use trogon_nats::DottedNatsToken;

use super::{BrokerMethod, BrokerRoute, BrokerRouteError};

/// The broker's pinned public curve key. A reply opens only with this key as
/// the authenticated sender.
#[derive(Clone)]
pub struct BrokerServiceXkey(XKey);

impl BrokerServiceXkey {
    pub fn from_public_key(raw: &str) -> Result<Self, BrokerServiceXkeyError> {
        XKey::from_public_key(raw)
            .map(Self)
            .map_err(|_| BrokerServiceXkeyError::NotACurvePublicKey)
    }

    pub fn public_key(&self) -> String {
        self.0.public_key()
    }

    pub(crate) const fn key(&self) -> &XKey {
        &self.0
    }
}

impl std::fmt::Debug for BrokerServiceXkey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("BrokerServiceXkey").field(&self.0.public_key()).finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum BrokerServiceXkeyError {
    #[error("broker service xkey is not a curve public key")]
    NotACurvePublicKey,
}

/// The executor's registered reply xkey. Only this private key opens the
/// broker's sealed reply.
#[derive(Clone)]
pub struct ExecutorXkey(XKey);

impl ExecutorXkey {
    pub fn from_seed(seed: &str) -> Result<Self, ExecutorXkeyError> {
        XKey::from_seed(seed)
            .map(Self)
            .map_err(|_| ExecutorXkeyError::NotACurveSeed)
    }

    pub fn generate() -> Self {
        Self(XKey::new())
    }

    pub fn public_key(&self) -> String {
        self.0.public_key()
    }

    pub(crate) const fn key(&self) -> &XKey {
        &self.0
    }
}

impl std::fmt::Debug for ExecutorXkey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ExecutorXkey").field(&self.0.public_key()).finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ExecutorXkeyError {
    #[error("executor reply xkey seed is not a curve seed")]
    NotACurveSeed,
}

#[derive(Clone, Debug)]
pub struct BrokerAcquisitionConfig {
    route: BrokerRoute,
    service_xkey: BrokerServiceXkey,
    executor_xkey: ExecutorXkey,
    timeout: Duration,
    acquire_endpoint: EndpointBinding,
    get_endpoint: EndpointBinding,
}

impl BrokerAcquisitionConfig {
    pub fn new(
        route: BrokerRoute,
        service_xkey: BrokerServiceXkey,
        executor_xkey: ExecutorXkey,
        timeout: Duration,
    ) -> Result<Self, BrokerRouteError> {
        // Fail closed at construction: an invalid route or reply namespace
        // must not become a runtime fallback.
        let _: DottedNatsToken = route.inbox_prefix()?;
        let acquire_endpoint = route.endpoint(BrokerMethod::AcquireCredential)?;
        let get_endpoint = route.endpoint(BrokerMethod::GetCredentialAcquisition)?;
        Ok(Self {
            route,
            service_xkey,
            executor_xkey,
            timeout,
            acquire_endpoint,
            get_endpoint,
        })
    }

    pub const fn route(&self) -> &BrokerRoute {
        &self.route
    }

    pub const fn service_xkey(&self) -> &BrokerServiceXkey {
        &self.service_xkey
    }

    pub const fn executor_xkey(&self) -> &ExecutorXkey {
        &self.executor_xkey
    }

    pub const fn timeout(&self) -> Duration {
        self.timeout
    }

    pub(crate) const fn acquire_endpoint(&self) -> &EndpointBinding {
        &self.acquire_endpoint
    }

    pub(crate) const fn get_endpoint(&self) -> &EndpointBinding {
        &self.get_endpoint
    }
}
