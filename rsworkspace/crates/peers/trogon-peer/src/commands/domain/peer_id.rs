use std::fmt;

use sha2::{Digest, Sha256};
use trogonai_proto::peers::v1alpha1::PeerIdentityVersion;

use super::{InstallationId, NativeSessionId, TrustedPeerOwner};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerId(String);

impl PeerId {
    /// The rule `derive` applies.
    pub const IDENTITY_VERSION: PeerIdentityVersion = PeerIdentityVersion::PEER_IDENTITY_VERSION_V1;

    pub fn parse(value: impl Into<String>) -> Result<Self, super::PeerValueError> {
        let value = value.into();
        if value.len() != 64
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(super::PeerValueError::InvalidPeerId);
        }
        Ok(Self(value))
    }

    pub(crate) fn derive(
        owner: &TrustedPeerOwner,
        installation: &InstallationId,
        native_session: &NativeSessionId,
    ) -> Self {
        let mut digest = Sha256::new();
        for value in [
            "trogon/peers/enrollment/v1",
            owner.tenant().as_str(),
            owner.caller().as_str(),
            installation.as_str(),
            native_session.as_str(),
        ] {
            digest.update((value.len() as u32).to_be_bytes());
            digest.update(value.as_bytes());
        }
        Self(hex::encode(digest.finalize()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}
