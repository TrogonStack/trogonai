//! Which file-picker rows are prepared, presented, and trusted.

use trogonai_harness_text::picker_path::AtPathQuery;
use trogonai_harness_types::list_window::Window;

pub use crate::constants::{CAPACITY, MAX_PATH_LEN};

/// What the picker knows about its current completion set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Status {
    /// Results are still being fetched.
    #[default]
    Loading,
    /// Rows are ready to show.
    Ready,
    /// The lookup succeeded with no matches.
    Empty,
    /// The lookup could not be completed.
    Unavailable,
    /// Prepared rows differ from what was last acknowledged.
    Stale,
}

/// Whether a completion names a file or a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CandidateKind {
    /// A regular file.
    File,
    /// A directory.
    Directory,
}

/// A stretch of a path the query matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MatchSpan {
    /// Where the stretch starts, in bytes.
    pub byte_start: usize,
    /// Where the stretch ends, in bytes.
    pub byte_end: usize,
}

/// One ranked answer to a file-picker query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    /// The path, owned independently of any index generation.
    pub path: String,
    /// Whether it names a file or a directory.
    pub kind: CandidateKind,
    /// The stretches of the path the query matched, in order.
    pub matched_spans: Vec<MatchSpan>,
}

/// Borrowed inputs for [`Rows::copy`].
#[derive(Debug, Clone, Copy)]
pub struct SearchResultRef<'a> {
    /// The path being ranked.
    pub path: &'a str,
    /// Whether it names a file or a directory.
    pub kind: CandidateKind,
    /// The stretches of the path the query matched.
    pub matched_spans: &'a [MatchSpan],
}

/// Owned completion rows that do not borrow an index generation or producer stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rows {
    results: Vec<SearchResult>,
}

impl Rows {
    /// Copies `source` into independently owned storage.
    ///
    /// # Errors
    ///
    /// Returns [`RowsCopyError::NoSpaceLeft`] when `source` exceeds [`CAPACITY`]
    /// or any path or span list exceeds [`MAX_PATH_LEN`].
    pub fn copy(source: &[SearchResultRef<'_>]) -> Result<Self, RowsCopyError> {
        if source.len() > CAPACITY {
            return Err(RowsCopyError::NoSpaceLeft);
        }
        let mut results = Vec::with_capacity(source.len());
        for item in source {
            if item.path.len() > MAX_PATH_LEN || item.matched_spans.len() > MAX_PATH_LEN {
                return Err(RowsCopyError::NoSpaceLeft);
            }
            results.push(SearchResult {
                path: item.path.to_owned(),
                kind: item.kind,
                matched_spans: item.matched_spans.to_vec(),
            });
        }
        Ok(Self { results })
    }

    /// The copied rows.
    #[must_use]
    pub fn results(&self) -> &[SearchResult] {
        &self.results
    }
}

/// Why [`Rows::copy`] refused a batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RowsCopyError {
    /// The batch or one of its paths or span lists exceeds the bounded storage.
    #[error("file-picker rows exceed bounded storage")]
    NoSpaceLeft,
}

/// Value-only identity of one readable index prefix.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ReadableRevision {
    /// Which workspace scope produced the index.
    pub scope_epoch: u64,
    /// Which generation of the index is readable.
    pub generation: usize,
    /// How many paths the generation holds.
    pub count: usize,
    /// Whether the generation is idle, loading, ready, failed, or canceled.
    pub state: IndexState,
}

/// Whether an index generation can be read yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum IndexState {
    /// No generation is active.
    #[default]
    Idle,
    /// A generation is being built.
    Loading,
    /// A generation is ready to search.
    Ready,
    /// Building the generation failed.
    Failed,
    /// Building the generation was canceled.
    Canceled,
}

/// What the UI captured when it last rendered a committed rowset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Receipt {
    /// Which query episode the receipt belongs to.
    pub episode: u64,
    /// Which staged revision the receipt names.
    pub revision: u64,
    /// Which row was highlighted, if any.
    pub selected: Option<usize>,
    /// Where the visible window started.
    pub window_start: usize,
}

/// What a file picker should draw for one query episode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View<'a> {
    /// Rows to show, borrowed from prepared or presented storage.
    pub items: &'a [SearchResult],
    /// What the picker should say about those rows.
    pub status: Status,
    /// The receipt needed to acknowledge this view, if any.
    pub receipt: Option<Receipt>,
}

