#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Which build the runtime would install next.
//!
//! Fetching the manifest and installing the build are here too, and every part
//! of them that touches the network, the disk, a process or the clock arrives
//! as a trait from `trogonai-harness-host`. So this compiles for `wasm32-unknown-unknown`
//! alongside the rest of the core, and an upgrade can be run end to end against
//! a host made of maps.

#![forbid(unsafe_code)]

pub mod app_runtime;
pub mod auto;
pub mod cdn;
pub mod checksum;
pub mod download;
pub mod fetch;
#[cfg(test)]
mod fixture;
pub mod install;
pub mod progress;
pub mod revision;
pub mod runtime;
pub mod target;
pub mod update_notes;
pub mod version;

pub use app_runtime::{
    AppUpgradeRuntime, ApplyOutcome, UpgradeActionError, UpgradeReadiness, apply_ready_upgrade, collect_upgrade_facts,
};
pub use auto::{
    AutoUpgrade, CHECK_INTERVAL, INITIAL_DELAY, MAX_VERSION_LABEL_BYTES, RelaunchRequest, SLEEP_INCREMENT, State,
    is_development_build_path, should_enable_for,
};
pub use cdn::{BASE_URL_ENV, CDN_BASE, CdnBase, PLATFORM, platform_for};
pub use checksum::{Checksum, MAX_CHECKSUM_BYTES};
pub use download::{
    DownloadProgress, download_file, extract_tar_gz, install_binary, replace_binary, running_binary, verify_checksum,
};
pub use fetch::{MAX_LATEST_VERSION_BYTES, fetch_latest_version, fetch_target, fetch_text_bounded};
pub use install::{InstallRequest, Installation, UpgradeHost, install};
pub use progress::{
    PROGRESS_LABEL, Phase, ProgressState, Snapshot, UpgradeError, WorkerResult, progress_percent, status_line,
    target_label,
};
pub use revision::{
    BUILD_REVISION, InvalidRevisionError, MAX_REVISION_BYTES, MIN_REVISION_BYTES, Revision, UNSTAMPED,
    is_valid_revision,
};
pub use runtime::{FOUND_HOLD, Outcome, ProgressSink, RunResult, run};
pub use target::{CurrentBuild, MAX_MANIFEST_BYTES, ManifestError, RELEASE_TAG_PREFIX, Target};
pub use update_notes::{Destination, Kind, destination, write_label};
pub use version::{
    InvalidVersionError, MAX_VERSION_BYTES, Version, compare_versions, is_valid_version, normalize_version,
    versions_equal,
};
