//! The one file that says what sessions there are.
//!
//! Beside it the store keeps a much smaller aggregate cache, holding only how
//! many sessions there are, which was written last, and which was written last
//! under each project. A caller asking one of those three questions reads that
//! instead of the whole index, which is the point of it: it is a few hundred
//! bytes where the index is megabytes.

use crate::constants::CACHE_SCHEMA_VERSION;
pub use crate::constants::INDEX_FILE;
pub use crate::constants::MARKER_CONTENTS;
pub use crate::constants::MARKER_FILE;
pub use crate::constants::MAX_CACHE_BYTES;
pub use crate::constants::MAX_INDEX_BYTES;
use crate::constants::MIGRATION_OVERLAP_BYTES;
use crate::constants::MIGRATION_PREFIXES;
use crate::constants::MIGRATION_READ_BYTES;
use crate::constants::MIGRATION_SNAPSHOT_FILE;
pub use crate::constants::RELATIONSHIP_MIGRATION_CANDIDATE_LIMIT;
use crate::constants::SUMMARY_INDEX_SCHEMA_VERSION as SCHEMA_VERSION;
use std::cmp::Ordering;
use std::fmt::Write as _;
use std::num::NonZeroUsize;
use std::path::Path;

use serde_json::Value;
use trogonai_harness_host::{DurableError, FileSystem, FsError, HostFailureError, LeafName, PrivateStore};
use trogonai_harness_types::ConversationLanguage;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;

use crate::layout::WorkspaceRoot;
use crate::store_types::{
    ResumableSessionContinuation, ResumableSessionPage, SessionListPage, SessionSummary, StateSummary,
};

/// The file is not a session index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the file is not a session index trogonai can read")]
pub struct InvalidSessionIndexError;

/// The former name of [`InvalidSessionIndexError`].
pub type InvalidSessionIndex = InvalidSessionIndexError;

/// Every session the runtime knows about, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionIndex {
    summaries: Vec<SessionSummary>,
}

impl SessionIndex {
    /// Holds these sessions, in the order a listing shows them.
    #[must_use]
    pub fn new(mut summaries: Vec<SessionSummary>) -> Self {
        sort_newest_first(&mut summaries);
        Self { summaries }
    }

    /// Reads an index.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidSessionIndexError`] when the text is not JSON, is not an
    /// object, was written to a different schema version, or holds a row the runtime
    /// cannot read. One unreadable row refuses the whole index, because a
    /// listing that is quietly short is a listing a person trusts and should
    /// not.
    pub fn parse(json_text: &str) -> Result<Self, InvalidSessionIndexError> {
        let document: Value = serde_json::from_str(json_text).map_err(|_| InvalidSessionIndexError)?;
        let root = document.as_object().ok_or(InvalidSessionIndexError)?;
        if root.get("schema_version").and_then(Value::as_i64) != Some(SCHEMA_VERSION) {
            return Err(InvalidSessionIndexError);
        }
        let rows = root
            .get("sessions")
            .and_then(Value::as_array)
            .ok_or(InvalidSessionIndexError)?;
        let mut summaries = Vec::with_capacity(rows.len());
        for row in rows {
            summaries.push(indexed_summary(row)?);
        }
        Ok(Self::new(summaries))
    }

    /// Keeps only the sessions filed under this project.
    #[must_use]
    pub fn for_workspace(mut self, workspace_root: &WorkspaceRoot) -> Self {
        self.summaries
            .retain(|summary| summary.workspace_root.as_ref() == Some(workspace_root));
        self
    }

    /// The sessions, newest first.
    #[must_use]
    pub fn summaries(&self) -> &[SessionSummary] {
        &self.summaries
    }

    /// Takes the sessions out.
    #[must_use]
    pub fn into_summaries(self) -> Vec<SessionSummary> {
        self.summaries
    }

    /// Writes the index out.
    #[must_use]
    pub fn encode(&self) -> String {
        let mut text = String::new();
        let _ = write!(text, "{{\"schema_version\":{SCHEMA_VERSION},\"sessions\":[");
        for (position, summary) in self.summaries.iter().enumerate() {
            if position > 0 {
                text.push(',');
            }
            write_summary(&mut text, summary);
        }
        text.push_str("]}");
        text
    }

    /// Puts this session in the index, replacing the row it already had.
    pub fn replace(&mut self, replacement: SessionSummary) {
        match self.summaries.iter_mut().find(|summary| summary.id == replacement.id) {
            Some(existing) => *existing = replacement,
            None => self.summaries.push(replacement),
        }
        sort_newest_first(&mut self.summaries);
    }

