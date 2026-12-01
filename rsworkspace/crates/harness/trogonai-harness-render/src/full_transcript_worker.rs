//! Background preparation for full-transcript viewport windows.

use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::build_checkpoint::{BuildCheckpoint, BuildCheckpointError};
use crate::command_output_runtime::CommandOutputBlock;
use crate::frame_layout::TranscriptFlowPreview;
use crate::full_transcript_screen::{
    FullDiffResolver, Projection, ProjectionMeasurement, ProjectionRenderError, build_projection,
    build_projection_with_diff_resolver, measure_projection_interruptible,
    render_projection_viewport_source_interruptible,
};
use crate::source_preparation::TranscriptPreparationSource;
use crate::transcript_blocks::{Styles, ToolDetailRecord, TranscriptEntry};
use thiserror::Error;
use trogonai_harness_output::transcript;
use trogonai_harness_output::{Candidates, EntryId};
use trogonai_harness_session::child_store::SessionChildCapability;
use trogonai_harness_types::ToolLifecycleId;

use crate::full_transcript_page::{Request, SourceRange, same_request, same_surface};

mod constants;
pub use constants::PREPARED_CACHE_OVERSCAN_MAX_ROWS;

/// Row window to prepare around a full-transcript scroll target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowRequest {
    /// Page-load identity for the source slice.
    pub page_request: Request,
    /// Target scroll offset within the measured projection.
    pub target_offset: u32,
    /// First prepared row, inclusive.
    pub start_row: u32,
    /// Number of prepared rows.
    pub row_count: u16,
}

/// Retained full diff bytes keyed by inline marker identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FullDiffSnapshot {
    /// Inline marker identity.
    pub marker_id: u32,
    /// Owned diff bytes.
    pub content: Vec<u8>,
}

/// Source slice assembled for one full-transcript page build.
#[derive(Debug)]
pub struct Source {
    /// Page-load identity.
    pub request: Request,
    /// Bounded entry range in the live transcript.
    pub range: SourceRange,
    /// Retained transcript entries for the page.
    pub entries: Vec<TranscriptEntry>,
    /// Expanded tool details for the page.
    pub details: Vec<ToolDetailRecord>,
    /// Retained command-output blocks for the page.
    pub command_blocks: Vec<CommandOutputBlock>,
    /// Retained full diffs keyed by inline marker.
    pub full_diffs: Vec<FullDiffSnapshot>,
    /// Tool lifecycles whose arguments are covered by full diffs.
    pub full_diff_lifecycles: Vec<ToolLifecycleId>,
    /// Active transcript styles.
    pub styles: Styles<'static>,
    /// Session child capability for stored results on this page.
    pub capability: Option<SessionChildCapability>,
    /// Presentation state used to pick the initial viewport offset.
    pub presentation: transcript::State,
    /// Visible viewport height in rows.
    pub visible_rows: u16,
}

impl Source {
    /// Returns a full-diff resolver when any retained diff state exists.
    #[must_use]
    pub fn full_diff_resolver(&self) -> Option<&dyn FullDiffResolver> {
        if self.full_diffs.is_empty() && self.full_diff_lifecycles.is_empty() {
            None
        } else {
            Some(self)
        }
    }

    /// Retains full diff bytes for one inline marker.
    pub fn append_full_diff(&mut self, marker_id: u32, content: impl Into<Vec<u8>>) {
        self.full_diffs.push(FullDiffSnapshot {
            marker_id,
            content: content.into(),
        });
    }

    /// Records that full diff content already covers one tool lifecycle.
    pub fn append_full_diff_lifecycle(&mut self, lifecycle_id: ToolLifecycleId) {
        self.full_diff_lifecycles.push(lifecycle_id);
    }

    /// Moves installable detail and capability state out of this source.
    #[must_use]
    pub fn take_installed_source(&mut self) -> InstalledSource {
        InstalledSource {
            request: self.request,
            range: self.range,
            details: std::mem::take(&mut self.details),
            capability: self.capability.take(),
        }
    }

