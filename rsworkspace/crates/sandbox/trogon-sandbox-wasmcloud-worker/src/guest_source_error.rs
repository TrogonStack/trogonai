use std::error::Error;

/// Why a guest component could not be fetched.
#[derive(Debug, thiserror::Error)]
pub enum GuestSourceError {
    #[error(transparent)]
    RegistryPolicy(#[from] crate::SpecAdmissionError),
    /// The registry pull failed, was refused, or exceeded its bounds.
    #[error("could not pull the guest image: {0}")]
    Pull(#[source] Box<dyn Error + Send + Sync>),
}