    /// Keeps the title this session was first given.
    ///
    /// Display metadata freezes at first derivation: once a row carries a
    /// title, a replacement keeps it rather than a title derived again from a
    /// history that may since have been compacted down to a summary.
    pub fn preserve_display_metadata(&self, replacement: &mut SessionSummary) {
        let Some(indexed) = self.summaries.iter().find(|summary| summary.id == replacement.id) else {
            return;
        };
        if !indexed.display_metadata_present {
            return;
        }
        let Some(frozen_title) = indexed.title.as_ref() else {
            return;
        };
        replacement.title = Some(frozen_title.clone());
        replacement.preview = indexed.preview.clone();
        replacement.display_metadata_present = true;
    }
}

/// Which sessions a page holds and where it starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageOptions {
    /// The project to list, or every project.
    pub workspace_root: Option<WorkspaceRoot>,
    /// The session already open, which a resume list has no reason to offer.
    pub active_id: Option<SessionId>,
    /// Where the previous page ended.
    pub continuation: Option<ResumableSessionContinuation>,
    /// How many sessions the page holds.
    pub limit: NonZeroUsize,
    /// Whether to leave out sessions nothing was ever said in.
    pub resumable_only: bool,
    /// Search text a session must match to be listed; empty lists them all.
    pub query: String,
}

impl PageOptions {
    /// A page of this many sessions, over every session there is.
    #[must_use]
    pub const fn new(limit: NonZeroUsize) -> Self {
        Self {
            workspace_root: None,
            active_id: None,
            continuation: None,
            limit,
            resumable_only: false,
            query: String::new(),
        }
    }

    /// Lists only the sessions that match this search text.
    #[must_use]
    pub fn matching(mut self, query: impl Into<String>) -> Self {
        self.query = query.into();
        self
    }

    /// Lists only the sessions filed under this project.
    #[must_use]
    pub fn in_workspace(mut self, workspace_root: WorkspaceRoot) -> Self {
        self.workspace_root = Some(workspace_root);
        self
    }

    /// Starts after where the previous page ended.
    #[must_use]
    pub fn after(mut self, continuation: ResumableSessionContinuation) -> Self {
        self.continuation = Some(continuation);
        self
    }

    /// Leaves out the session that is already open.
    #[must_use]
    pub fn excluding(mut self, active_id: SessionId) -> Self {
        self.active_id = Some(active_id);
        self
    }

    /// Leaves out sessions there is nothing to resume in.
    ///
    /// A session with no turns still counts when it has a checkpoint or owns
    /// subagent sessions: either is content worth opening again.
    #[must_use]
    pub const fn only_resumable(mut self) -> Self {
        self.resumable_only = true;
        self
    }

    fn matches(&self, summary: &SessionSummary) -> bool {
        if let Some(workspace_root) = &self.workspace_root
            && summary.workspace_root.as_ref() != Some(workspace_root)
        {
            return false;
        }
        if self.resumable_only && !summary.has_resumable_content() {
            return false;
        }
        if let Some(active_id) = &self.active_id
            && &summary.id == active_id
        {
            return false;
        }
        true
    }
}

/// Orders sessions by when they were last written, newest first.
///
/// Ties are broken by descending identifier, so two sessions written in the
/// same millisecond still have one fixed order across every page of a listing.
pub fn sort_newest_first(summaries: &mut [SessionSummary]) {
    summaries.sort_by(newest_first);
}

fn newest_first(left: &SessionSummary, right: &SessionSummary) -> Ordering {
    right
        .updated_at_ms
        .cmp(&left.updated_at_ms)
        .then_with(|| right.id.cmp(&left.id))
}

fn follows_continuation(summary: &SessionSummary, continuation: &ResumableSessionContinuation) -> bool {
    match summary.updated_at_ms.cmp(&continuation.updated_at_ms) {
        Ordering::Equal => summary.id < continuation.id,
        order => order == Ordering::Less,
    }
}

/// One page of sessions to resume, taken from summaries already newest first.
#[must_use]
pub fn resumable_page(summaries: &[SessionSummary], options: &PageOptions) -> ResumableSessionPage {
    let (summaries, has_more) = take_page(summaries, options);
    ResumableSessionPage { summaries, has_more }
}

