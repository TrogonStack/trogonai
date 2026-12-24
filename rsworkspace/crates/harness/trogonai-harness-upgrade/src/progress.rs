//! What an upgrade in flight says about itself while it runs.
//!
//! The upgrade runs on one thread and the line about it is drawn on another, so
//! the two meet at a snapshot rather than at the download. Nothing here draws:
//! it produces the line, and whoever owns the terminal decides when to put it
//! there.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use crate::target::Target;

mod constants;
pub use constants::PROGRESS_LABEL;

/// How far an upgrade has got.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Phase {
    /// Asking which build is current.
    #[default]
    Checking = 0,
    /// A newer build was found and has not started downloading.
    Found = 1,
    /// Downloading something whose size is known.
    DownloadingKnown = 2,
    /// Downloading something whose size the server did not say.
    DownloadingUnknown = 3,
    /// Verifying and installing what was downloaded.
    Finishing = 4,
}

impl Phase {
    const fn code(self) -> u8 {
        self as u8
    }

    const fn from_code(code: u8) -> Self {
        match code {
            1 => Self::Found,
            2 => Self::DownloadingKnown,
            3 => Self::DownloadingUnknown,
            4 => Self::Finishing,
            _ => Self::Checking,
        }
    }
}

/// One consistent reading of an upgrade in flight.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Snapshot {
    /// How far it has got.
    pub phase: Phase,
    /// Bytes fetched so far.
    pub downloaded: u64,
    /// Bytes expected, zero when the server did not say.
    pub total: u64,
}

/// How far an upgrade has got, as the download reports it.
#[derive(Debug, Default)]
pub struct ProgressState {
    phase: AtomicU8,
    downloaded: AtomicU64,
    total: AtomicU64,
}

impl ProgressState {
    /// An upgrade that has not found anything yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records that a newer build exists.
    pub fn mark_update_found(&self) {
        self.phase.store(Phase::Found.code(), Ordering::Release);
    }

    /// Records that the download has started, with the size if there is one.
    pub fn mark_download_start(&self, total: Option<u64>) {
        self.downloaded.store(0, Ordering::Release);
        self.total.store(total.unwrap_or(0), Ordering::Release);
        let phase = if total.is_none() {
            Phase::DownloadingUnknown
        } else {
            Phase::DownloadingKnown
        };
        self.phase.store(phase.code(), Ordering::Release);
    }

    /// Records how much has arrived, and the size if the server has said by now.
    pub fn mark_download_progress(&self, downloaded: u64, total: Option<u64>) {
        self.downloaded.store(downloaded, Ordering::Release);
        if let Some(total) = total {
            self.total.store(total, Ordering::Release);
        }
    }

    /// Records that the bytes are in and the rest is verifying and installing.
    pub fn mark_finishing(&self) {
        self.phase.store(Phase::Finishing.code(), Ordering::Release);
    }

    /// One reading of where the upgrade is.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            phase: Phase::from_code(self.phase.load(Ordering::Acquire)),
            downloaded: self.downloaded.load(Ordering::Acquire),
            total: self.total.load(Ordering::Acquire),
        }
    }
}

/// What the upgrade thread leaves behind for whoever was drawing the line.
#[derive(Debug, Default)]
pub struct WorkerResult {
    /// The build being installed, once one has been chosen.
    pub target: Option<Target>,
    /// Why it stopped, if it stopped.
    pub error: Option<UpgradeError>,
}

/// Why an upgrade did not finish.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[error("{}", self.message())]
pub enum UpgradeError {
    /// The manifest naming the current build could not be fetched.
    FetchFailed,
    /// The build itself could not be fetched.
    DownloadFailed,
    /// The published checksum could not be fetched.
    ChecksumFetchFailed,
    /// What arrived is not what was published.
    ChecksumMismatch,
    /// The archive could not be unpacked.
    ExtractionFailed,
    /// The unpacked executable could not report a valid version.
    BinaryProbeFailed,
    /// The unpacked executable reports a different version than requested.
    BinaryVersionMismatch,
    /// The running executable's own path could not be found.
    SelfExeNotFound,
    /// The running executable could not be replaced.
    ReplaceFailed,
    /// Somebody asked for it to stop before it finished.
    Cancelled,
    /// The runtime does not publish a build for the machine it is running on.
    UnsupportedPlatform,
}

impl UpgradeError {
    /// What to tell somebody who asked for the upgrade.
    ///
    /// Written for a person reading one line in a terminal, which is why the
    /// replace failure guesses at the usual cause rather than naming the call
    /// that failed.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::FetchFailed => "failed to fetch latest version from CDN",
            Self::DownloadFailed => "failed to download release archive",
            Self::ChecksumFetchFailed => "failed to fetch checksum from CDN",
            Self::ChecksumMismatch => "downloaded archive failed integrity check",
            Self::ExtractionFailed => "failed to extract release archive",
            Self::BinaryProbeFailed => "unpacked executable failed its version check",
            Self::BinaryVersionMismatch => "unpacked executable reports the wrong version",
            Self::SelfExeNotFound => "could not determine path of running binary",
            Self::ReplaceFailed => "failed to replace binary (permission denied?)",
            Self::Cancelled => "upgrade stopped before it finished",
            Self::UnsupportedPlatform => "no trogonai release is published for this platform",
        }
    }
}

/// The build being installed, once there is one and the check has moved past
/// asking.
#[must_use]
pub fn target_label(snapshot: Snapshot, result: &WorkerResult) -> Option<String> {
    if snapshot.phase == Phase::Checking {
        return None;
    }
    Some(result.target.as_ref()?.display_label())
}

/// How much of the download has arrived, or nothing when there is no size.
#[must_use]
pub const fn progress_percent(downloaded: u64, total: u64) -> Option<u8> {
    if total == 0 {
        return None;
    }
    let clamped = if downloaded < total { downloaded } else { total };
    Some(((clamped as u128 * 100) / total as u128) as u8)
}

/// The line to show about the upgrade, or nothing while there is nothing to say.
#[must_use]
pub fn status_line(snapshot: Snapshot, current: &str, latest_label: Option<&str>) -> Option<String> {
    match snapshot.phase {
        Phase::Checking => None,
        Phase::Found => Some(format!("trogonai-agent {current} -> {}", version_label(latest_label?))),
        Phase::DownloadingKnown => Some(measured_line(snapshot.downloaded, snapshot.total)),
        Phase::DownloadingUnknown => Some(PROGRESS_LABEL.to_owned()),
        Phase::Finishing => Some(if snapshot.total > 0 {
            progress_line(100)
        } else {
            PROGRESS_LABEL.to_owned()
        }),
    }
}

fn measured_line(downloaded: u64, total: u64) -> String {
    match progress_percent(downloaded, total) {
        Some(percent) => progress_line(percent),
        None => PROGRESS_LABEL.to_owned(),
    }
}

fn progress_line(percent: u8) -> String {
    format!("{percent}%")
}

/// A version without the `v` in front of it, unless the `v` is all there is.
pub(crate) fn version_label(version: &str) -> &str {
    match version.strip_prefix('v') {
        Some("") | None => version,
        Some(rest) => rest,
    }
}

#[cfg(test)]
mod tests;
