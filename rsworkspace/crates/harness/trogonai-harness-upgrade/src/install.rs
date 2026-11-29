//! One upgrade, from the release host to the running binary.
//!
//! Everything the platform does arrives as a trait, so an upgrade can be run
//! against a host that has no network, no processes and no disk, which is how
//! the tests below run one.

use std::path::{Path, PathBuf};

use trogonai_harness_host::{
    CancelToken, Command, Entropy, Environment, FileSystem, HttpTransport, ProcessSpawn, RunningExecutable, Timer,
};

use crate::cdn::{CdnBase, PLATFORM};
use crate::download::{
    DownloadProgress, download_file, extract_tar_gz_with_cancel, install_binary, random_hex, replace_binary,
    running_binary, verify_checksum,
};
use crate::fetch::release_assets;
use crate::progress::UpgradeError;
use crate::target::Target;
use crate::version::{MAX_VERSION_BYTES, Version};

mod constants;
use constants::{BINARY_PROBE_TIMEOUT, FALLBACK_TEMP_BASE, TEMP_BASE_ENV};

/// Everything an upgrade needs the platform for.
///
/// One bundle rather than eight arguments, and the same bundle for the upgrade
/// somebody asked for and the one running in the background, so the two cannot
/// end up reaching the platform through different seams.
pub struct UpgradeHost<'a> {
    /// Where release archives and digests are fetched from.
    pub http: &'a dyn HttpTransport,
    /// Where the archive is written and the binary is replaced.
    pub files: &'a dyn FileSystem,
    /// What unpacks and probes the release executable.
    pub processes: &'a dyn ProcessSpawn,
    /// What names the temporary directory.
    pub entropy: &'a dyn Entropy,
    /// Where `TMPDIR` is read from.
    pub environment: &'a dyn Environment,
    /// What says where the running runtime is.
    pub executable: &'a dyn RunningExecutable,
    /// What the hold after finding a build waits on.
    pub timer: &'a dyn Timer,
}

/// How the unpacked binary gets to where the running one is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Installation {
    /// Rename it over, falling back to a copy across filesystems.
    ///
    /// What the foreground upgrade does. The fallback has a window in which
    /// there is no runtime at the path.
    Replace,
    /// Put it in place through a name beside it, so there is never a partial trogonai.
    ///
    /// What the background upgrade does, because the person whose runtime it is did
    /// not ask for it and is still using it.
    Atomic,
}

/// One upgrade to run.
pub struct InstallRequest<'a> {
    /// The build to install.
    pub target: &'a Target,
    /// Where to fetch it from.
    pub cdn: &'a CdnBase,
    /// What the temporary directory is named after.
    pub temp_prefix: &'a str,
    /// Where to report the download's arrival, if anywhere.
    pub progress: Option<&'a dyn DownloadProgress>,
    /// What stops it part way, if anything can.
    pub cancel: Option<&'a CancelToken>,
    /// How the unpacked binary is put in place.
    pub installation: Installation,
}

impl InstallRequest<'_> {
    /// Whether somebody has asked for this to stop.
    fn stopped(&self) -> bool {
        self.cancel.is_some_and(CancelToken::is_cancelled)
    }
}

/// Fetches, checks, unpacks and installs `request.target`.
///
/// # Errors
///
/// Returns the [`UpgradeError`] naming the step that stopped it.
pub async fn install(host: &UpgradeHost<'_>, request: &InstallRequest<'_>) -> Result<(), UpgradeError> {
    install_for_platform(host, request, PLATFORM).await
}

/// [`install`], for a host that may not be one the runtime publishes builds for.
///
/// Split out so that the refusal on an unpublished host can be asked for from a
/// machine that is a published one: the whole point of the refusal is that it
/// happens before anything is fetched or written.
async fn install_for_platform(
    host: &UpgradeHost<'_>,
    request: &InstallRequest<'_>,
    platform: Option<&str>,
) -> Result<(), UpgradeError> {
    let platform = platform.ok_or(UpgradeError::UnsupportedPlatform)?;
    let temp_dir = temp_dir(host, request.temp_prefix);
    let outcome = install_under(host, request, platform, &temp_dir).await;
    remove_tree(host.files, &temp_dir).await;
    outcome
}

