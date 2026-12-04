//! Where an upgrade notice links for release notes or commit changes.

use std::fmt;

use trogonai_harness_types::Channel;

use crate::revision::{InvalidRevisionError, MIN_REVISION_BYTES, UNSTAMPED, is_valid_revision};
use crate::version::{is_valid_version, normalize_version};

mod constants;
use constants::GITHUB_REPO;

/// What an upgrade notice calls the link beside its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Release notes for a stable build.
    Notes,
    /// Commits since the running build for a dev build.
    Changes,
}

/// Where an upgrade notice should link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    /// A published release on the stable channel.
    Stable {
        /// The version text the caller supplied.
        version: String,
    },
    /// A build cut from the trunk.
    Dev {
        /// The version label the build carries.
        version: String,
        /// The revision that was running, when it is known.
        previous_revision: Option<String>,
        /// The revision being offered.
        revision: String,
    },
}

impl Destination {
    /// What kind of link this destination renders.
    #[must_use]
    pub const fn kind(&self) -> Kind {
        match self {
            Self::Stable { .. } => Kind::Notes,
            Self::Dev { .. } => Kind::Changes,
        }
    }

    /// The channel this destination belongs to.
    #[must_use]
    pub const fn channel(&self) -> Channel {
        match self {
            Self::Stable { .. } => Channel::Stable,
            Self::Dev { .. } => Channel::Dev,
        }
    }

    /// Writes the URL this destination opens.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidRevisionError`] when a dev destination names a revision the runtime
    /// does not accept.
    pub fn write_url(&self, out: &mut impl fmt::Write) -> Result<(), InvalidRevisionError> {
        match self {
            Self::Stable { version } => {
                if !is_valid_version(normalize_version(version)) {
                    return Err(InvalidRevisionError);
                }
                write!(out, "https://github.com/{GITHUB_REPO}/releases").map_err(|_| InvalidRevisionError)
            }
            Self::Dev {
                previous_revision,
                revision,
                ..
            } => {
                if !is_valid_revision(revision) {
                    return Err(InvalidRevisionError);
                }
                if let Some(previous) = previous_revision {
                    if !is_valid_revision(previous) {
                        return Err(InvalidRevisionError);
                    }
                    if !revisions_equal(previous, revision) {
                        write!(out, "https://github.com/{GITHUB_REPO}/compare/{previous}...{revision}")
                            .map_err(|_| InvalidRevisionError)?;
                        return Ok(());
                    }
                }
                write!(out, "https://github.com/{GITHUB_REPO}/commit/{revision}").map_err(|_| InvalidRevisionError)
            }
        }
    }

    /// Writes a parenthesized OSC 8 hyperlink whose underline covers only the
    /// label, not the parentheses around it.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidRevisionError`] when [`Self::write_url`] would.
    pub fn write_hyperlink_label(&self, out: &mut impl fmt::Write) -> Result<(), InvalidRevisionError> {
        out.write_char('(').map_err(|_| InvalidRevisionError)?;
        out.write_str("\x1b]8;;").map_err(|_| InvalidRevisionError)?;
        self.write_url(out)?;
        out.write_str("\x1b\\\x1b[4m").map_err(|_| InvalidRevisionError)?;
        write_label(self.kind(), out).map_err(|_| InvalidRevisionError)?;
        out.write_str("\x1b[24m\x1b]8;;\x1b\\)")
            .map_err(|_| InvalidRevisionError)
    }
}

/// Whether an upgrade notice should link anywhere for this build identity.
#[must_use]
pub fn destination(channel: Channel, version: &str, previous_revision: &str, revision: &str) -> Option<Destination> {
    match channel {
        Channel::Stable => {
            if is_valid_version(normalize_version(version)) {
                Some(Destination::Stable {
                    version: version.to_owned(),
                })
            } else {
                None
            }
        }
        Channel::Dev => {
            if !is_valid_revision(revision) {
                return None;
            }
            Some(Destination::Dev {
                version: version.to_owned(),
                previous_revision: if is_valid_revision(previous_revision) {
                    Some(previous_revision.to_owned())
                } else {
                    None
                },
                revision: revision.to_owned(),
            })
        }
    }
}

/// Writes the short label beside an upgrade link.
pub fn write_label(kind: Kind, out: &mut impl fmt::Write) -> fmt::Result {
    out.write_str(match kind {
        Kind::Notes => "notes",
        Kind::Changes => "changes",
    })
}

/// Whether two revision strings name the same commit by their common prefix.
fn revisions_equal(full: &str, current: &str) -> bool {
    if current.eq_ignore_ascii_case(UNSTAMPED) {
        return false;
    }
    let common = full.len().min(current.len());
    if common < MIN_REVISION_BYTES {
        return false;
    }
    full[..common].eq_ignore_ascii_case(&current[..common])
}

#[cfg(test)]
mod tests;
