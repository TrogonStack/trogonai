/// Where published builds live.
pub const CDN_BASE: &str = "https://github.com/TrogonStack/trogonai";

/// The owned repository's release metadata API.
pub const GITHUB_API_BASE: &str = "https://api.github.com/repos/TrogonStack/trogonai";

/// The environment variable an end-to-end test uses to serve its own builds.
pub const BASE_URL_ENV: &str = "TROGONAI_AGENT_E2E_UPGRADE_BASE_URL";

/// The platform slug published builds are named by, if this is one of them.
pub const PLATFORM: Option<&str> = platform_for_build();

/// [`platform_for`] applied to the host this build is for.
///
/// Spelled with `cfg!` because a `const` cannot call a function that compares
/// strings. The test `the_running_build_carries_the_slug_its_host_maps_to` is
/// what keeps the two spellings from drifting apart.
const fn platform_for_build() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        if cfg!(target_arch = "x86_64") {
            Some("macos-x86_64")
        } else if cfg!(target_arch = "aarch64") {
            Some("macos-aarch64")
        } else {
            None
        }
    } else if cfg!(target_os = "linux") {
        if cfg!(target_arch = "x86_64") {
            Some("linux-x86_64")
        } else if cfg!(target_arch = "aarch64") {
            Some("linux-aarch64")
        } else {
            None
        }
    } else {
        None
    }
}