impl<'a> Default for View<'a> {
    fn default() -> Self {
        Self {
            items: &[],
            status: Status::Loading,
            receipt: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    id: u64,
    episode: u64,
    status: Status,
    rows: Option<Rows>,
}

impl Snapshot {
    fn items(&self) -> &[SearchResult] {
        self.rows.as_ref().map_or(&[], Rows::results)
    }
}

/// Owned file-picker completion state for one inline `@` query.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileCompletionState {
    active: bool,
    indexed: bool,
    scope_epoch: u64,
    episode: u64,
    next_revision: u64,
    raw_query: Vec<u8>,
    raw_len: usize,
    lookup_query: Vec<u8>,
    lookup_len: Option<usize>,
    at_offset: usize,
    token_start: usize,
    replace_end: usize,
    quoted: bool,
    source: Option<ReadableRevision>,
    lookup_dirty: bool,
    directory_request: Option<u64>,
    refresh_requested: bool,
    trusted: bool,
    selection_missing: bool,
    prepared: Option<Snapshot>,
    presented: Option<Snapshot>,
}

impl FileCompletionState {
    /// No query is active and nothing has been staged.
    #[must_use]
    pub fn new() -> Self {
        Self {
            raw_query: vec![0; 2 * MAX_PATH_LEN + 2],
            lookup_query: vec![0; MAX_PATH_LEN],
            ..Self::default()
        }
    }

    /// Forgets every staged and presented rowset.
    pub fn clear(&mut self) {
        self.prepared = None;
        self.presented = None;
    }

    /// Ends the current query episode and drops every staged authority.
    pub fn invalidate(&mut self) {
        self.episode = self.episode.wrapping_add(1);
        self.active = false;
        self.trusted = false;
        self.source = None;
        self.lookup_dirty = true;
        self.directory_request = None;
        self.refresh_requested = false;
        self.selection_missing = false;
        self.clear();
    }

    /// Marks the presented rowset as no longer authoritative.
    pub const fn distrust(&mut self) {
        self.trusted = false;
    }

    /// Reconciles owned binding state without I/O.
    ///
    /// Oversized queries cannot acquire results; their bounded prefix is retained
    /// only to avoid repeated failures.
    #[must_use]
    pub fn reconcile(&mut self, query: Option<AtPathQuery<'_>>, scope_epoch: u64, indexed: bool) -> bool {
        let Some(query) = query else {
            if !self.active {
                return false;
            }
            self.invalidate();
            return true;
        };

        let kept = query.query.len().min(self.raw_query.len());
        if self.active
            && self.scope_epoch == scope_epoch
            && self.indexed == indexed
            && self.at_offset == query.at_offset
            && self.token_start == query.token_start
            && self.replace_end == query.replace_end
            && self.quoted == query.quoted
            && self.raw_len == query.query.len()
            && self.raw_query[..kept] == query.query.as_bytes()[..kept]
        {
            return false;
        }

        let mut decoded_storage = [0_u8; MAX_PATH_LEN];
        let lookup = query
            .decoded_query(&mut decoded_storage)
            .ok()
            .filter(|bytes| bytes.len() <= self.lookup_query.len());
        let same_lookup = self.active
            && self.directory_request.is_none()
            && self.scope_epoch == scope_epoch
            && self.indexed == indexed
            && self.lookup_len.is_some()
            && lookup.is_some()
            && self.lookup_query[..self.lookup_len.expect("checked above")]
                == *lookup.expect("checked above").as_bytes();

        self.directory_request = None;
        self.refresh_requested =
            self.refresh_requested || !self.active || self.indexed != indexed || self.scope_epoch != scope_epoch;
        self.episode = self.episode.wrapping_add(1);
        self.active = true;
        self.indexed = indexed;
        self.scope_epoch = scope_epoch;
        self.raw_query[..kept].copy_from_slice(&query.query.as_bytes()[..kept]);
        self.raw_len = query.query.len();
        self.at_offset = query.at_offset;
        self.token_start = query.token_start;
        self.replace_end = query.replace_end;
        self.quoted = query.quoted;
        self.trusted = false;
        self.selection_missing = false;
        self.lookup_len = lookup.map(str::len);
        if let Some(bytes) = lookup {
            self.lookup_query[..bytes.len()].copy_from_slice(bytes.as_bytes());
        }

        if same_lookup && !self.lookup_dirty {
            if self.prepared.is_none() {
                self.prepared = self.presented.take();
            }
            if let Some(value) = self.prepared.as_mut() {
                value.episode = self.episode;
                value.id = self.next_revision;
                self.next_revision = self.next_revision.wrapping_add(1);
            }
        } else {
            self.lookup_dirty = true;
            self.source = None;
        }
        true
    }

