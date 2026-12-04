//! Fetching a release, checking it, and putting it where the running runtime is.

use std::path::{Path, PathBuf};

use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use trogonai_harness_host::{
    CancelToken, Command, Entropy, FileSystem, HttpRequest, HttpTransport, ProcessSpawn, RunningExecutable,
};

use crate::checksum::{Checksum, MAX_CHECKSUM_BYTES};
use crate::fetch::{cancellable, fetch_text_bounded};
use crate::progress::UpgradeError;

mod constants;
use constants::REQUIRED_STATUS;

/// Told about a download while it is arriving.
pub trait DownloadProgress {
    /// The download has begun, and will be `total` bytes if the host said.
    fn start(&self, total: Option<u64>);

    /// `downloaded` bytes have arrived so far.
    fn update(&self, downloaded: u64, total: Option<u64>);

    /// Everything has arrived and what is left is checking and unpacking.
    ///
    /// Here the sink is all the installer has, so the installer says it. Defaulted, because a
    /// caller that only wants a byte counter has nothing to do about it.
    fn finishing(&self) {}
}

/// Fetches `url` into `dest`, reporting arrival to `progress`.
///
/// # Errors
///
/// Returns [`UpgradeError::DownloadFailed`] when the host will not answer,
/// answers with something other than `200`, or the file cannot be written.
pub async fn download_file(
    http: &dyn HttpTransport,
    files: &dyn FileSystem,
    url: &str,
    dest: &Path,
    progress: Option<&dyn DownloadProgress>,
    cancel: Option<&CancelToken>,
) -> Result<(), UpgradeError> {
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(UpgradeError::Cancelled);
    }
    let response = cancellable(http.send(HttpRequest::get(url)), cancel)
        .await?
        .map_err(|_| UpgradeError::DownloadFailed)?;
    if response.status != REQUIRED_STATUS {
        return Err(UpgradeError::DownloadFailed);
    }

    let total = response
        .headers
        .get("content-length")
        .and_then(|value| value.trim().parse::<u64>().ok());
    if let Some(sink) = progress {
        sink.start(total);
    }

    let mut body = response.body;
    let mut bytes: Vec<u8> = Vec::new();
    let mut downloaded: u64 = 0;
    while let Some(chunk) = cancellable(body.next(), cancel).await? {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(UpgradeError::Cancelled);
        }
        let chunk = chunk.map_err(|_| UpgradeError::DownloadFailed)?;
        downloaded += chunk.len() as u64;
        bytes.extend_from_slice(&chunk);
        if let Some(sink) = progress {
            sink.update(downloaded, total);
        }
    }

    files
        .write(dest, &bytes)
        .await
        .map_err(|_| UpgradeError::DownloadFailed)
}

/// Checks `file` against the digest published at `checksum_url`.
///
/// # Errors
///
/// Returns [`UpgradeError::ChecksumFetchFailed`] when the digest cannot be
/// fetched, and [`UpgradeError::ChecksumMismatch`] when the document names no
/// whole digest, the file cannot be read, or the file is not what was
/// published.
pub async fn verify_checksum(
    http: &dyn HttpTransport,
    files: &dyn FileSystem,
    file: &Path,
    checksum_url: &str,
    cancel: Option<&CancelToken>,
) -> Result<(), UpgradeError> {
    let raw = fetch_text_bounded(http, checksum_url, MAX_CHECKSUM_BYTES, cancel)
        .await
        .map_err(|error| match error {
            UpgradeError::Cancelled => UpgradeError::Cancelled,
            _ => UpgradeError::ChecksumFetchFailed,
        })?;
    let text = String::from_utf8(raw).map_err(|_| UpgradeError::ChecksumMismatch)?;
    let published = Checksum::parse(&text).ok_or(UpgradeError::ChecksumMismatch)?;

    let contents = files.read(file).await.map_err(|_| UpgradeError::ChecksumMismatch)?;
    let digest: [u8; 32] = Sha256::digest(&contents).into();

    if published.matches(&digest) {
        return Ok(());
    }
    Err(UpgradeError::ChecksumMismatch)
}

/// Unpacks `archive` into `dest`.
///
/// Every platform the runtime publishes for ships one, and an unpacker of the runtime's own would be a second
/// thing that has to agree with the packer.
///
/// # Errors
///
/// Returns [`UpgradeError::ExtractionFailed`] when `tar` cannot be run or does
/// not exit cleanly.
pub async fn extract_tar_gz(processes: &dyn ProcessSpawn, archive: &Path, dest: &Path) -> Result<(), UpgradeError> {
    extract_tar_gz_with_cancel(processes, archive, dest, None).await
}

