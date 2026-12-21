//! Which build the runtime would install next, and whether installing it would change
//! anything.

use serde_json::Value;
use trogonai_harness_types::Channel;

use crate::revision::{InvalidRevisionError, Revision};
use crate::version::{InvalidVersionError, Version, compare_versions, is_valid_version};

mod constants;
pub use constants::{MAX_MANIFEST_BYTES, RELEASE_TAG_PREFIX};

/// A release manifest the runtime will not act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ManifestError {
    /// The manifest is larger than a release manifest is allowed to be.
    #[error("a release manifest is larger than trogonai will read")]
    TooLarge,
    /// The manifest is not an object naming a version and a commit the runtime accepts.
    #[error("a release manifest must name a version and a commit")]
    Malformed,
}

impl From<InvalidVersionError> for ManifestError {
    fn from(_: InvalidVersionError) -> Self {
        Self::Malformed
    }
}

impl From<InvalidRevisionError> for ManifestError {
    fn from(_: InvalidRevisionError) -> Self {
        Self::Malformed
    }
}

/// The build that is running now.
///
/// Every field of it comes from what the build was stamped with, which is why
/// none of them is a checked type: an unstamped or badly stamped build still
/// has to be able to ask whether an upgrade is available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrentBuild<'a> {
    /// The channel this build was taken from.
    channel: Channel,
    /// The version this build was stamped with.
    version: &'a str,
    /// The revision this build was stamped with.
    revision: &'a str,
}

impl<'a> CurrentBuild<'a> {
    /// The build stamped with these facts.
    #[must_use]
    pub const fn new(channel: Channel, version: &'a str, revision: &'a str) -> Self {
        Self {
            channel,
            version,
            revision,
        }
    }

    /// The channel this build was taken from.
    #[must_use]
    pub const fn channel(&self) -> Channel {
        self.channel
    }

    /// The version this build was stamped with.
    #[must_use]
    pub const fn version(&self) -> &str {
        self.version
    }

    /// The revision this build was stamped with.
    #[must_use]
    pub const fn revision(&self) -> &str {
        self.revision
    }
}

/// A build the runtime could install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A published release.
    Stable {
        /// The version it publishes itself as.
        version: Version,
        /// What to ask the release host for.
        artifact_ref: String,
    },
    /// A build cut from the trunk.
    Dev {
        /// The version it carries, which every dev build shares.
        version: Version,
        /// The commit it was cut from.
        revision: Revision,
        /// What to ask the release host for.
        artifact_ref: String,
    },
}

impl Target {
    /// The published release of this version.
    ///
    /// The artifact reference is the release tag, [`RELEASE_TAG_PREFIX`]
    /// followed by the version, while the version is what is compared against
    /// the running build: one of them addresses a release on a host and the
    /// other names a build, and the repository tags releases of other
    /// components too, so a version alone does not say which release is meant.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidVersionError`] when the text is not a version.
    pub fn stable(raw_version: &str) -> Result<Self, InvalidVersionError> {
        let version = Version::parse(raw_version.trim_matches([' ', '\t', '\r', '\n']))?;
        Ok(Self::Stable {
            artifact_ref: format!("{RELEASE_TAG_PREFIX}{version}"),
            version,
        })
    }

    /// The release this tag names, when it is a stable release tag.
    ///
    /// Only [`RELEASE_TAG_PREFIX`] followed directly by a version is one:
    /// nothing is trimmed and no other spelling of the version is read, so a
    /// tag of another component, or a version tagged without the component,
    /// never names a release of this one.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidVersionError`] when the tag is not a stable release tag.
    pub fn from_release_tag(tag: &str) -> Result<Self, InvalidVersionError> {
        let version = tag.strip_prefix(RELEASE_TAG_PREFIX).ok_or(InvalidVersionError)?;
        if !is_valid_version(version) {
            return Err(InvalidVersionError);
        }
        Self::stable(version)
    }

    /// The dev build this manifest names.
    ///
    /// The size is checked before the bytes are parsed, because this is a
    /// document fetched over the network and the cheapest refusal is the one
    /// that never reads it.
    ///
    /// # Errors
    ///
    /// Returns [`ManifestError`] when the manifest is too large, is not an
    /// object, or does not name both a version and a commit that runtime accepts.
    pub fn from_dev_manifest(bytes: &[u8]) -> Result<Self, ManifestError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(ManifestError::TooLarge);
        }
        let document: Value = serde_json::from_slice(bytes).map_err(|_| ManifestError::Malformed)?;
        let object = document.as_object().ok_or(ManifestError::Malformed)?;
        let raw_version = object
            .get("version")
            .and_then(Value::as_str)
            .ok_or(ManifestError::Malformed)?;
        let raw_revision = object
            .get("commit")
            .and_then(Value::as_str)
            .ok_or(ManifestError::Malformed)?;

        let version = Version::parse(raw_version)?;
        let revision = Revision::parse(raw_revision)?;
        Ok(Self::Dev {
            artifact_ref: format!("dev/{revision}"),
            version,
            revision,
        })
    }

    /// The channel this build would come from.
    #[must_use]
    pub const fn channel(&self) -> Channel {
        match self {
            Self::Stable { .. } => Channel::Stable,
            Self::Dev { .. } => Channel::Dev,
        }
    }

    /// The version this build publishes itself as.
    #[must_use]
    pub const fn version(&self) -> &Version {
        match self {
            Self::Stable { version, .. } | Self::Dev { version, .. } => version,
        }
    }

    /// The commit this build was cut from, for the channel that has one.
    #[must_use]
    pub const fn revision(&self) -> Option<&Revision> {
        match self {
            Self::Stable { .. } => None,
            Self::Dev { revision, .. } => Some(revision),
        }
    }

    /// What to ask the release host for.
    #[must_use]
    pub fn artifact_ref(&self) -> &str {
        match self {
            Self::Stable { artifact_ref, .. } | Self::Dev { artifact_ref, .. } => artifact_ref,
        }
    }

    /// Whether installing this build would change anything.
    ///
    /// Changing channel always installs, because the point of asking for the
    /// other channel is to be on it. Within a channel the question is asked of
    /// whichever fact actually moves: a stable build is newer when its version
    /// is higher, and a dev build is different when its commit is.
    #[must_use]
    pub fn should_install(&self, current: &CurrentBuild<'_>) -> bool {
        if self.channel() != current.channel() {
            return true;
        }
        match self {
            Self::Stable { version, .. } => compare_versions(version.as_str(), current.version()).is_gt(),
            Self::Dev { revision, .. } => !revision.matches_build(current.revision()),
        }
    }

    /// The one line naming this build to a person.
    #[must_use]
    pub fn display_label(&self) -> String {
        match self {
            Self::Stable { version, .. } => version.as_str().to_owned(),
            Self::Dev { revision, .. } => format!("dev {}", revision.short()),
        }
    }
}

#[cfg(test)]
mod tests;