    /// Selects the viewport offset for this source's presentation state.
    #[must_use]
    pub fn select_visual_offset(&self, measurement: &ProjectionMeasurement) -> u32 {
        let visible_rows = self.visible_rows.max(1);
        let item_rows: Vec<transcript::ItemRow> = measurement
            .item_rows
            .iter()
            .map(|row| transcript::ItemRow {
                entry: EntryId::new(row.entry_id),
                row: row.row,
            })
            .collect();
        self.presentation
            .select_visual_offset(measurement.total_rows, visible_rows, &item_rows)
            .offset
    }
}

impl FullDiffResolver for Source {
    fn full_for_marker(&self, id: u32) -> Option<&[u8]> {
        self.full_diffs
            .iter()
            .find(|diff| diff.marker_id == id)
            .map(|diff| diff.content.as_slice())
    }

    fn has_full_for_lifecycle(&self, lifecycle_id: &ToolLifecycleId) -> bool {
        self.full_diff_lifecycles
            .iter()
            .any(|candidate| candidate == lifecycle_id)
    }
}

/// Installed projection state borrowed from a completed page build.
#[derive(Debug)]
pub struct InstalledSource {
    /// Page-load identity.
    pub request: Request,
    /// Bounded entry range in the live transcript.
    pub range: SourceRange,
    /// Expanded tool details retained for rendering.
    pub details: Vec<ToolDetailRecord>,
    /// Session child capability for stored results on this page.
    pub capability: Option<SessionChildCapability>,
}

/// One indexed full-transcript window prepared for paint.
#[derive(Debug)]
pub struct PreparedWindow {
    /// Indexed transcript bytes and row geometry.
    pub source: TranscriptPreparationSource,
    /// First prepared row, inclusive.
    pub start_row: u32,
    /// Target scroll offset within the measured projection.
    pub target_offset: u32,
}

/// Computes the prepared row window that covers one complete visible viewport.
#[must_use]
pub fn prepared_window_request(
    page_request: Request,
    total_rows: u32,
    target_offset: u32,
    visible_rows: u16,
) -> WindowRequest {
    let bounded_visible_rows = visible_rows.max(1);
    let cache_rows =
        bounded_visible_rows.max(PREPARED_CACHE_OVERSCAN_MAX_ROWS.min(bounded_visible_rows.saturating_mul(3)));
    let overscan = (cache_rows - bounded_visible_rows) / 2;
    let max_start = total_rows.saturating_sub(u32::from(cache_rows));
    WindowRequest {
        page_request,
        target_offset,
        start_row: target_offset.saturating_sub(u32::from(overscan)).min(max_start),
        row_count: cache_rows,
    }
}

/// Deep-clones one command-output block for a page snapshot.
#[must_use]
pub fn clone_command_block_for_page_snapshot(source: &CommandOutputBlock) -> CommandOutputBlock {
    source.clone()
}

