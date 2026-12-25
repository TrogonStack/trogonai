use std::io;
use std::path::PathBuf;

use trogon_std::EmptySecretError;

pub const MAX_OPENBAO_CA_BUNDLE_BYTES: usize = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum OpenBaoSecretStoreConfigError {
    #[error("invalid OpenBao address: {0}")]
    InvalidAddress(#[source] url::ParseError),
    #[error("OpenBao address must not carry a query or fragment")]
    AddressQueryOrFragment,
    #[error("OpenBao address must use https unless plaintext transport is allowed")]
    PlaintextAddress,
    #[error("invalid OpenBao token: {0}")]
    EmptyToken(#[source] EmptySecretError),
    #[error("OpenBao CA bundle {} could not be read", path.display())]
    CaBundleUnreadable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("OpenBao CA bundle is empty")]
    EmptyCaBundle,
    #[error("OpenBao CA bundle exceeds {MAX_OPENBAO_CA_BUNDLE_BYTES} bytes")]
    CaBundleTooLarge,
    #[error("invalid OpenBao CA bundle: {0}")]
    InvalidCaBundle(#[source] reqwest::Error),
    #[error("failed to build OpenBao HTTP client: {0}")]
    HttpClient(#[source] reqwest::Error),
}
