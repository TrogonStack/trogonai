//! Owned GitHub releases and isolated loopback upgrade fixtures.

use std::fmt;

mod constants;
pub use constants::{BASE_URL_ENV, CDN_BASE, GITHUB_API_BASE, PLATFORM};

/// The slug published builds for `os` on `arch` are named by, if the runtime publishes any.
///
/// The mapping is a function of two names rather than a block of `cfg!`, so that the set the runtime
/// claims to publish for can be asked about from a host that is not one of them: [`PLATFORM`]
/// is this function applied to the host being compiled for.
#[must_use]
pub fn platform_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("macos", "x86_64") => Some("macos-x86_64"),
        ("macos", "aarch64") => Some("macos-aarch64"),
        ("linux", "x86_64") => Some("linux-x86_64"),
        ("linux", "aarch64") => Some("linux-aarch64"),
        _ => None,
    }
}

/// An origin the runtime will fetch a build from and then run.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CdnBase(ReleaseOrigin);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ReleaseOrigin {
    GitHub,
    Loopback(String),
}

impl Default for CdnBase {
    fn default() -> Self {
        Self::published()
    }
}

impl CdnBase {
    /// The published release origin.
    #[must_use]
    pub fn published() -> Self {
        Self(ReleaseOrigin::GitHub)
    }

    /// Accepts an override, or refuses it when it is not a loopback HTTP origin.
    #[must_use]
    pub fn from_override(raw: &str) -> Option<Self> {
        is_loopback_e2e_base(raw).then(|| Self(ReleaseOrigin::Loopback(raw.to_owned())))
    }

    /// Resolves an override if there is a usable one, and the published origin
    /// otherwise.
    #[must_use]
    pub fn resolve(raw: Option<&str>) -> Self {
        raw.and_then(Self::from_override).unwrap_or_else(Self::published)
    }

    /// The origin, without a trailing slash.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            ReleaseOrigin::GitHub => CDN_BASE,
            ReleaseOrigin::Loopback(origin) => origin,
        }
    }

    pub(crate) fn is_published(&self) -> bool {
        matches!(self.0, ReleaseOrigin::GitHub)
    }

    /// Where `name` is published under the release `tag`.
    ///
    /// GitHub reports a download URL with the `@` of a component tag
    /// percent-encoded, and a published asset is accepted only at exactly the
    /// URL GitHub reports, so the published origin spells it the same way.
    pub(crate) fn asset_url(&self, tag: &str, name: &str) -> String {
        match &self.0 {
            ReleaseOrigin::GitHub => format!("{CDN_BASE}/releases/download/{}/{name}", tag.replace('@', "%40")),
            ReleaseOrigin::Loopback(origin) => format!("{origin}/{tag}/{name}"),
        }
    }
}

impl fmt::Display for CdnBase {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Whether `url` is a bare loopback HTTP origin on an explicit port.
fn is_loopback_e2e_base(url: &str) -> bool {
    const SCHEME: &str = "http://";
    let Some((scheme, authority)) = url.split_at_checked(SCHEME.len()) else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case(SCHEME) || authority.contains(['/', '?', '#', '@']) {
        return false;
    }
    let Some((host, port)) = authority.rsplit_once(':') else {
        return false;
    };
    if !port.bytes().all(|byte| byte.is_ascii_digit()) || !port.parse::<u16>().is_ok_and(|number| number != 0) {
        return false;
    }
    host == "127.0.0.1"
}

#[cfg(test)]
mod tests;
