mod broker_route;
mod client;
mod config;
mod error;
mod request_digest;
mod sealed_reply;

pub use broker_route::{BrokerMethod, BrokerRoute, BrokerRouteError};
pub use client::{AcquisitionOutcome, BrokerAcquisitionClient};
pub use config::{BrokerAcquisitionConfig, BrokerServiceXkey, BrokerServiceXkeyError, ExecutorXkey, ExecutorXkeyError};
pub use error::{AcquisitionClientError, ExpectedAcquisitionError, SealedCredentialError};
pub use request_digest::RequestDigest;
pub use sealed_reply::{CredentialMaterial, VerifiedCredential};

pub use trogonai_credential_broker_proto::v1alpha1::AcquireCredentialRequest;
