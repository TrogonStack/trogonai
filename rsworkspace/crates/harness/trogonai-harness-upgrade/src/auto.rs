//! The state a background upgrade check moves through, and what it says while
//! it is there.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use trogonai_harness_host::{CancelToken, RunningExecutable};
use trogonai_harness_text::boundary::prefix_by_bytes;
use trogonai_harness_types::Channel;

use crate::cdn::{BASE_URL_ENV, CdnBase};
use crate::fetch::fetch_target;
use crate::install::{InstallRequest, Installation, UpgradeHost, install};
use crate::progress::UpgradeError;
use crate::revision::is_valid_revision;
use crate::target::CurrentBuild;
use crate::version::normalize_version;

mod constants;
use constants::TEMP_PREFIX;
pub use constants::{CHECK_INTERVAL, INITIAL_DELAY, MAX_VERSION_LABEL_BYTES, SLEEP_INCREMENT};

/// How far a background upgrade check has got.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum State {
    /// Nothing has been checked yet.
    #[default]
    Idle = 0,
    /// Asking which build is current.
    Checking = 1,
    /// Between checks.
    Waiting = 2,
    /// Fetching a build that would replace this one.
    Downloading = 3,
    /// A newer build is installed and takes effect on the next launch.
    Ready = 4,
    /// The last attempt did not finish.
    Failed = 5,
}

impl State {
    const fn code(self) -> u8 {
        self as u8
    }

    const fn from_code(code: u8) -> Self {
        match code {
            1 => Self::Checking,
            2 => Self::Waiting,
            3 => Self::Downloading,
            4 => Self::Ready,
            5 => Self::Failed,
            _ => Self::Idle,
        }
    }
}

/// A pending request to restart the runtime from a particular executable.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RelaunchRequest {
    executable_path: PathBuf,
    previous_revision: Option<String>,
}

impl RelaunchRequest {
    /// A request to relaunch from `executable_path`.
    #[must_use]
    pub fn new(executable_path: impl Into<PathBuf>) -> Self {
        Self {
            executable_path: executable_path.into(),
            previous_revision: None,
        }
    }

    /// The executable to start.
    #[must_use]
    pub fn executable_path(&self) -> &Path {
        &self.executable_path
    }

    /// The revision the running build was stamped with, when the check was on
    /// the dev channel.
    #[must_use]
    pub fn previous_revision(&self) -> Option<&str> {
        self.previous_revision.as_deref()
    }
}

/// Whether a path names a binary built out of a working tree.
///
/// A build somebody just made locally should not be replaced by a published
/// one behind their back, so auto-upgrade stays off for it.
#[must_use]
pub fn is_development_build_path(path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    text.contains("/zig-out/bin/")
        || text.contains("\\zig-out\\bin\\")
        || text.contains("/target/debug/")
        || text.contains("/target/release/")
        || text.contains("\\target\\debug\\")
        || text.contains("\\target\\release\\")
}

/// Whether a background upgrade makes sense for the binary that is running.
#[must_use]
pub fn should_enable_for(executable: &dyn RunningExecutable) -> bool {
    let Ok(path) = executable.path() else {
        return true;
    };
    !is_development_build_path(&path)
}

#[derive(Debug, Default)]
struct VersionState {
    latest_version: String,
    previous_revision: Option<String>,
}

/// What a background upgrade check has found so far.
#[derive(Debug, Default)]
pub struct AutoUpgrade {
    state: AtomicU8,
    render_dirty: AtomicBool,
    version_state: Mutex<VersionState>,
    selected_channel: Mutex<Channel>,
    relaunch_request: Mutex<Option<RelaunchRequest>>,
    cancel: CancelToken,
}

impl AutoUpgrade {
    /// A check that has not run.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Selects the channel later checks read from.
    pub fn configure_channel(&self, selected: Channel) {
        *self.channel_slot() = selected;
    }

    /// The channel checks read from.
    #[must_use]
    pub fn channel(&self) -> Channel {
        *self.channel_slot()
    }

    /// How far the check has got.
    #[must_use]
    pub fn state(&self) -> State {
        State::from_code(self.state.load(Ordering::Acquire))
    }

    /// Moves the check to `state`, marking the surface stale if it moved.
    pub fn set_state(&self, state: State) {
        let previous = self.state.swap(state.code(), Ordering::AcqRel);
        if previous != state.code() {
            self.mark_render_dirty();
        }
    }

    /// Records the version a check found, stripped of its leading `v`.
    pub fn set_latest_version(&self, version: &str) {
        let stripped = normalize_version(version);
        let mut state = self.version_state();
        state.latest_version.clear();
        state
            .latest_version
            .push_str(prefix_by_bytes(stripped, MAX_VERSION_LABEL_BYTES));
        drop(state);
        self.mark_render_dirty();
    }

    /// The version the last check found, empty until one has.
    #[must_use]
    pub fn latest_version(&self) -> String {
        self.version_state().latest_version.clone()
    }

