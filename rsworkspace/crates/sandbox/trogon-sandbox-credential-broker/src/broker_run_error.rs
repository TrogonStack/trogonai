use crate::{BrokerSetupError, ServiceError};

/// The broker could not start serving.
#[derive(Debug, thiserror::Error)]
pub enum BrokerRunError {
    #[error("could not connect to NATS")]
    Connect(#[from] async_nats::ConnectError),
    #[error(transparent)]
    Setup(#[from] BrokerSetupError),
    #[error(transparent)]
    Service(#[from] ServiceError),
    #[error("the broker SPIFFE ID is not a usable JWT audience")]
    Audience(#[source] trogon_workload_identity::JwtVerifierError),
    #[error("a grant registration scope is invalid")]
    Registration(#[source] trogon_workload_registration::RegistrationError),
    #[error("grant registration {tenant}/{project} is configured more than once; give each scope one recovery fence")]
    DuplicateGrantRegistration { tenant: String, project: String },
}
