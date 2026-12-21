use std::fmt;
use std::sync::Arc;

use trogon_credential_domain::{CredentialOwnerId, CredentialStatus, CredentialVersion};

use super::constants::MAX_TOKEN_SET_ID_LEN;
pub(crate) use super::constants::{STAGED_SEGMENT, TOKEN_SET_COLLECTION_SEGMENT, TOKEN_SET_ROOT_SEGMENT};

/// The exact opaque id that occupies a token-set path's final segment.
///
/// A live set uses its `SecretRef` and a staged set uses its authorization
/// attempt id. The value is never re-derived or interpreted. Validation keeps
/// it to one OpenBao path segment, because OpenBao decodes percent escapes
/// before routing and an encoded slash would split the path.
#[derive(Clone, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TokenSetId(Arc<str>);

impl TokenSetId {
    pub fn new(value: impl AsRef<str>) -> Result<Self, TokenSetIdError> {
        let value = value.as_ref();
        let char_count = value.chars().count();
        if char_count == 0 {
            return Err(TokenSetIdError::Empty);
        }
        if char_count > MAX_TOKEN_SET_ID_LEN {
            return Err(TokenSetIdError::TooLong(char_count));
        }
        if matches!(value, "." | "..") {
            return Err(TokenSetIdError::DotSegment);
        }
        for ch in value.chars() {
            if !is_token_set_id_char(ch) {
                return Err(TokenSetIdError::InvalidCharacter(ch));
            }
        }
        Ok(Self(Arc::from(value)))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for TokenSetId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("TokenSetId").field(&self.as_str()).finish()
    }
}

impl fmt::Display for TokenSetId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

fn is_token_set_id_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.' | '_' | '~' | ':')
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TokenSetIdError {
    #[error("token-set id must not be empty")]
    Empty,
    #[error("token-set id contains invalid character '{0}'")]
    InvalidCharacter(char),
    #[error("token-set id exceeds maximum length: {0}")]
    TooLong(usize),
    #[error("token-set id must not be a dot path segment")]
    DotSegment,
}

/// Addresses one ADR 0095 token-set envelope exactly.
///
/// The locator owns the owner and the opaque id, so a caller cannot substitute
/// a legacy `credentials/{uuid}` path for a token-set operation. Reads, CAS and
/// destroy take the same locator, which keeps every operation on the path the
/// create wrote.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum TokenSetLocator {
    Live {
        owner_id: CredentialOwnerId,
        secret_ref: TokenSetId,
    },
    Staged {
        owner_id: CredentialOwnerId,
        attempt_id: TokenSetId,
    },
}

impl TokenSetLocator {
    pub fn live(owner_id: CredentialOwnerId, secret_ref: TokenSetId) -> Self {
        Self::Live { owner_id, secret_ref }
    }

    pub fn staged(owner_id: CredentialOwnerId, attempt_id: TokenSetId) -> Self {
        Self::Staged { owner_id, attempt_id }
    }

    pub fn owner_id(&self) -> &CredentialOwnerId {
        match self {
            Self::Live { owner_id, .. } | Self::Staged { owner_id, .. } => owner_id,
        }
    }

    pub fn id(&self) -> &TokenSetId {
        match self {
            Self::Live { secret_ref, .. } => secret_ref,
            Self::Staged { attempt_id, .. } => attempt_id,
        }
    }

    /// The create policy ADR 0095 requires for this exact path.
    pub fn create_policy(&self) -> TokenSetCreatePolicy {
        match self {
            Self::Live { .. } => TokenSetCreatePolicy::Live,
            Self::Staged { .. } => TokenSetCreatePolicy::Staged,
        }
    }

    /// Path segments below the OpenBao mount, before transport encoding.
    pub fn segments(&self) -> Vec<String> {
        match self {
            Self::Live { owner_id, secret_ref } => vec![
                TOKEN_SET_ROOT_SEGMENT.to_owned(),
                owner_id.as_str().to_owned(),
                TOKEN_SET_COLLECTION_SEGMENT.to_owned(),
                secret_ref.as_str().to_owned(),
            ],
            Self::Staged { owner_id, attempt_id } => vec![
                TOKEN_SET_ROOT_SEGMENT.to_owned(),
                owner_id.as_str().to_owned(),
                TOKEN_SET_COLLECTION_SEGMENT.to_owned(),
                STAGED_SEGMENT.to_owned(),
                attempt_id.as_str().to_owned(),
            ],
        }
    }
}

impl fmt::Display for TokenSetLocator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.segments().join("/"))
    }
}

/// Which ADR 0095 envelope a create is establishing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TokenSetCreatePolicy {
    /// `options.cas = 0` and `max_versions = 1` (Decision 12).
    Staged,
    /// `options.cas = 0`, `cas_required = true`, `max_versions = 2`
    /// (Decisions 1 and 6).
    Live,
}

impl TokenSetCreatePolicy {
    pub fn cas_required(self) -> bool {
        matches!(self, Self::Live)
    }

    pub fn max_versions(self) -> u64 {
        match self {
            Self::Staged => 1,
            Self::Live => 2,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Staged => "staged",
            Self::Live => "live",
        }
    }
}

impl fmt::Display for TokenSetCreatePolicy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One exact version of a token-set envelope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TokenSetRef {
    locator: TokenSetLocator,
    version: CredentialVersion,
}

impl TokenSetRef {
    pub fn new(locator: TokenSetLocator, version: CredentialVersion) -> Self {
        Self { locator, version }
    }

    pub fn locator(&self) -> &TokenSetLocator {
        &self.locator
    }

    pub fn version(&self) -> CredentialVersion {
        self.version
    }
}

impl fmt::Display for TokenSetRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}@{}", self.locator, self.version.get())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TokenSetCreateError {
    #[error("the token set already exists")]
    AlreadyExists,
    #[error("the token-set metadata does not satisfy the {policy} storage policy")]
    StoragePolicy { policy: TokenSetCreatePolicy },
    #[error("the secret store is unavailable")]
    Unavailable,
    #[error("the secret store did not confirm the create")]
    OutcomeUnknown,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TokenSetStoreError {
    #[error("token set not found: {token_set}")]
    Missing { token_set: TokenSetRef },
    #[error("token-set version not found: {token_set}")]
    VersionMissing { token_set: TokenSetRef },
    #[error("token set is not readable: {token_set} is {status}")]
    Unreadable {
        token_set: TokenSetRef,
        status: CredentialStatus,
    },
    #[error("secret store error: {message}")]
    BackendUnavailable { message: String },
}

#[cfg(test)]
mod tests;