pub(crate) async fn extract_tar_gz_with_cancel(
    processes: &dyn ProcessSpawn,
    archive: &Path,
    dest: &Path,
    cancel: Option<&CancelToken>,
) -> Result<(), UpgradeError> {
    let command = Command::new("tar")
        .arg("-xzf")
        .arg(archive.to_string_lossy().into_owned())
        .arg("-C")
        .arg(dest.to_string_lossy().into_owned());
    let output = if let Some(cancel) = cancel {
        processes.run_cancellable(command, cancel).await
    } else {
        processes.run(command).await
    }
    .map_err(|error| match error {
        trogonai_harness_host::ProcessError::Cancelled => UpgradeError::Cancelled,
        _ => UpgradeError::ExtractionFailed,
    })?;
    if output.status.is_success() {
        return Ok(());
    }
    Err(UpgradeError::ExtractionFailed)
}

/// Puts `replacement` where `target` is.
///
/// A rename first, which is the case that costs nothing and leaves no window in
/// which the target is missing. The copy is the fallback for the rename that
/// cannot happen, which is a replacement sitting on a different filesystem from
/// the binary it replaces.
///
/// # Errors
///
/// Returns [`UpgradeError::ReplaceFailed`] when neither the rename nor the copy
/// can be done.
pub async fn replace_binary(files: &dyn FileSystem, replacement: &Path, target: &Path) -> Result<(), UpgradeError> {
    if files.rename(replacement, target).await.is_ok() {
        return Ok(());
    }
    copy_binary(files, replacement, target).await
}

/// Copies `src` over `dest`, carrying the bits that make it runnable.
///
/// Removes `dest` first and ignores the removal failing, because the name not being there is
/// the one outcome the removal exists to reach. [`install_binary`] is the one that closes it.
async fn copy_binary(files: &dyn FileSystem, src: &Path, dest: &Path) -> Result<(), UpgradeError> {
    let bytes = files.read(src).await.map_err(|_| UpgradeError::ReplaceFailed)?;
    let _ = files.remove(dest).await;
    files
        .write(dest, &bytes)
        .await
        .map_err(|_| UpgradeError::ReplaceFailed)?;
    let _ = files.copy_permissions(src, dest).await;
    Ok(())
}

/// Puts `src` at `dest` without `dest` ever naming a partial file.
///
/// # Errors
///
/// Returns [`UpgradeError::ReplaceFailed`] when the source cannot be read or
/// the copy cannot be put in place.
pub async fn install_binary(
    files: &dyn FileSystem,
    entropy: &dyn Entropy,
    src: &Path,
    dest: &Path,
) -> Result<(), UpgradeError> {
    let bytes = files.read(src).await.map_err(|_| UpgradeError::ReplaceFailed)?;
    let staging = staging_path(entropy, dest);
    files
        .write(&staging, &bytes)
        .await
        .map_err(|_| UpgradeError::ReplaceFailed)?;
    let _ = files.copy_permissions(src, &staging).await;
    match files.rename(&staging, dest).await {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = files.remove(&staging).await;
            Err(UpgradeError::ReplaceFailed)
        }
    }
}

/// A name beside `dest` that nothing else is using.
fn staging_path(entropy: &dyn Entropy, dest: &Path) -> PathBuf {
    let mut file_name = dest.file_name().unwrap_or_default().to_os_string();
    file_name.push(format!(".tmp.{}", random_hex(entropy)));
    dest.with_file_name(file_name)
}

pub(crate) fn random_hex(entropy: &dyn Entropy) -> String {
    let mut bytes = [0_u8; 8];
    entropy.fill(&mut bytes);
    trogonai_harness_types::hex::encode(&bytes)
}

/// Where the running runtime is, without the marker Linux leaves once it has been
/// replaced.
///
/// # Errors
///
/// Returns [`UpgradeError::SelfExeNotFound`] when the host will not say.
pub fn running_binary(executable: &dyn RunningExecutable) -> Result<PathBuf, UpgradeError> {
    executable.path().map_err(|_| UpgradeError::SelfExeNotFound)
}

#[cfg(test)]
mod tests;