    /// Whether a lookup is needed for `source`.
    #[must_use]
    pub fn needs_lookup(&self, source: ReadableRevision) -> bool {
        self.active && (self.lookup_dirty || self.source != Some(source))
    }

    /// Takes ownership of `rows`.
    ///
    /// A producer may stage data but cannot acknowledge presentation. Replacing
    /// prepared output never changes acceptance authority.
    pub fn stage(&mut self, source: ReadableRevision, status: Status, rows: Option<Rows>) {
        self.prepared = Some(Snapshot {
            id: self.next_revision,
            episode: self.episode,
            status,
            rows,
        });
        self.next_revision = self.next_revision.wrapping_add(1);
        self.source = Some(source);
        self.lookup_dirty = false;
    }

    fn current(&self) -> Option<&Snapshot> {
        if !self.active {
            return None;
        }
        if let Some(value) = self.presented.as_ref()
            && value.episode == self.episode
        {
            return Some(value);
        }
        None
    }

    /// The selected row, if the current set is trusted.
    #[must_use]
    pub fn selected(&self, index: usize) -> Option<&SearchResult> {
        if !self.trusted || self.selection_missing {
            return None;
        }
        let value = self.current()?;
        if value.status != Status::Ready || index >= value.items().len() {
            return None;
        }
        value.items().get(index)
    }

    /// Whether the trusted current set is explicitly empty.
    #[must_use]
    pub fn accepted_empty(&self) -> bool {
        let Some(value) = self.current() else {
            return false;
        };
        self.trusted && !self.selection_missing && value.status == Status::Empty
    }

    /// Marks the lookup dirty and asks for a refresh.
    pub fn retry(&mut self) {
        self.lookup_dirty = true;
        self.refresh_requested = true;
    }

    /// Marks the current selection as missing until navigation picks again.
    pub const fn reject_selection(&mut self) {
        self.selection_missing = true;
    }

    /// Moves the highlighted row when the current set is trusted.
    pub fn navigate(&mut self, index: &mut usize, window: &mut usize, delta: i32) {
        if !self.trusted {
            return;
        }
        let Some(value) = self.current() else {
            return;
        };
        let count = value.items().len();
        if count == 0 {
            return;
        }
        if self.selection_missing {
            *index = if delta < 0 { count - 1 } else { 0 };
            *window = 0;
            self.selection_missing = false;
        } else {
            Window::advance_selection(index, window, count, delta);
        }
    }

    /// What the picker should draw for the current episode.
    #[must_use]
    pub fn view(&self, index: usize, window: usize) -> View<'_> {
        if !self.active {
            return View::default();
        }
        let current_rows = self.current();
        let value = if let Some(ready) = self.prepared.as_ref().filter(|ready| ready.episode == self.episode) {
            ready
        } else if let Some(current) = current_rows {
            current
        } else {
            return View::default();
        };

        let mut selected_index = if !self.selection_missing && !value.items().is_empty() {
            Some(0)
        } else {
            None
        };
        if let Some(old) = current_rows
            && !old.items().is_empty()
        {
            selected_index = None;
            if !self.selection_missing && index < old.items().len() {
                let choice = &old.items()[index];
                selected_index = value
                    .items()
                    .iter()
                    .position(|item| item.kind == choice.kind && item.path == choice.path);
            }
        }

        let status = if (value.status == Status::Ready && selected_index.is_none())
            || (value.status == Status::Empty && self.selection_missing)
        {
            Status::Stale
        } else {
            value.status
        };

        View {
            items: value.items(),
            status,
            receipt: Some(Receipt {
                episode: self.episode,
                revision: value.id,
                selected: selected_index,
                window_start: window,
            }),
        }
    }

    /// Acknowledges the exact rowset named by `receipt`.
    pub fn acknowledge(&mut self, receipt: Receipt, index: &mut usize, window: &mut usize) {
        if !self.active || receipt.episode != self.episode {
            return;
        }
        if let Some(ready) = self.prepared.take()
            && ready.id == receipt.revision
            && ready.episode == receipt.episode
        {
            self.presented = Some(ready);
        }
        let Some(value) = self.current() else {
            return;
        };
        if value.id != receipt.revision {
            return;
        }
        self.selection_missing = self.selection_missing || (receipt.selected.is_none() && !value.items().is_empty());
        *index = receipt.selected.unwrap_or(0);
        *window = receipt.window_start;
        self.trusted = true;
    }
}

#[cfg(test)]
mod tests;
