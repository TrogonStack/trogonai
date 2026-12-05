mod read;
mod transport;

pub use read::{LinearIdentity, LinearReadClient, LinearReadError};
pub use transport::{LinearProviderTransport, ProviderHttpResponse};

/// The reviewed minimal identity query for the initial Linear profile.
pub const LINEAR_IDENTITY_QUERY: &str = "query ConnectorIdentity { viewer { id organization { id } } }";
