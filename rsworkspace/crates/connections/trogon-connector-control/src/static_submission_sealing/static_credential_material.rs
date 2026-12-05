use std::fmt;

/// Maximum API-key material accepted by the static submission contract.
pub const MAX_STATIC_API_KEY_BYTES: usize = 65_536;
/// Maximum Basic username material accepted by the static submission contract.
pub const MAX_BASIC_USERNAME_BYTES: usize = 4_096;
/// Maximum Basic password material accepted by the static submission contract.
pub const MAX_BASIC_PASSWORD_BYTES: usize = 4_096;

/// Borrowed static credential material.
///
/// The sealer copies these bytes into zeroizing buffers, zeroes the temporary
/// protobuf fields, and never exposes them through `Debug`.
#[derive(Clone, Copy)]
pub enum StaticCredentialMaterial<'a> {
    /// A single-value API key or personal access token.
    ApiKey(&'a [u8]),
    /// An HTTP Basic username and password.
    Basic {
        /// Basic user-id bytes.
        username: &'a [u8],
        /// Basic password bytes. The wire contract permits an empty password.
        password: &'a [u8],
    },
}

impl<'a> StaticCredentialMaterial<'a> {
    /// Borrows single-value API-key material.
    pub const fn api_key(bytes: &'a [u8]) -> Self {
        Self::ApiKey(bytes)
    }

    /// Borrows HTTP Basic material.
    pub const fn basic(username: &'a [u8], password: &'a [u8]) -> Self {
        Self::Basic { username, password }
    }

    pub(crate) fn validate(self) -> Result<(), StaticCredentialMaterialError> {
        match self {
            Self::ApiKey(bytes) if !(1..=MAX_STATIC_API_KEY_BYTES).contains(&bytes.len()) => {
                Err(StaticCredentialMaterialError::ApiKeyLength(bytes.len()))
            }
            Self::Basic { username, .. } if !(1..=MAX_BASIC_USERNAME_BYTES).contains(&username.len()) => {
                Err(StaticCredentialMaterialError::BasicUsernameLength(username.len()))
            }
            Self::Basic { password, .. } if password.len() > MAX_BASIC_PASSWORD_BYTES => {
                Err(StaticCredentialMaterialError::BasicPasswordLength(password.len()))
            }
            _ => Ok(()),
        }
    }
}

impl fmt::Debug for StaticCredentialMaterial<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ApiKey(_) => f.debug_tuple("ApiKey").field(&"<redacted>").finish(),
            Self::Basic { .. } => f
                .debug_struct("Basic")
                .field("username", &"<redacted>")
                .field("password", &"<redacted>")
                .finish(),
        }
    }
}

/// A material value outside the reviewed static submission contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StaticCredentialMaterialError {
    /// API keys must contain between 1 and 65,536 bytes.
    #[error("API-key material has invalid length {0}")]
    ApiKeyLength(usize),
    /// Basic usernames must contain between 1 and 4,096 bytes.
    #[error("Basic username has invalid length {0}")]
    BasicUsernameLength(usize),
    /// Basic passwords may contain at most 4,096 bytes.
    #[error("Basic password has invalid length {0}")]
    BasicPasswordLength(usize),
}