async fn install_under(
    host: &UpgradeHost<'_>,
    request: &InstallRequest<'_>,
    platform: &str,
    temp_dir: &Path,
) -> Result<(), UpgradeError> {
    let assets = release_assets(host.http, request.cdn, request.target, platform, request.cancel).await?;

    host.files
        .create_dir_all(temp_dir)
        .await
        .map_err(|_| UpgradeError::ExtractionFailed)?;

    let archive = temp_dir.join("trogonai.tar.gz");
    download_file(
        host.http,
        host.files,
        &assets.archive,
        &archive,
        request.progress,
        request.cancel,
    )
    .await?;
    if let Some(sink) = request.progress {
        sink.finishing();
    }
    if request.stopped() {
        return Err(UpgradeError::Cancelled);
    }

    verify_checksum(host.http, host.files, &archive, &assets.checksum, request.cancel).await?;
    if request.stopped() {
        return Err(UpgradeError::Cancelled);
    }

    extract_tar_gz_with_cancel(host.processes, &archive, temp_dir, request.cancel).await?;
    if request.stopped() {
        return Err(UpgradeError::Cancelled);
    }

    let unpacked = temp_dir.join("trogonai");
    probe_binary(host.processes, &unpacked, request).await?;
    if request.stopped() {
        return Err(UpgradeError::Cancelled);
    }
    let running = running_binary(host.executable)?;
    match request.installation {
        Installation::Replace => replace_binary(host.files, &unpacked, &running).await,
        Installation::Atomic => install_binary(host.files, host.entropy, &unpacked, &running).await,
    }
}

async fn probe_binary(
    processes: &dyn ProcessSpawn,
    unpacked: &Path,
    request: &InstallRequest<'_>,
) -> Result<(), UpgradeError> {
    let command = Command::new(unpacked.to_string_lossy().into_owned())
        .arg("--version")
        .timeout(BINARY_PROBE_TIMEOUT);
    let output = if let Some(cancel) = request.cancel {
        processes.run_cancellable(command, cancel).await
    } else {
        processes.run(command).await
    }
    .map_err(|error| match error {
        trogonai_harness_host::ProcessError::Cancelled => UpgradeError::Cancelled,
        _ => UpgradeError::BinaryProbeFailed,
    })?;
    if !output.status.is_success() || output.stdout.len() > MAX_VERSION_BYTES + 3 {
        return Err(UpgradeError::BinaryProbeFailed);
    }
    let reported = std::str::from_utf8(&output.stdout)
        .map_err(|_| UpgradeError::BinaryProbeFailed)?
        .trim_matches(['\r', '\n']);
    let version = Version::parse(reported).map_err(|_| UpgradeError::BinaryProbeFailed)?;
    if version != *request.target.version() {
        return Err(UpgradeError::BinaryVersionMismatch);
    }
    Ok(())
}

/// Removes `root` and everything under it, ignoring every failure.
///
/// The seam removes one name at a time, so the walk is here: files first, then the directories
/// that held them, deepest last in and first out.
async fn remove_tree(files: &dyn FileSystem, root: &Path) {
    let mut pending = vec![root.to_path_buf()];
    let mut directories = Vec::new();
    while let Some(directory) = pending.pop() {
        if let Ok(entries) = files.read_dir(&directory).await {
            for entry in entries {
                if files.metadata(&entry).await.is_ok_and(|entry| entry.is_dir) {
                    pending.push(entry);
                } else {
                    let _ = files.remove(&entry).await;
                }
            }
        }
        directories.push(directory);
    }
    while let Some(directory) = directories.pop() {
        let _ = files.remove_dir(&directory).await;
    }
}

/// A directory nothing else is using, under wherever the environment puts them.
fn temp_dir(host: &UpgradeHost<'_>, prefix: &str) -> PathBuf {
    let base = host
        .environment
        .var(TEMP_BASE_ENV)
        .unwrap_or_else(|| FALLBACK_TEMP_BASE.to_owned());
    PathBuf::from(base).join(format!("{prefix}-{}", random_hex(host.entropy)))
}

#[cfg(test)]
mod tests;
