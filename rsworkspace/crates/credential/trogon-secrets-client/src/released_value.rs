use std::sync::Arc;
use std::time::SystemTime;

use nkeys::XKey;
use trogon_credential_domain::CredentialVersion;
use trogon_std::SecretString;
use trogonai_proto::secrets::exchange::v1alpha1::SealedAccess;
use zeroize::Zeroizing;

use super::constants::{RELEASE_HOLD_BOUND, STATIC_VERSION_TAG};
use super::release_request::StaticVersionRequirement;
use super::{InvalidReleaseResponseError, ReleaseError, ServiceXkey, UnsealError};

/// A credential value the secrets service released to this caller, opened.
///
/// The value may be held until [`ReleasedValue::hold_until`]: the earlier of
/// the service's `valid_until` and [`RELEASE_HOLD_BOUND`] after it arrived.
#[derive(Clone, Debug)]
pub struct ReleasedValue {
    value: SecretString,
    valid_until: SystemTime,
    bundle_generation: u64,
    credential_version: Option<CredentialVersion>,
    hold_until: SystemTime,
}

impl ReleasedValue {
    /// Opens `access` as sealed to `requester` by the pinned `service` xkey,
    /// as it arrived at `now`.
    pub(crate) fn open(
        access: SealedAccess,
        requester: &XKey,
        service: &ServiceXkey,
        now: SystemTime,
    ) -> Result<Self, ReleaseError> {
        Self::open_with_requirement(access, requester, service, now, None)
    }

    pub(crate) fn open_static_version(
        access: SealedAccess,
        requester: &XKey,
        service: &ServiceXkey,
        now: SystemTime,
        requirement: StaticVersionRequirement,
    ) -> Result<Self, ReleaseError> {
        Self::open_with_requirement(access, requester, service, now, Some(requirement))
    }

    fn open_with_requirement(
        access: SealedAccess,
        requester: &XKey,
        service: &ServiceXkey,
        now: SystemTime,
        requirement: Option<StaticVersionRequirement>,
    ) -> Result<Self, ReleaseError> {
        if access.delivery_profile.is_some() {
            return Err(InvalidReleaseResponseError::UnsupportedDeliveryProfile.into());
        }
        if access.xkey_sealed_value.is_empty() {
            return Err(InvalidReleaseResponseError::EmptySealedValue.into());
        }
        let valid_until = access
            .valid_until
            .into_option()
            .ok_or(InvalidReleaseResponseError::MissingValidUntil)?;
        if valid_until.seconds <= 0 {
            return Err(InvalidReleaseResponseError::ValidUntilNotPositive.into());
        }
        let valid_until = SystemTime::try_from(valid_until).map_err(InvalidReleaseResponseError::ValidUntil)?;
        if valid_until <= now {
            return Err(ReleaseError::Expired);
        }
        let opened = Zeroizing::new(
            requester
                .open(&access.xkey_sealed_value, service.key())
                .map_err(|error| UnsealError::NotOpened(Arc::new(error)))?,
        );
        let (value, credential_version) = match requirement {
            Some(requirement) => {
                if access.bundle_generation != 0 {
                    return Err(InvalidReleaseResponseError::UnexpectedStaticVersionAttestation.into());
                }
                let (value, version) = parse_static_version(&opened)?;
                if requirement.expected.is_some_and(|expected| expected != version) {
                    return Err(InvalidReleaseResponseError::StaticVersionMismatch.into());
                }
                (value, Some(version))
            }
            None => (std::str::from_utf8(&opened).map_err(|_| UnsealError::NotUtf8)?, None),
        };
        let value = SecretString::new(value).map_err(|_| UnsealError::Empty)?;
        let hold_until = now
            .checked_add(RELEASE_HOLD_BOUND)
            .map_or(valid_until, |bound| bound.min(valid_until));
        Ok(Self {
            value,
            valid_until,
            bundle_generation: access.bundle_generation,
            credential_version,
            hold_until,
        })
    }

    pub fn value(&self) -> &SecretString {
        &self.value
    }

    /// When the secrets service said the value stops being valid.
    pub const fn valid_until(&self) -> SystemTime {
        self.valid_until
    }

    /// The committed generation the value came from; zero for a kind that
    /// has no generation.
    pub const fn bundle_generation(&self) -> u64 {
        self.bundle_generation
    }

    /// The static credential version authenticated with the released value.
    pub const fn credential_version(&self) -> Option<CredentialVersion> {
        self.credential_version
    }

    /// The last moment the value may be held.
    pub const fn hold_until(&self) -> SystemTime {
        self.hold_until
    }

    /// Whether the value may still be used at `now`.
    pub fn is_held_at(&self, now: SystemTime) -> bool {
        now < self.hold_until
    }
}

fn parse_static_version(opened: &[u8]) -> Result<(&str, CredentialVersion), UnsealError> {
    let frame = opened
        .strip_prefix(STATIC_VERSION_TAG)
        .ok_or(UnsealError::StaticVersionFrame)?;
    let (version, value) = frame.split_at_checked(8).ok_or(UnsealError::StaticVersionFrame)?;
    let version = <[u8; 8]>::try_from(version).map_err(|_| UnsealError::StaticVersionFrame)?;
    let version = CredentialVersion::new(u64::from_be_bytes(version)).map_err(|_| UnsealError::StaticVersionFrame)?;
    let value = std::str::from_utf8(value).map_err(|_| UnsealError::NotUtf8)?;
    Ok((value, version))
}

#[cfg(test)]
mod tests;