/// Failure while preparing one indexed full-transcript window.
#[derive(Debug, Error)]
pub enum PrepareWindowError {
    /// Viewport rendering failed or was interrupted.
    #[error(transparent)]
    Render(#[from] ProjectionRenderError),
    /// Line indexing failed or was interrupted.
    #[error(transparent)]
    LineIndex(#[from] BuildCheckpointError),
}

/// Full page build failed during background preparation.
#[derive(Debug, Error)]
pub enum PageBuildError {
    /// Projection measurement or rendering failed or was interrupted.
    #[error(transparent)]
    Render(#[from] ProjectionRenderError),
    /// Prepared-window indexing failed or was interrupted.
    #[error(transparent)]
    Prepare(#[from] PrepareWindowError),
}

/// Background page build failed to start or was already running.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum FullTranscriptPageWorkerError {
    /// Another page task is still active.
    #[error("full transcript page worker is busy")]
    Busy,
    /// The background worker thread could not be started.
    #[error("full transcript page worker failed to start")]
    ThreadSpawn,
}

/// Background window preparation failed to start or was already running.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum FullTranscriptWindowWorkerError {
    /// Another window task is still active.
    #[error("full transcript window worker is busy")]
    Busy,
    /// The background worker thread could not be started.
    #[error("full transcript window worker failed to start")]
    ThreadSpawn,
}

/// Background worker that prepares one full-transcript viewport window.
pub struct WindowTask {
    thread: Option<std::thread::JoinHandle<()>>,
    done: Arc<AtomicBool>,
    cancel_requested: Arc<AtomicBool>,
    request: WindowRequest,
    prepared_window: Arc<Mutex<Option<PreparedWindow>>>,
    failure: Arc<Mutex<Option<PrepareWindowError>>>,
}

impl WindowTask {
    /// Returns the window request the worker was preparing.
    #[must_use]
    pub fn request(&self) -> WindowRequest {
        self.request
    }

    /// Takes the failure when the worker finished unsuccessfully.
    #[must_use]
    pub fn take_failure(&mut self) -> Option<PrepareWindowError> {
        self.failure.lock().expect("window task failure mutex poisoned").take()
    }

    /// Takes the prepared window when the worker finished successfully.
    #[must_use]
    pub fn take_prepared_window(&mut self) -> Option<PreparedWindow> {
        self.prepared_window
            .lock()
            .expect("prepared window mutex poisoned")
            .take()
    }

    /// Whether the worker finished, successfully or not.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    /// Whether cancellation was requested before the worker finished.
    #[must_use]
    pub fn was_cancelled(&self) -> bool {
        self.cancel_requested.load(Ordering::Acquire)
    }

    fn run(
        cancel_requested: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
        request: WindowRequest,
        projection: Arc<Mutex<Projection>>,
        capability: Option<Arc<Mutex<SessionChildCapability>>>,
        prepared_window: Arc<Mutex<Option<PreparedWindow>>>,
        failure: Arc<Mutex<Option<PrepareWindowError>>>,
    ) {
        let mut checkpoint = BuildCheckpoint::init({
            let cancel_requested = Arc::clone(&cancel_requested);
            move || cancel_requested.load(Ordering::Acquire)
        });
        let mut projection = projection.lock().expect("projection mutex poisoned");
        let mut capability = capability
            .as_ref()
            .map(|capability| capability.lock().expect("capability mutex poisoned"));
        let result = prepare_window_interruptible(
            &mut projection,
            capability.as_deref_mut(),
            request,
            Some(&mut checkpoint),
        );
        match result {
            Ok(window) => {
                *prepared_window.lock().expect("prepared window mutex poisoned") = Some(window);
            }
            Err(error) => {
                *failure.lock().expect("window task failure mutex poisoned") = Some(error);
            }
        }
        done.store(true, Ordering::Release);
    }
}

impl Drop for WindowTask {
    fn drop(&mut self) {
        self.cancel_requested.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Serializes one background full-transcript window preparation at a time.
#[derive(Default)]
pub struct WindowLoad {
    task: Option<WindowTask>,
}

impl std::fmt::Debug for WindowLoad {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WindowLoad")
            .field("busy", &self.busy())
            .finish()
    }
}

impl WindowLoad {
    /// Cancels and joins any active window worker.
    pub fn deinit(&mut self) {
        self.task = None;
    }

    /// Returns whether a window worker is still running.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.task.is_some()
    }

    /// Starts preparing one viewport window around `projection`.
    pub fn schedule(
        &mut self,
        request: WindowRequest,
        projection: Arc<Mutex<Projection>>,
        capability: Option<Arc<Mutex<SessionChildCapability>>>,
    ) -> Result<(), FullTranscriptWindowWorkerError> {
        if self.task.is_some() {
            return Err(FullTranscriptWindowWorkerError::Busy);
        }
        let cancel_requested = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let prepared_window = Arc::new(Mutex::new(None));
        let failure = Arc::new(Mutex::new(None));
        let thread = std::thread::Builder::new()
            .name("trogonai-full-transcript-window".into())
            .spawn({
                let cancel_requested = Arc::clone(&cancel_requested);
                let done = Arc::clone(&done);
                let prepared_window = Arc::clone(&prepared_window);
                let failure = Arc::clone(&failure);
                move || {
                    WindowTask::run(
                        cancel_requested,
                        done,
                        request,
                        projection,
                        capability,
                        prepared_window,
                        failure,
                    );
                }
            })
            .map_err(|_| FullTranscriptWindowWorkerError::ThreadSpawn)?;
        self.task = Some(WindowTask {
            thread: Some(thread),
            done,
            cancel_requested,
            request,
            prepared_window,
            failure,
        });
        Ok(())
    }

    /// Requests cancellation of the active worker without waiting for it.
    pub fn cancel_active(&mut self) {
        let Some(task) = self.task.as_ref() else {
            return;
        };
        task.cancel_requested.store(true, Ordering::Release);
    }

    /// Returns whether an uncancelled worker is preparing `target_offset`.
    #[must_use]
    pub fn has_target(&self, target_offset: u32) -> bool {
        let Some(task) = self.task.as_ref() else {
            return false;
        };
        task.request.target_offset == target_offset && !task.cancel_requested.load(Ordering::Acquire)
    }

    /// Takes the completed worker when its background thread has finished.
    #[must_use]
    pub fn take_completed(&mut self) -> Option<WindowTask> {
        let task = self.task.as_ref()?;
        if !task.is_done() {
            return None;
        }
        self.task.take()
    }
}

struct SourceDiffResolver<'source> {
    full_diffs: &'source [FullDiffSnapshot],
    lifecycles: &'source [ToolLifecycleId],
}

impl FullDiffResolver for SourceDiffResolver<'_> {
    fn full_for_marker(&self, id: u32) -> Option<&[u8]> {
        self.full_diffs
            .iter()
            .find(|diff| diff.marker_id == id)
            .map(|diff| diff.content.as_slice())
    }

