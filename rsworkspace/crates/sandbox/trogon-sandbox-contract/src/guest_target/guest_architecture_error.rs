/// The text names no guest architecture a worker can advertise.
#[derive(Debug, Clone, Eq, PartialEq, thiserror::Error)]
#[error("unknown guest architecture {0:?}, expected arm64 or amd64")]
pub struct GuestArchitectureError(pub String);
