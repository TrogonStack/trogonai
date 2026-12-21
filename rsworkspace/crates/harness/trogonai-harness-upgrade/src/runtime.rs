//! The upgrade somebody asked for, start to finish.
//!
//! Nothing here renders a report. [`RunResult`] carries what the report is made
//! of, and the surface that has a format to render into turns it into one.

use trogonai_harness_types::Channel;

use crate::cdn::CdnBase;
use crate::download::DownloadProgress;
use crate::install::{InstallRequest, Installation, UpgradeHost, install};
use crate::progress::{Phase, ProgressState, UpgradeError, WorkerResult, status_line, version_label};
use crate::target::{CurrentBuild, Target};

mod constants;
pub use constants::FOUND_HOLD;
use constants::TEMP_PREFIX;

/// Where the line about an upgrade in flight is drawn.
pub trait ProgressSink {
    /// Shows `line`, replacing whatever was shown before it.
    fn show(&self, line: &str);

    /// Takes back the space the lines were using.
    fn clear(&self);
}

/// How an upgrade ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Outcome {
    /// A newer build was installed.
    Upgraded,
    /// What is running is already what is published.
    UpToDate,
    /// It stopped, for this reason.
    Failed(UpgradeError),
}

/// Everything a report about the upgrade is made of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunResult {
    /// The version that was running, without its `v`.
    pub current: String,
    /// The version that was offered, empty when nothing was reached.
    pub latest: String,
    /// The channel that was asked.
    pub channel: Channel,
    /// The channel the running build came from.
    pub current_channel: Channel,
    /// The commit the running build was cut from.
    pub current_revision: String,
    /// The commit the offered build was cut from, empty for a stable release.
    pub latest_revision: String,
    /// How it ended.
    pub outcome: Outcome,
    /// The build that was found, once one was.
    pub target: Option<Target>,
}

impl RunResult {
    /// What to tell somebody about a run that did not finish.
    #[must_use]
    pub const fn failure_message(&self) -> Option<&'static str> {
        match self.outcome {
            Outcome::Failed(error) => Some(error.message()),
            _ => None,
        }
    }
}

/// Runs one upgrade and says what became of it.
pub async fn run(
    host: &UpgradeHost<'_>,
    current: &CurrentBuild<'_>,
    channel: Channel,
    sink: Option<&dyn ProgressSink>,
) -> RunResult {
    let worker = attempt(host, current, channel, sink).await;
    if let Some(sink) = sink {
        sink.clear();
    }
    match complete_run_result(current, channel, worker) {
        Ok(result) => result,
        Err(error) => failure_result(current, channel, error),
    }
}

/// Fetches the target, decides whether to install it, and installs it.
async fn attempt(
    host: &UpgradeHost<'_>,
    current: &CurrentBuild<'_>,
    channel: Channel,
    sink: Option<&dyn ProgressSink>,
) -> WorkerResult {
    let base = CdnBase::resolve(host.environment.var(crate::cdn::BASE_URL_ENV).as_deref());
    let target = match crate::fetch::fetch_target(host.http, channel, &base, None).await {
        Ok(target) => target,
        Err(_) => {
            return WorkerResult {
                target: None,
                error: Some(UpgradeError::FetchFailed),
            };
        }
    };

    if !target.should_install(current) {
        return WorkerResult {
            target: Some(target),
            error: None,
        };
    }

    let state = ProgressState::new();
    let label = target.display_label();
    let redraw = sink.map(|sink| Redraw {
        state: &state,
        sink,
        current: version_label(current.version()),
        latest: label.as_str(),
    });

    if let Some(redraw) = redraw.as_ref() {
        state.mark_update_found();
        redraw.paint();
        host.timer.sleep(FOUND_HOLD).await;
    }

    let progress = redraw.as_ref().map(|redraw| redraw as &dyn DownloadProgress);
    let error = install(
        host,
        &InstallRequest {
            target: &target,
            cdn: &base,
            temp_prefix: TEMP_PREFIX,
            progress,
            cancel: None,
            installation: Installation::Replace,
        },
    )
    .await
    .err();

    WorkerResult {
        target: Some(target),
        error,
    }
}

/// Turns what the upgrade left behind into what a report is made of.
///
/// # Errors
///
/// Returns the [`UpgradeError`] the upgrade stopped on, or
/// [`UpgradeError::FetchFailed`] when it stopped without either a build or a
/// reason.
fn complete_run_result(
    current: &CurrentBuild<'_>,
    channel: Channel,
    worker: WorkerResult,
) -> Result<RunResult, UpgradeError> {
    if let Some(error) = worker.error {
        return Err(error);
    }
    let target = worker.target.ok_or(UpgradeError::FetchFailed)?;
    let outcome = if target.should_install(current) {
        Outcome::Upgraded
    } else {
        Outcome::UpToDate
    };

    Ok(RunResult {
        current: version_label(current.version()).to_owned(),
        latest: target.version().as_str().to_owned(),
        channel,
        current_channel: current.channel(),
        current_revision: current.revision().to_owned(),
        latest_revision: target
            .revision()
            .map(|revision| revision.as_str().to_owned())
            .unwrap_or_default(),
        outcome,
        target: Some(target),
    })
}

/// What a run that never reached a build reports.
fn failure_result(current: &CurrentBuild<'_>, channel: Channel, error: UpgradeError) -> RunResult {
    RunResult {
        current: version_label(current.version()).to_owned(),
        latest: String::new(),
        channel,
        current_channel: current.channel(),
        current_revision: current.revision().to_owned(),
        latest_revision: String::new(),
        outcome: Outcome::Failed(error),
        target: None,
    }
}

/// Keeps the progress state and the drawn line in step.
struct Redraw<'a> {
    state: &'a ProgressState,
    sink: &'a dyn ProgressSink,
    current: &'a str,
    latest: &'a str,
}

impl Redraw<'_> {
    fn paint(&self) {
        let snapshot = self.state.snapshot();
        let latest = (snapshot.phase != Phase::Checking).then_some(self.latest);
        if let Some(line) = status_line(snapshot, self.current, latest) {
            self.sink.show(&line);
        }
    }
}

impl DownloadProgress for Redraw<'_> {
    fn start(&self, total: Option<u64>) {
        self.state.mark_download_start(total);
        self.paint();
    }

    fn update(&self, downloaded: u64, total: Option<u64>) {
        self.state.mark_download_progress(downloaded, total);
        self.paint();
    }

    fn finishing(&self) {
        self.state.mark_finishing();
        self.paint();
    }
}

#[cfg(test)]
mod tests;