    fn has_full_for_lifecycle(&self, lifecycle_id: &ToolLifecycleId) -> bool {
        self.lifecycles.iter().any(|candidate| candidate == lifecycle_id)
    }
}

/// Background worker that builds one full-transcript page projection and window.
pub struct Task {
    thread: Option<std::thread::JoinHandle<()>>,
    done: Arc<AtomicBool>,
    cancel_requested: Arc<AtomicBool>,
    source: Arc<Mutex<Source>>,
    projection: Arc<Mutex<Option<Projection>>>,
    prepared_window: Arc<Mutex<Option<PreparedWindow>>>,
    failure: Arc<Mutex<Option<PageBuildError>>>,
}

impl Task {
    /// Takes the failure when the worker finished unsuccessfully.
    #[must_use]
    pub fn take_failure(&mut self) -> Option<PageBuildError> {
        self.failure.lock().expect("page task failure mutex poisoned").take()
    }

    /// Takes the built projection when the worker finished successfully.
    #[must_use]
    pub fn take_projection(&mut self) -> Option<Projection> {
        self.projection.lock().expect("page projection mutex poisoned").take()
    }

    /// Moves installable detail and capability state out of the page source.
    #[must_use]
    pub fn take_installed_source(&mut self) -> InstalledSource {
        self.source
            .lock()
            .expect("page source mutex poisoned")
            .take_installed_source()
    }

    /// Takes the prepared window when the worker finished successfully.
    #[must_use]
    pub fn take_prepared_window(&mut self) -> Option<PreparedWindow> {
        self.prepared_window
            .lock()
            .expect("page prepared window mutex poisoned")
            .take()
    }

    /// Whether the worker finished, successfully or not.
    #[must_use]
    fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    /// Whether cancellation was requested before the worker finished.
    #[must_use]
    pub fn was_cancelled(&self) -> bool {
        self.cancel_requested.load(Ordering::Acquire)
    }

    /// Returns the page request the worker was building.
    #[must_use]
    pub fn page_request(&self) -> Request {
        self.source.lock().expect("page source mutex poisoned").request
    }