/// One page of a session listing, taken from summaries already newest first.
///
/// The count of sessions that did not decode is the caller's to fill in: this
/// page comes from summaries that already read back.
#[must_use]
pub fn session_list_page(summaries: &[SessionSummary], options: &PageOptions) -> SessionListPage {
    let (summaries, has_more) = take_page(summaries, options);
    SessionListPage {
        summaries,
        has_more,
        skipped_invalid: 0,
    }
}

fn take_page(summaries: &[SessionSummary], options: &PageOptions) -> (Vec<SessionSummary>, bool) {
    let limit = options.limit.get();
    let mut page = Vec::with_capacity(limit);
    let query = trogonai_harness_text::menu_query::Query::new(&options.query);
    let floor = trogonai_harness_text::menu_query::filter_floor(
        summaries
            .iter()
            .filter(|summary| options.matches(summary))
            .map(|summary| crate::catalog::match_query(summary, &query)),
    );
    for summary in summaries.iter().filter(|summary| {
        options.matches(summary)
            && options
                .continuation
                .as_ref()
                .is_none_or(|continuation| follows_continuation(summary, continuation))
            && crate::catalog::match_query(summary, &query).is_some_and(|(tier, _)| tier >= floor)
    }) {
        if page.len() == limit {
            return (page, true);
        }
        page.push(summary.clone());
    }
    (page, false)
}

fn indexed_summary(value: &Value) -> Result<SessionSummary, InvalidSessionIndexError> {
    let row = value.as_object().ok_or(InvalidSessionIndexError)?;
    let id = SessionId::new(required_string(row.get("id"))?).map_err(|_| InvalidSessionIndexError)?;
    let conversation_language = ConversationLanguage::new(required_string(row.get("conversation_language"))?)
        .map_err(|_| InvalidSessionIndexError)?;
    Ok(SessionSummary {
        id,
        workspace_root: optional_string(row.get("workspace_root"))?.and_then(WorkspaceRoot::new),
        origin_workspace_root: optional_string(row.get("origin_workspace_root"))?.and_then(WorkspaceRoot::new),
        title: optional_string(row.get("title"))?.map(str::to_owned),
        preview: optional_string(row.get("preview"))?.map(str::to_owned),
        display_metadata_present: optional_bool(row.get("display_metadata_present"))?.unwrap_or(false),
        created_at_ms: UnixMillis::new(required_i64(row.get("created_at_ms"))?),
        updated_at_ms: UnixMillis::new(required_i64(row.get("updated_at_ms"))?),
        conversation_language,
        history_len: required_usize(row.get("history_len"))?,
        has_checkpoint: optional_bool(row.get("has_checkpoint"))?.unwrap_or(false),
        has_managed_children: optional_bool(row.get("has_managed_children"))?.unwrap_or(false),
    })
}

fn required_string(value: Option<&Value>) -> Result<&str, InvalidSessionIndexError> {
    value.and_then(Value::as_str).ok_or(InvalidSessionIndexError)
}

/// A key that may be absent or null, but is a string when it is neither.
fn optional_string(value: Option<&Value>) -> Result<Option<&str>, InvalidSessionIndexError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(InvalidSessionIndexError),
    }
}

/// A key that may be absent, but is a boolean when it is present.
///
/// Null is refused rather than read as absent, unlike an optional string: a
/// column the runtime writes as `true` or `false` and nothing else has no third state
/// to spell.
fn optional_bool(value: Option<&Value>) -> Result<Option<bool>, InvalidSessionIndexError> {
    match value {
        None => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(_) => Err(InvalidSessionIndexError),
    }
}

fn required_i64(value: Option<&Value>) -> Result<i64, InvalidSessionIndexError> {
    value.and_then(Value::as_i64).ok_or(InvalidSessionIndexError)
}

fn required_usize(value: Option<&Value>) -> Result<usize, InvalidSessionIndexError> {
    usize::try_from(required_i64(value)?).map_err(|_| InvalidSessionIndexError)
}

