use oci_client::config::{Architecture, Os};
use oci_client::manifest::ImageIndexEntry;

use crate::constants;

/// Which entry of an OCI image index a pull wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndexPlatform {
    /// The `linux/amd64` image a container sandbox runs.
    LinuxAmd64,
    /// A WebAssembly component: architecture `wasm`, OS `wasip2`, `wasi` or `wasip1`, preferred in
    /// that order.
    Wasm,
}

impl IndexPlatform {
    /// The entry to follow. A sole entry without a platform is taken for either kind, as before.
    pub(crate) fn select(self, entries: &[ImageIndexEntry]) -> Option<&ImageIndexEntry> {
        let chosen = match self {
            Self::LinuxAmd64 => entries.iter().find(|entry| {
                entry
                    .platform
                    .as_ref()
                    .is_some_and(|platform| platform.os == Os::Linux && platform.architecture == Architecture::Amd64)
            }),
            Self::Wasm => constants::WASM_OSES.iter().find_map(|wanted| {
                entries.iter().find(|entry| {
                    entry.platform.as_ref().is_some_and(|platform| {
                        platform.architecture == Architecture::Wasm
                            && matches!(&platform.os, Os::Other(name) if name == wanted)
                    })
                })
            }),
        };
        chosen.or_else(|| match entries {
            [only] if only.platform.is_none() => Some(only),
            _ => None,
        })
    }

    /// Names the platform in errors.
    pub(crate) fn describe(self) -> &'static str {
        match self {
            Self::LinuxAmd64 => "linux/amd64",
            Self::Wasm => "wasm (wasip2, wasi or wasip1)",
        }
    }
}

#[cfg(test)]
mod tests;