    fn run(
        cancel_requested: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
        source: Arc<Mutex<Source>>,
        projection: Arc<Mutex<Option<Projection>>>,
        prepared_window: Arc<Mutex<Option<PreparedWindow>>>,
        failure: Arc<Mutex<Option<PageBuildError>>>,
    ) {
        let mut checkpoint = BuildCheckpoint::init({
            let cancel_requested = Arc::clone(&cancel_requested);
            move || cancel_requested.load(Ordering::Acquire)
        });
        let mut built_projection = {
            let source = source.lock().expect("page source mutex poisoned");
            build_projection_from_source(&source)
        };
        let measurement = {
            let mut source = source.lock().expect("page source mutex poisoned");
            let cols = source.request.cols;
            block_on(measure_projection_interruptible(
                &mut built_projection,
                source.capability.as_mut(),
                None,
                cols,
                Some(&mut checkpoint),
            ))
        };
        let measurement = match measurement {
            Ok(measurement) => measurement,
            Err(error) => {
                *failure.lock().expect("page task failure mutex poisoned") = Some(PageBuildError::Render(error));
                done.store(true, Ordering::Release);
                return;
            }
        };
        let window_request = {
            let source = source.lock().expect("page source mutex poisoned");
            let visible_rows = source.visible_rows.max(1);
            let selected_offset = source.select_visual_offset(&measurement);
            prepared_window_request(source.request, measurement.total_rows, selected_offset, visible_rows)
        };
        let prepared = {
            let mut source = source.lock().expect("page source mutex poisoned");
            prepare_window_interruptible(
                &mut built_projection,
                source.capability.as_mut(),
                window_request,
                Some(&mut checkpoint),
            )
        };
        match prepared {
            Ok(window) => {
                *projection.lock().expect("page projection mutex poisoned") = Some(built_projection);
                *prepared_window.lock().expect("page prepared window mutex poisoned") = Some(window);
            }
            Err(error) => {
                *failure.lock().expect("page task failure mutex poisoned") = Some(PageBuildError::Prepare(error));
            }
        }
        done.store(true, Ordering::Release);
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        self.cancel_requested.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Serializes one background full-transcript page build at a time.
#[derive(Default)]
pub struct Load {
    task: Option<Task>,
}

impl std::fmt::Debug for Load {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Load").field("busy", &self.busy()).finish()
    }
}

impl Load {
    /// Cancels and joins any active page worker.
    pub fn deinit(&mut self) {
        self.task = None;
    }

    /// Returns whether a page worker is still running.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.task.is_some()
    }

    /// Starts building one full-transcript page from `source`.
    pub fn schedule(&mut self, source: Source) -> Result<(), FullTranscriptPageWorkerError> {
        if self.task.is_some() {
            return Err(FullTranscriptPageWorkerError::Busy);
        }
        let cancel_requested = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let source = Arc::new(Mutex::new(source));
        let projection = Arc::new(Mutex::new(None));
        let prepared_window = Arc::new(Mutex::new(None));
        let failure = Arc::new(Mutex::new(None));
        let thread = std::thread::Builder::new()
            .name("trogonai-full-transcript-page".into())
            .spawn({
                let cancel_requested = Arc::clone(&cancel_requested);
                let done = Arc::clone(&done);
                let source = Arc::clone(&source);
                let projection = Arc::clone(&projection);
                let prepared_window = Arc::clone(&prepared_window);
                let failure = Arc::clone(&failure);
                move || {
                    Task::run(cancel_requested, done, source, projection, prepared_window, failure);
                }
            })
            .map_err(|_| FullTranscriptPageWorkerError::ThreadSpawn)?;
        self.task = Some(Task {
            thread: Some(thread),
            done,
            cancel_requested,
            source,
            projection,
            prepared_window,
            failure,
        });
        Ok(())
    }

    /// Requests cancellation of the active worker without waiting for it.
    pub fn cancel_active(&mut self) {
        let Some(task) = self.task.as_ref() else {
            return;
        };
        task.cancel_requested.store(true, Ordering::Release);
    }