fn write_summary(out: &mut String, summary: &SessionSummary) {
    out.push_str("{\"id\":");
    write_string(out, summary.id.as_str());
    let _ = write!(
        out,
        ",\"created_at_ms\":{},\"updated_at_ms\":{}",
        summary.created_at_ms.as_millis(),
        summary.updated_at_ms.as_millis()
    );
    out.push_str(",\"workspace_root\":");
    write_optional_string(out, summary.workspace_root.as_ref().map(WorkspaceRoot::as_str));
    out.push_str(",\"origin_workspace_root\":");
    write_optional_string(out, summary.origin_workspace_root.as_ref().map(WorkspaceRoot::as_str));
    out.push_str(",\"conversation_language\":");
    write_string(out, summary.conversation_language.as_str());
    let _ = write!(
        out,
        ",\"history_len\":{},\"has_checkpoint\":{},\"has_managed_children\":{},\"display_metadata_present\":{},\"title\":",
        summary.history_len, summary.has_checkpoint, summary.has_managed_children, summary.display_metadata_present
    );
    write_optional_string(out, summary.title.as_deref());
    out.push_str(",\"preview\":");
    write_optional_string(out, summary.preview.as_deref());
    out.push('}');
}

fn write_optional_string(out: &mut String, text: Option<&str>) {
    match text {
        Some(text) => write_string(out, text),
        None => out.push_str("null"),
    }
}

fn write_string(out: &mut String, text: &str) {
    out.push_str(&serde_json::Value::String(text.to_owned()).to_string());
}