    /// Asks the surface to restart the runtime from `executable_path`.
    pub fn request_relaunch(&self, executable_path: impl Into<PathBuf>) {
        let previous_revision = {
            let state = self.version_state();
            if self.channel() == Channel::Dev {
                state.previous_revision.clone()
            } else {
                None
            }
        };
        *self.relaunch_slot() = Some(RelaunchRequest {
            executable_path: executable_path.into(),
            previous_revision,
        });
    }

    /// Takes the pending relaunch request, leaving none behind.
    pub fn take_relaunch_request(&self) -> Option<RelaunchRequest> {
        self.relaunch_slot().take()
    }

    /// The line to show about the upgrade, empty when there is nothing to say.
    #[must_use]
    pub fn status_label(&self) -> String {
        match self.state() {
            State::Downloading => format!("upgrading to {}...", self.latest_version()),
            State::Ready => "update ready: ctrl+g to reload".to_owned(),
            State::Failed => "upgrade failed".to_owned(),
            State::Idle | State::Checking | State::Waiting => String::new(),
        }
    }

    /// Whether anything changed since this was last asked, clearing the flag.
    pub fn take_render_dirty(&self) -> bool {
        self.render_dirty.swap(false, Ordering::AcqRel)
    }

    /// Asks the loop to stop at the next thing it does.
    pub fn stop(&self) {
        self.cancel.cancel();
    }

    /// Whether it has been asked to stop.
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Checks for a newer build, forever, until asked to stop.
    ///
    /// Returns early once a build is installed, because a second one on top of
    /// it would replace a binary the person has not restarted into yet.
    ///
    /// A failed check leaves the state saying so rather than moving it back to
    /// waiting, so the surface keeps showing that the last attempt did not
    /// finish while the next one is still an interval away.
    pub async fn run_loop(&self, host: &UpgradeHost<'_>, current: &CurrentBuild<'_>) {
        self.set_previous_revision(current.revision());
        self.sleep_interruptible(host, INITIAL_DELAY).await;

        while !self.stopped() {
            if self.state() == State::Ready {
                return;
            }
            self.set_state(State::Checking);
            self.run_once(host, current).await;

            match self.state() {
                State::Ready => return,
                State::Failed => {}
                _ => self.set_state(State::Waiting),
            }
            self.sleep_interruptible(host, CHECK_INTERVAL).await;
        }
    }

    /// One check, and the install it leads to when there is one.
    pub async fn run_once(&self, host: &UpgradeHost<'_>, current: &CurrentBuild<'_>) {
        if self.stopped() {
            return;
        }
        let base = CdnBase::resolve(host.environment.var(BASE_URL_ENV).as_deref());
        let Ok(target) = fetch_target(host.http, self.channel(), &base, Some(&self.cancel)).await else {
            return;
        };
        if !target.should_install(current) {
            return;
        }

        self.set_latest_version(&target.display_label());
        self.set_state(State::Downloading);

        match self.download_and_install(host, &target, &base).await {
            Ok(()) => self.set_state(State::Ready),
            Err(UpgradeError::Cancelled) => {}
            Err(_) => self.set_state(State::Failed),
        }
    }

    /// Fetches and installs `target`, stopping if asked to part way through.
    ///
    /// # Errors
    ///
    /// Returns the [`UpgradeError`] naming the step it stopped on.
    async fn download_and_install(
        &self,
        host: &UpgradeHost<'_>,
        target: &crate::target::Target,
        base: &CdnBase,
    ) -> Result<(), UpgradeError> {
        install(
            host,
            &InstallRequest {
                target,
                cdn: base,
                temp_prefix: TEMP_PREFIX,
                progress: None,
                cancel: Some(&self.cancel),
                installation: Installation::Atomic,
            },
        )
        .await
    }

    /// Waits `total`, giving up early when asked to stop.
    ///
    /// In increments, because the interval between checks is half an hour and
    /// nobody quitting the runtime should wait out the remainder of one.
    async fn sleep_interruptible(&self, host: &UpgradeHost<'_>, total: Duration) {
        let mut remaining = total;
        while !remaining.is_zero() && !self.stopped() {
            let chunk = remaining.min(SLEEP_INCREMENT);
            host.timer.sleep(chunk).await;
            remaining -= chunk;
        }
    }

    fn set_previous_revision(&self, revision: &str) {
        let mut state = self.version_state();
        state.previous_revision = if is_valid_revision(revision) {
            Some(revision.to_owned())
        } else {
            None
        };
    }

    fn mark_render_dirty(&self) {
        self.render_dirty.store(true, Ordering::Release);
    }

    fn version_state(&self) -> std::sync::MutexGuard<'_, VersionState> {
        self.version_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn channel_slot(&self) -> std::sync::MutexGuard<'_, Channel> {
        self.selected_channel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn relaunch_slot(&self) -> std::sync::MutexGuard<'_, Option<RelaunchRequest>> {
        self.relaunch_request
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