    /// Takes the completed worker when its background thread has finished.
    #[must_use]
    pub fn take_completed(&mut self) -> Option<Task> {
        let task = self.task.as_ref()?;
        if !task.is_done() {
            return None;
        }
        self.task.take()
    }

    /// Returns whether an uncancelled worker is building `request`.
    #[must_use]
    pub fn has_request(&self, request: Request) -> bool {
        let Some(task) = self.task.as_ref() else {
            return false;
        };
        if task.cancel_requested.load(Ordering::Acquire) {
            return false;
        }
        let source = task.source.lock().expect("page source mutex poisoned");
        same_request(source.request, request)
    }

    /// Returns whether an uncancelled worker matches `request` surface geometry.
    #[must_use]
    pub fn has_compatible_request(&self, request: Request) -> bool {
        let Some(task) = self.task.as_ref() else {
            return false;
        };
        if task.cancel_requested.load(Ordering::Acquire) {
            return false;
        }
        let source = task.source.lock().expect("page source mutex poisoned");
        same_surface(source.request, request)
    }
}

fn build_projection_from_source(source: &Source) -> Projection {
    if source.full_diffs.is_empty() && source.full_diff_lifecycles.is_empty() {
        build_projection(
            &source.entries,
            &source.details,
            &source.command_blocks,
            source.styles,
            source.request.cols,
            None,
        )
    } else {
        let resolver = SourceDiffResolver {
            full_diffs: &source.full_diffs,
            lifecycles: &source.full_diff_lifecycles,
        };
        build_projection_with_diff_resolver(
            &source.entries,
            &source.details,
            &source.command_blocks,
            source.styles,
            source.request.cols,
            None,
            Some(&resolver),
        )
    }
}

fn prepare_window_interruptible<F>(
    projection: &mut Projection,
    capability: Option<&mut SessionChildCapability>,
    request: WindowRequest,
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
) -> Result<PreparedWindow, PrepareWindowError>
where
    F: FnMut() -> bool,
{
    let bytes = block_on(render_projection_viewport_source_interruptible(
        projection,
        capability,
        None,
        request.page_request.cols,
        request.row_count,
        request.start_row,
        checkpoint.as_deref_mut(),
    ))?;
    let mut source = indexed_full_transcript_window_source(request.page_request.cols, bytes);
    source.ensure_line_index_interruptible(checkpoint)?;
    let total_rows = source.transcript_visual_row_offsets.last().copied().unwrap_or(0);
    source.preview.natural_visual_rows =
        u16::try_from(total_rows.min(u32::from(u16::MAX))).expect("natural visual rows fit in u16");
    Ok(PreparedWindow {
        source,
        start_row: request.start_row,
        target_offset: request.target_offset,
    })
}

fn indexed_full_transcript_window_source(cols: u16, bytes: Vec<u8>) -> TranscriptPreparationSource {
    TranscriptPreparationSource {
        bytes,
        folded_summary_indices: Vec::new(),
        line_provenance: Vec::new(),
        publication_entries: Vec::new(),
        publication_owned_end: 0,
        preview: TranscriptFlowPreview {
            natural_visual_rows: 0,
            replaceable_row: 1,
            ..TranscriptFlowPreview::default()
        },
        tail_kind: None,
        tracked_entry_id: None,
        tracked_entry_start_line: None,
        replaceable_last_line: false,
        replaceable_start: 0,
        replaceable_row: 1,
        welcome_cut_line: None,
        welcome_boundary: None,
        columns: cols,
        recorded_entries_authoritative: false,
        cache_origin_untrimmed: false,
        hard_line_starts: Vec::new(),
        hard_lines_end_with_newline: false,
        transcript_visible_lines: Vec::new(),
        transcript_line_visual_rows: Vec::new(),
        transcript_visual_row_offsets: Vec::new(),
        finality: Candidates::default(),
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    futures_executor::block_on(future)
}

#[cfg(test)]
mod tests;