/// Why the aggregate cache could not be read.
#[derive(Debug, thiserror::Error)]
pub enum CacheError {
    /// There is no cache beside the index.
    #[error("the sessions directory has no summary cache")]
    Missing,
    /// What is there is not a cache the runtime can read.
    #[error(transparent)]
    Invalid(#[from] InvalidSessionIndexError),
    /// The cache holds more than one ever should.
    #[error("the session summary cache holds more than trogonai reads")]
    TooLarge,
    /// The cache could not be read at all.
    #[error(transparent)]
    Host(#[from] FsError),
}

/// The most recent session filed under one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceLatest {
    /// The project.
    pub workspace_root: WorkspaceRoot,
    /// The session under it that was minted last.
    pub session_id: SessionId,
}

/// How many sessions there are and which was written last.
///
/// # Errors
///
/// [`InvalidSessionIndexError`] when the text is not a JSON object, was written to a
/// different schema version, has no count, or names a latest session that is
/// not a session identifier.
pub fn parse_state_summary(json_text: &str) -> Result<StateSummary, InvalidSessionIndexError> {
    let document: Value = serde_json::from_str(json_text).map_err(|_| InvalidSessionIndexError)?;
    let root = cache_root(&document)?;
    let latest_id = match optional_string(root.get("latest_id"))? {
        Some(id) => Some(SessionId::new(id).map_err(|_| InvalidSessionIndexError)?),
        None => None,
    };
    Ok(StateSummary {
        count: required_usize(root.get("count"))?,
        latest_id,
    })
}

/// Which session under `workspace_root` was written last, if any was.
///
/// The first entry naming the project wins. The rest are still read, because a
/// cache holding something the runtime could not have written is one the runtime does not
/// believe the first half of either.
///
/// # Errors
///
/// [`InvalidSessionIndexError`] when the text is not a cache the runtime wrote, or when the
/// matching entry has no identifier or one that is not a session identifier.
pub fn parse_latest_workspace_session_id(
    json_text: &str,
    workspace_root: &WorkspaceRoot,
) -> Result<Option<SessionId>, InvalidSessionIndexError> {
    let document: Value = serde_json::from_str(json_text).map_err(|_| InvalidSessionIndexError)?;
    let root = cache_root(&document)?;
    let Some(entries) = root.get("latest_by_workspace") else {
        return Ok(None);
    };

    let mut matched: Option<SessionId> = None;
    for entry in entries.as_array().ok_or(InvalidSessionIndexError)? {
        let found = workspace_entry_id(entry, workspace_root)?;
        if matched.is_none() {
            matched = found;
        }
    }
    Ok(matched)
}

/// Reads how many sessions there are and which was written last.
///
/// # Errors
///
/// [`CacheError::Missing`] when there is no cache, [`CacheError::TooLarge`]
/// when what is there is larger than a cache, and [`CacheError::Invalid`] when
/// it is not one the runtime wrote.
pub async fn read_state_summary(files: &dyn FileSystem, path: &Path) -> Result<StateSummary, CacheError> {
    Ok(parse_state_summary(&read_cache(files, path).await?)?)
}

/// Reads which session under `workspace_root` was written last.
///
/// # Errors
///
/// See [`read_state_summary`].
pub async fn read_latest_workspace_session_id(
    files: &dyn FileSystem,
    path: &Path,
    workspace_root: &WorkspaceRoot,
) -> Result<Option<SessionId>, CacheError> {
    let text = read_cache(files, path).await?;
    Ok(parse_latest_workspace_session_id(&text, workspace_root)?)
}

/// Records a session as the latest under its project, if it is later than the
/// one already recorded there.
///
/// Later is by identifier rather than by clock: identifiers sort in the order
/// they were minted, so two sessions written in the same millisecond still have
/// an order between them, which two timestamps would not.
pub fn record_workspace_latest(
    latest: &mut Vec<WorkspaceLatest>,
    workspace_root: &WorkspaceRoot,
    session_id: &SessionId,
) {
    if let Some(entry) = latest.iter_mut().find(|entry| &entry.workspace_root == workspace_root) {
        if session_id.as_str() > entry.session_id.as_str() {
            entry.session_id = session_id.clone();
        }
        return;
    }
    latest.push(WorkspaceLatest {
        workspace_root: workspace_root.clone(),
        session_id: session_id.clone(),
    });
}

/// The cache document, once it is one the runtime wrote.
fn cache_root(document: &Value) -> Result<&serde_json::Map<String, Value>, InvalidSessionIndexError> {
    let root = document.as_object().ok_or(InvalidSessionIndexError)?;
    if root.get("schema_version").and_then(Value::as_i64) != Some(CACHE_SCHEMA_VERSION) {
        return Err(InvalidSessionIndexError);
    }
    Ok(root)
}

/// The identifier in one `latest_by_workspace` entry, if it names this project.
fn workspace_entry_id(
    entry: &Value,
    workspace_root: &WorkspaceRoot,
) -> Result<Option<SessionId>, InvalidSessionIndexError> {
    let row = entry.as_object().ok_or(InvalidSessionIndexError)?;
    // An entry with no `workspace_root` at all names no project rather than
    // naming a broken one, which is what lets a later runtime add columns here.
    let names_this_project = match row.get("workspace_root") {
        None => false,
        Some(Value::String(text)) => text == workspace_root.as_str(),
        Some(_) => return Err(InvalidSessionIndexError),
    };
    if !names_this_project {
        return Ok(None);
    }
    let id = required_string(row.get("id"))?;
    Ok(Some(SessionId::new(id).map_err(|_| InvalidSessionIndexError)?))
}

/// The cache's text, refusing anything too large to be one.
async fn read_cache(files: &dyn FileSystem, path: &Path) -> Result<String, CacheError> {
    let bytes = match files.read_prefix(path, MAX_CACHE_BYTES + 1).await {
        Ok(bytes) => bytes,
        Err(FsError::NotFound(_)) => return Err(CacheError::Missing),
        Err(error) => return Err(CacheError::Host(error)),
    };
    if bytes.len() > MAX_CACHE_BYTES {
        return Err(CacheError::TooLarge);
    }
    String::from_utf8(bytes).map_err(|_| CacheError::Invalid(InvalidSessionIndexError))
}

/// Why the index itself could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    /// The sessions directory has no index yet.
    #[error("the sessions directory has no session index")]
    Missing,
    /// What is there is not an index the runtime can read.
    #[error(transparent)]
    Invalid(#[from] InvalidSessionIndexError),
    /// The directory would not take the new contents.
    #[error(transparent)]
    Durable(#[from] DurableError),
    /// The directory could not be asked.
    #[error(transparent)]
    Host(#[from] HostFailureError),
}

/// Every session the index knows about, newest first.
///
/// An index being rewritten is refused rather than read: the marker beside it
/// says the rows on disk are a half-written listing, and a listing that is
/// quietly short is one a person trusts and should not.
///
/// # Errors
///
/// [`IndexError::Missing`] when there is no index, and [`IndexError::Invalid`]
/// when one is being rewritten, is larger than an index may be, or holds a row
/// The runtime cannot read.
pub async fn read_index(sessions: &PrivateStore) -> Result<SessionIndex, IndexError> {
    if marker_present(sessions).await? {
        return Err(InvalidSessionIndexError.into());
    }
    Ok(SessionIndex::parse(&read_index_text(sessions).await?)?)
}

/// One page of the index, newest first.
///
/// # Errors
///
/// See [`read_index`].
pub async fn read_index_page(
    sessions: &PrivateStore,
    options: &PageOptions,
) -> Result<ResumableSessionPage, IndexError> {
    Ok(resumable_page(read_index(sessions).await?.summaries(), options))
}

/// The sessions the index files under one project.
///
/// Unlike [`read_index`], this reads through an index that is being rewritten.
/// It answers with candidates rather than with a listing: a caller uses it to
/// decide which sessions are worth opening, and reads what it needs from the
/// sessions themselves.
///
/// # Errors
///
/// See [`read_index`].
pub async fn read_index_workspace_candidates(
    sessions: &PrivateStore,
    workspace_root: &WorkspaceRoot,
) -> Result<SessionIndex, IndexError> {
    let index = SessionIndex::parse(&read_index_text(sessions).await?)?;
    Ok(index.for_workspace(workspace_root))
}

/// Writes the index, all of it or none of it.
///
/// # Errors
///
/// [`IndexError::Durable`] when the directory would not take the new contents.
pub async fn write_index(sessions: &PrivateStore, index: &SessionIndex) -> Result<(), IndexError> {
    sessions
        .replace(&crate::own_names::fixed_leaf(INDEX_FILE), index.encode().as_bytes())
        .await?;
    Ok(())
}

/// Says the index is being rewritten and is not to be read.
///
/// # Errors
///
/// [`IndexError::Durable`] when the directory would not take the marker.
pub async fn write_index_marker(sessions: &PrivateStore) -> Result<(), IndexError> {
    sessions
        .replace(&crate::own_names::fixed_leaf(MARKER_FILE), MARKER_CONTENTS.as_bytes())
        .await?;
    Ok(())
}

/// Says the index is finished and may be read again.
///
/// A marker that is already gone is the state this asks for, so it is not an
/// error.
///
/// # Errors
///
/// [`IndexError::Invalid`] when something that is not the runtime's own marker holds the
/// name, and [`IndexError::Host`] when the directory will not give it up.
pub async fn remove_index_marker(sessions: &PrivateStore) -> Result<(), IndexError> {
    let marker = crate::own_names::fixed_leaf(MARKER_FILE);
    if open_verified(sessions, &marker).await?.is_none() {
        return Ok(());
    }
    match sessions.handle().remove_child(&marker).await {
        Ok(()) | Err(HostFailureError::NotFound) => {}
        Err(HostFailureError::Symlink | HostFailureError::WrongKind) => {
            return Err(InvalidSessionIndexError.into());
        }
        Err(failure) => return Err(IndexError::Host(failure)),
    }
    sessions.handle().sync().await.map_err(IndexError::Host)
}

/// Whether the marker saying the index is being rewritten is there.
async fn marker_present(sessions: &PrivateStore) -> Result<bool, IndexError> {
    Ok(open_verified(sessions, &crate::own_names::fixed_leaf(MARKER_FILE))
        .await?
        .is_some())
}

/// The index as text, refusing anything larger than an index may be.
async fn read_index_text(sessions: &PrivateStore) -> Result<String, IndexError> {
    let Some(file) = open_verified(sessions, &crate::own_names::fixed_leaf(INDEX_FILE)).await? else {
        return Err(IndexError::Missing);
    };
    let bytes = file
        .read_all(MAX_INDEX_BYTES)
        .await
        .map_err(|_| InvalidSessionIndexError)?;
    Ok(String::from_utf8(bytes).map_err(|_| InvalidSessionIndexError)?)
}

/// One of the index's own files, confirmed to be the runtime's own before it is read.
///
/// A link, a directory, a second name for the same bytes or anything readable
/// by somebody else is not a file the runtime wrote, and what it holds is not believed.
async fn open_verified(
    sessions: &PrivateStore,
    name: &LeafName,
) -> Result<Option<Box<dyn trogonai_harness_host::PrivateFileHandle>>, IndexError> {
    let file = match sessions.handle().open_child_file(name).await {
        Ok(Some(file)) => file,
        Ok(None) | Err(HostFailureError::NotFound) => return Ok(None),
        Err(HostFailureError::Symlink | HostFailureError::WrongKind) => {
            return Err(InvalidSessionIndexError.into());
        }
        Err(failure) => return Err(IndexError::Host(failure)),
    };
    if !file.stat().await?.is_private_file() {
        return Err(InvalidSessionIndexError.into());
    }
    Ok(Some(file))
}

/// Where a relationship migration stopped, and what it stopped in.
///
/// The three identifying fields are how the next pass tells "the file I was
/// walking" from "a file that has since been replaced". A snapshot that has
/// changed underneath is walked again from the start rather than resumed at an
/// offset that now falls in the middle of somewhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MigrationCursor {
    /// Which entry the snapshot was.
    pub inode: u64,
    /// How large it was.
    pub size: u64,
    /// When it last changed.
    pub modified_ns: i128,
    /// How far into it the last pass got.
    pub offset: u64,
}

/// The sessions one pass of a relationship migration found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MigrationCandidatePage {
    /// Where the next pass starts.
    pub cursor: MigrationCursor,
    /// The sessions this pass found, in the order the snapshot names them.
    pub ids: Vec<SessionId>,
    /// Whether there is more of the snapshot left to walk.
    pub has_more: bool,
}

/// Takes the copy of the index a relationship migration walks.
///
/// The index is confirmed to be one of the two shapes a migration understands,
/// and to end the way an index ends, before any of it is copied: a migration
/// that walked half a file would report half a listing as the whole of one.
///
/// # Errors
///
/// [`IndexError::Missing`] when there is no index to copy, and
/// [`IndexError::Invalid`] when what is there is not an index a migration
/// walks.
pub async fn refresh_migration_snapshot(sessions: &PrivateStore) -> Result<(), IndexError> {
    let Some(source) = open_verified(sessions, &crate::own_names::fixed_leaf(INDEX_FILE)).await? else {
        return Err(IndexError::Missing);
    };
    let size = source.stat().await?.size;
    let shortest = MIGRATION_PREFIXES[0].len() as u64 + 2;
    if size > MAX_INDEX_BYTES as u64 || size < shortest {
        return Err(InvalidSessionIndexError.into());
    }
    let bytes = source
        .read_all(MAX_INDEX_BYTES)
        .await
        .map_err(|_| InvalidSessionIndexError)?;
    if !has_supported_migration_prefix(&bytes) || !bytes.ends_with(b"]}") {
        return Err(InvalidSessionIndexError.into());
    }
    sessions
        .replace(&crate::own_names::fixed_leaf(MIGRATION_SNAPSHOT_FILE), &bytes)
        .await?;
    Ok(())
}

/// The page a migration walks when the index itself is all there is to walk.
///
/// A snapshot exists so that a migration over many pages walks a listing that
/// holds still. An index that names at most one session is walked in one
/// pass, so copying it first would cost a lock and a durable write for
/// nothing: on a fresh profile the one session is the one asking, and nothing
/// is migrated. That page is read from the index, and its cursor names the
/// index, so a pass that already reached its end finds nothing more until the
/// index changes.
///
/// `None` means this shortcut does not apply: a snapshot is already there to
/// walk, there is no index, the index is being rewritten, the host cannot say
/// which entry the index is, or the index names more than one session or is
/// not one a migration reads whole. The caller then takes the snapshot as
/// before.
///
/// # Errors
///
/// Whatever the directory refuses with while the two files are looked at.
pub async fn read_lone_session_migration_page(
    sessions: &PrivateStore,
    continuation: MigrationCursor,
) -> Result<Option<MigrationCandidatePage>, IndexError> {
    if open_verified(sessions, &crate::own_names::fixed_leaf(MIGRATION_SNAPSHOT_FILE))
        .await?
        .is_some()
    {
        return Ok(None);
    }
    // A half-written listing is not one to walk, and the cursor this hands out
    // would keep later passes on it.
    if marker_present(sessions).await? {
        return Ok(None);
    }
    let Some(file) = open_verified(sessions, &crate::own_names::fixed_leaf(INDEX_FILE)).await? else {
        return Ok(None);
    };
    let stat = file.stat().await?;
    // The cursor is what tells this index from the next one, so a host that
    // cannot name its entries cannot use it.
    if stat.inode == 0 || stat.size > MIGRATION_READ_BYTES as u64 {
        return Ok(None);
    }
    let bytes = file.read_range(0, MIGRATION_READ_BYTES).await?;
    if bytes.len() as u64 != stat.size || !has_supported_migration_prefix(&bytes) || !bytes.ends_with(b"]}") {
        return Ok(None);
    }
    let mut ids = Vec::new();
    collect_migration_ids(&bytes, &mut ids);
    if ids.len() > 1 {
        return Ok(None);
    }
    let cursor = MigrationCursor {
        inode: stat.inode,
        size: stat.size,
        modified_ns: stat.modified_ns,
        offset: stat.size,
    };
    if continuation == cursor {
        ids.clear();
    }
    Ok(Some(MigrationCandidatePage {
        cursor,
        ids,
        has_more: false,
    }))
}

/// Reads the next handful of sessions a relationship migration should look at.
///
/// The snapshot is walked in windows rather than parsed, because a migration
/// wants the identifiers and nothing else, and because the whole of a 16 MiB
/// listing does not have to be in memory to find them. A window that ends
/// inside a row loses nothing: the next one starts far enough back to see the
/// whole of it again.
///
/// # Errors
///
/// [`IndexError::Missing`] when no snapshot has been taken, and
/// [`IndexError::Invalid`] when the snapshot is larger than an index may be, is
/// empty where it should not be, or does not begin the way an index begins.
pub async fn read_migration_candidate_page(
    sessions: &PrivateStore,
    continuation: MigrationCursor,
) -> Result<MigrationCandidatePage, IndexError> {
    let Some(file) = open_verified(sessions, &crate::own_names::fixed_leaf(MIGRATION_SNAPSHOT_FILE)).await? else {
        return Err(IndexError::Missing);
    };
    let stat = file.stat().await?;
    if stat.size > MAX_INDEX_BYTES as u64 {
        return Err(InvalidSessionIndexError.into());
    }
    let identity = MigrationCursor {
        inode: stat.inode,
        size: stat.size,
        modified_ns: stat.modified_ns,
        offset: 0,
    };
    let resumable = continuation.inode == identity.inode
        && continuation.size == identity.size
        && continuation.modified_ns == identity.modified_ns
        && continuation.offset <= identity.size;
    let start = if resumable { continuation.offset } else { 0 };
    let mut page = MigrationCandidatePage {
        cursor: identity,
        ..MigrationCandidatePage::default()
    };
    if start == identity.size {
        page.cursor.offset = start;
        return Ok(page);
    }

    let bytes = file.read_range(start, MIGRATION_READ_BYTES).await?;
    if bytes.is_empty() {
        return Err(InvalidSessionIndexError.into());
    }
    if start == 0 && !has_supported_migration_prefix(&bytes) {
        return Err(InvalidSessionIndexError.into());
    }

    let consumed = collect_migration_ids(&bytes, &mut page.ids);
    let read_end = start + bytes.len() as u64;
    page.cursor.offset = if page.ids.len() == RELATIONSHIP_MIGRATION_CANDIDATE_LIMIT {
        start + consumed as u64
    } else if read_end >= identity.size {
        identity.size
    } else if read_end > MIGRATION_OVERLAP_BYTES {
        read_end - MIGRATION_OVERLAP_BYTES
    } else {
        read_end
    };
    // A window that yielded nothing usable would otherwise be read again for
    // ever, so a pass that read anything at all moves past what it read.
    if page.cursor.offset <= start && read_end > start {
        page.cursor.offset = read_end;
    }
    page.has_more = page.cursor.offset < identity.size;
    Ok(page)
}

/// Finds the sessions named in one window, and says how much of it was used.
///
/// What is returned is how far the caller may resume from: the byte after the
/// last identifier taken, which is not the same as how far was read.
fn collect_migration_ids(bytes: &[u8], ids: &mut Vec<SessionId>) -> usize {
    const ID_PREFIX: &[u8] = br#""id":""#;

    let mut scan = 0;
    let mut consumed = 0;
    while ids.len() < RELATIONSHIP_MIGRATION_CANDIDATE_LIMIT {
        let Some(relative) = find(&bytes[scan..], ID_PREFIX) else {
            break;
        };
        let id_start = scan + relative + ID_PREFIX.len();
        let Some(quote) = bytes[id_start..].iter().position(|byte| *byte == b'"') else {
            break;
        };
        let id_end = id_start + quote;
        match str::from_utf8(&bytes[id_start..id_end])
            .ok()
            .and_then(|text| SessionId::new(text).ok())
        {
            Some(id) => {
                ids.push(id);
                consumed = id_end + 1;
                scan = consumed;
            }
            // Something that is not an identifier under a key spelled `id` is
            // somebody else's field, or a title quoting one; either way the
            // window keeps going rather than stopping there.
            None => scan = id_end + 1,
        }
    }
    consumed
}

/// Where one byte sequence first appears inside another.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// Whether a listing begins the way an index a migration walks begins.
fn has_supported_migration_prefix(bytes: &[u8]) -> bool {
    MIGRATION_PREFIXES.iter().any(|prefix| bytes.starts_with(prefix))
}

#[cfg(test)]
#[path = "summary_index_tests.rs"]
mod tests;
