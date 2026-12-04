//! The file that remembers what a person typed at the prompt.
//!
//! Every record is written the one canonical way, and every reader is prepared
//! for records that were not. The file is shared by every workspace on the
//! machine and appended to by however many runtime processes are running, so a torn
//! write, a record from a future runtime, or a line somebody pasted in by hand are
//! all ordinary. None of them is an error: a line that cannot be read is
//! skipped, because one unreadable prompt is not a reason to lose the rest.

pub use crate::constants::COMPACTION_BYTE_LIMIT;
pub use crate::constants::COMPACTION_RECORD_LIMIT;
pub use crate::constants::COMPACTION_THRESHOLD_BYTES;
pub use crate::constants::DEFAULT_SCAN_BLOCK_BYTES;
pub use crate::constants::HISTORY_LOCK_FILE;
pub use crate::constants::PROMPT_HISTORY_LOCK_DEADLINE as LOCK_DEADLINE;
pub use crate::constants::PROMPT_HISTORY_MAX_RECORD_BYTES as MAX_RECORD_BYTES;
use crate::constants::PROMPT_HISTORY_SCHEMA_VERSION as SCHEMA_VERSION;
use crate::constants::RECORD_KEYS;
use crate::constants::REPAIR_WINDOW_BYTES;
use std::collections::VecDeque;

use serde_json::{Map, Value};
use trogonai_harness_host::{
    CancelToken, Clock, DurableError, FileKind, HostFailureError, LeafName, LockError, Mode, PrivateFileHandle,
    PrivateStore, Timer,
};
use trogonai_harness_types::Profile;
use trogonai_harness_types::time::UnixMillis;

use crate::durable::{DurableBytes, exact_object, validate_workspace_root};
use crate::stored_session::SessionFormatError;

/// What became of a prompt somebody asked to remember.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppendOutcome {
    /// It was written.
    Appended,
    /// It was the same prompt as the one already at the end, so it was not
    /// written twice.
    Duplicate,
    /// It was too large to store, and nothing was written.
    RecordTooLarge,
    /// It was written, and the rewrite that should have followed found the file
    /// had moved on. The prompt is safe; the file is still oversized.
    CompactionStale,
    /// It was written, and the rewrite that followed cannot say whether it
    /// landed.
    CompactionIndeterminate,
}

/// One remembered prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptHistoryRecord {
    /// When it was typed.
    pub timestamp: UnixMillis,
    /// The workspace it was typed in.
    pub workspace_root: String,
    /// What was typed.
    pub text: DurableBytes,
}

impl PromptHistoryRecord {
    /// The one line this record is stored as, newline included.
    #[must_use]
    pub fn to_line(&self) -> String {
        let mut object = Map::new();
        object.insert(RECORD_KEYS[0].to_owned(), Value::Number(SCHEMA_VERSION.into()));
        object.insert(
            RECORD_KEYS[1].to_owned(),
            Value::Number(self.timestamp.as_millis().into()),
        );
        object.insert(RECORD_KEYS[2].to_owned(), Value::String(self.workspace_root.clone()));
        object.insert(RECORD_KEYS[3].to_owned(), self.text.to_json());
        let mut line = Value::Object(object).to_string();
        line.push('\n');
        line
    }

    /// Reads a stored line back, without its newline.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] for a line that is not a
    /// record this runtime stores: bad JSON, a different set of keys, a schema
    /// version it does not read, or a workspace root that names no fixed place.
    pub fn from_line(line: &str) -> Result<Self, SessionFormatError> {
        #[cfg(test)]
        tests::FULL_PARSES.with(|count| count.set(count.get() + 1));
        let value: Value = serde_json::from_str(line).map_err(|_| SessionFormatError::Malformed)?;
        let object = exact_object(&value, &RECORD_KEYS)?;
        let schema = object[RECORD_KEYS[0]].as_i64().ok_or(SessionFormatError::Malformed)?;
        if schema != SCHEMA_VERSION {
            return Err(SessionFormatError::Malformed);
        }
        let timestamp = object[RECORD_KEYS[1]].as_i64().ok_or(SessionFormatError::Malformed)?;
        let workspace_root = object[RECORD_KEYS[2]].as_str().ok_or(SessionFormatError::Malformed)?;
        validate_workspace_root(workspace_root)?;
        Ok(Self {
            timestamp: UnixMillis::new(timestamp),
            workspace_root: workspace_root.to_owned(),
            text: DurableBytes::from_json(&object[RECORD_KEYS[3]])?,
        })
    }
}

/// The prompts typed in `workspace_root`, oldest first, at most `limit` of the
/// newest.
///
/// Anything the file holds that is not a record for this workspace is passed
/// over: a record from another project, a line half-written by a process that
/// died mid-append, or a record larger than one is allowed to be.
#[must_use]
pub fn recent_for_workspace(contents: &[u8], workspace_root: &str, limit: usize) -> Vec<DurableBytes> {
    if limit == 0 {
        return Vec::new();
    }
    let mut recent: Vec<DurableBytes> = complete_lines(contents)
        .rev()
        .filter_map(|line| record_for(line, workspace_root))
        .take(limit)
        .collect();
    recent.reverse();
    recent
}

/// The file rewritten down to its budget, keeping the newest records.
///
/// Every kept record is re-serialized rather than copied, so a rewrite is also
/// the point at which records written by an older runtime take their canonical
/// shape.
#[must_use]
pub fn compacted(contents: &[u8]) -> String {
    let mut retained: VecDeque<String> = VecDeque::new();
    let mut retained_bytes = 0;
    for line in complete_lines(contents) {
        let Some(canonical) = canonical_line(line) else {
            continue;
        };
        retained_bytes += canonical.len();
        retained.push_back(canonical);
        while retained.len() > COMPACTION_RECORD_LIMIT || retained_bytes > COMPACTION_BYTE_LIMIT {
            let oldest = retained.pop_front().expect("a budget over an empty file");
            retained_bytes -= oldest.len();
        }
    }
    retained.into_iter().collect()
}

/// The file with every record for `workspace_root` gone, and the rest kept.
///
/// This is what clearing one project's history leaves behind: the other
/// projects on the machine share the file and are not clearing anything.
#[must_use]
pub fn without_workspace(contents: &[u8], workspace_root: &str) -> String {
    complete_lines(contents)
        .filter(|line| record_for(line, workspace_root).is_none())
        .filter_map(canonical_line)
        .collect()
}

/// Whether a prompt would be stored as the same record already at the end.
///
/// A person who runs the same command twice in a row meant to run it twice, not
/// to remember it twice.
#[must_use]
pub fn is_duplicate_of_latest(contents: &[u8], workspace_root: &str, text: &DurableBytes) -> bool {
    recent_for_workspace(contents, workspace_root, 1)
        .first()
        .is_some_and(|latest| latest == text)
}

/// The lines the file has finished writing, without their newlines.
///
/// A file that does not end in a newline is a file some process is still
/// appending to, or died appending to. Whatever comes after the last newline is
/// not a record yet, so it is not read as one.
fn complete_lines(contents: &[u8]) -> impl DoubleEndedIterator<Item = &[u8]> {
    let complete = match contents.iter().rposition(|byte| *byte == b'\n') {
        Some(last) => &contents[..last],
        None => &[],
    };
    complete
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty() && line.len() < MAX_RECORD_BYTES)
}

/// The prompt this line holds, when it holds one typed in `workspace_root`.
fn record_for(line: &[u8], workspace_root: &str) -> Option<DurableBytes> {
    if !may_belong_to_workspace(line, workspace_root) {
        return None;
    }
    let record = PromptHistoryRecord::from_line(std::str::from_utf8(line).ok()?).ok()?;
    (record.workspace_root == workspace_root).then_some(record.text)
}

/// False only when `line` cannot be a record for `workspace_root`: every
/// `"workspace_root":"` in it opens a value with no escape that differs from
/// the root. That key cannot occur inside a string, where each quote is
/// escaped. Anything else, such as an escaped value or a key written with
/// spaces, is left to the full parse.
fn may_belong_to_workspace(line: &[u8], workspace_root: &str) -> bool {
    const KEY: &[u8] = b"\"workspace_root\":\"";
    let mut found = false;
    let mut from = 0;
    while let Some(offset) = line[from..].iter().position(|byte| *byte == b'"') {
        let quote = from + offset;
        from = quote + 1;
        if !line[quote..].starts_with(KEY) {
            continue;
        }
        found = true;
        let start = quote + KEY.len();
        let Some(length) = line[start..].iter().position(|byte| matches!(*byte, b'"' | b'\\')) else {
            return true;
        };
        let end = start + length;
        if line[end] == b'\\' || &line[start..end] == workspace_root.as_bytes() {
            return true;
        }
        from = end + 1;
    }
    !found
}

/// This line written the way this runtime writes it, when it is a record at all and
/// still fits once rewritten.
fn canonical_line(line: &[u8]) -> Option<String> {
    let record = PromptHistoryRecord::from_line(std::str::from_utf8(line).ok()?).ok()?;
    let canonical = record.to_line();
    (canonical.len() <= MAX_RECORD_BYTES).then_some(canonical)
}

/// Why a remembered prompt could not be read or written.
///
/// Only one of those names changes what a caller does: a host whose filesystem cannot lock is a
/// host the runtime stops trying to write to, rather than one it warns about once per prompt. The rest
/// are the same conclusion said several ways, so they are one variant here.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PromptHistoryError {
    /// Another process holds the file, and this one gave up waiting.
    #[error("the prompt history file is in use")]
    Busy,
    /// The filesystem cannot lock, so no write can be made safely and none
    /// will be attempted again.
    #[error("this filesystem cannot lock the prompt history file")]
    LockUnsupported,
    /// The history cannot be reached at all: no home, a path that is not the
    /// kind of thing it claims to be, or a layout that could not be made.
    #[error("the prompt history is unavailable")]
    Unavailable,
    /// The write was attempted and cannot be relied on.
    #[error("the prompt history could not be written")]
    WriteFailed,
    /// The workspace named is not one a record may be stored against.
    #[error("that workspace root cannot be stored")]
    InvalidWorkspaceRoot,
}

impl From<SessionFormatError> for PromptHistoryError {
    fn from(_: SessionFormatError) -> Self {
        Self::InvalidWorkspaceRoot
    }
}

/// Whoever keeps the prompts a person typed.
///
/// One of those is enough: the built-in store is a provider, so a host that has its own puts it
/// here and a host that does not gets the built-in one, and no caller asks which it got.
#[async_trait::async_trait]
pub trait PromptHistoryProvider: Send + Sync {
    /// The prompts typed in this workspace, oldest first, at most `limit` of
    /// the newest.
    ///
    /// # Errors
    ///
    /// Returns [`PromptHistoryError`] when the history cannot be read. A
    /// history that is simply not there yet is no prompts, not a failure.
    async fn recent(&self, workspace_root: &str, limit: usize) -> Result<Vec<DurableBytes>, PromptHistoryError>;

    /// Remembers one prompt.
    ///
    /// # Errors
    ///
    /// Returns [`PromptHistoryError`] when the prompt could not be written.
    /// A prompt that was not written because it was the previous one, or
    /// because it was too large, is an [`AppendOutcome`] rather than an error:
    /// nothing went wrong, and nothing needs saying about it.
    async fn append(
        &self,
        at: UnixMillis,
        workspace_root: &str,
        text: &DurableBytes,
    ) -> Result<AppendOutcome, PromptHistoryError>;

    /// Forgets every prompt typed in this workspace, leaving the others.
    ///
    /// # Errors
    ///
    /// Returns [`PromptHistoryError`] when the history could not be rewritten.
    async fn clear_workspace(&self, workspace_root: &str) -> Result<(), PromptHistoryError>;

    /// What to call the history when telling somebody where it lives.
    fn display_name(&self) -> Option<&str> {
        None
    }
}

/// Which of the three ways the history file gets opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistoryOpen {
    /// Read what is there, and nothing if nothing is.
    Read,
    /// Write to what is there, and nothing if nothing is.
    Write,
    /// Write to it, bringing it into being if it is not there yet.
    WriteCreating,
}

/// Why a rewrite of the whole history did not take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommitFailure {
    /// Nothing was written, and what was there is still there.
    NotWritten,
    /// It may or may not have landed, and only reading it back can say.
    Indeterminate,
}

/// The remembered prompts under one home directory.
///
/// Holds the profile directory open rather than resolving the path on every call, for the same
/// reason the usage ledger does: the guarantee this rests on is that the name checked and the
/// name written to are one entry, and only a handle carries that.
///
/// Several runtime processes share one history, so every write happens under an
/// advisory lock and lands at the end of the file rather than replacing it.
pub struct PromptHistoryStore {
    home: PrivateStore,
    profile: Option<PrivateStore>,
    display_path: String,
    indeterminate: bool,
    scan_block_bytes: usize,
}

impl PromptHistoryStore {
    /// Opens the history's directory if the profile is already there.
    ///
    /// Nothing is created: a home with no profile in it stays that way until
    /// something actually writes a prompt.
    ///
    /// `display_path` is what to call the file when telling a person where
    /// their prompts live. The handle seam carries no path, so the caller that
    /// knows the home directory's name passes it in.
    ///
    /// # Errors
    ///
    /// Returns [`PromptHistoryError::Unavailable`] when something that is not
    /// The runtime's own directory holds the name.
    pub async fn open(home: &PrivateStore, display_path: impl Into<String>) -> Result<Self, PromptHistoryError> {
        Ok(Self {
            home: home.clone(),
            profile: existing_profile(home).await?,
            display_path: display_path.into(),
            indeterminate: false,
            scan_block_bytes: DEFAULT_SCAN_BLOCK_BYTES,
        })
    }

    /// What to call the history when telling a person where it lives.
    #[must_use]
    pub fn display_path(&self) -> &str {
        &self.display_path
    }

    /// Sets how much of the file is read at a time while walking it backwards.
    ///
    /// A block smaller than one byte would never advance, so one byte is the
    /// floor.
    pub fn set_scan_block_bytes(&mut self, bytes: usize) {
        self.scan_block_bytes = bytes.max(1);
    }

    /// The prompts typed in `workspace_root`, oldest first, at most `limit` of
    /// the newest.
    ///
    /// # Errors
    ///
    /// Returns [`PromptHistoryError::InvalidWorkspaceRoot`] for a root no
    /// record may be stored against, and [`PromptHistoryError::Unavailable`]
    /// when the history is there and cannot be read. A history that is simply
    /// not there yet is no prompts.
    pub async fn recent(
        &mut self,
        workspace_root: &str,
        limit: usize,
    ) -> Result<Vec<DurableBytes>, PromptHistoryError> {
        validate_workspace_root(workspace_root)?;
        self.resolve_indeterminate().await?;
        if limit == 0 {
            return Ok(Vec::new());
        }
        let Some(file) = self.open_history(HistoryOpen::Read).await? else {
            return Ok(Vec::new());
        };
        let boundary = file.stat().await?.size;
        self.load_recent_from_file(file.as_ref(), workspace_root, limit, boundary)
            .await
    }

    /// Remembers one prompt.
    ///
    /// The prompt goes on the end of the file under the lock, so two runtime
    /// processes typing at once keep both prompts. A prompt that repeats the
    /// one already at the end is not stored again, and a prompt too large to
    /// store is not stored at all; neither is a failure.
    ///
    /// # Errors
    ///
    /// Returns [`PromptHistoryError::Busy`] when another process held the
    /// history for the whole wait, [`PromptHistoryError::LockUnsupported`] on a
    /// filesystem that cannot lock at all, and
    /// [`PromptHistoryError::WriteFailed`] when the prompt was not written.
    pub async fn append(
        &mut self,
        at: UnixMillis,
        workspace_root: &str,
        text: &DurableBytes,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<AppendOutcome, PromptHistoryError> {
        validate_workspace_root(workspace_root)?;
        let line = PromptHistoryRecord {
            timestamp: at,
            workspace_root: workspace_root.to_owned(),
            text: text.clone(),
        }
        .to_line();
        if line.len() > MAX_RECORD_BYTES {
            return Ok(AppendOutcome::RecordTooLarge);
        }

        self.ensure_writable().await?;
        let profile = self
            .profile
            .clone()
            .expect("a writable history has a profile directory");
        let _lock = profile.lock(&lock_name(), LOCK_DEADLINE, clock, timer, cancel).await?;
        self.resolve_indeterminate().await?;

        let mut file = self
            .open_history(HistoryOpen::WriteCreating)
            .await?
            .ok_or(PromptHistoryError::Unavailable)?;
        repair_incomplete_tail(file.as_mut()).await?;
        let boundary = file.stat().await?.size;

        let latest = self.load_recent_at_boundary(workspace_root, 1, boundary).await?;
        if latest.first() == Some(text) {
            return Ok(AppendOutcome::Duplicate);
        }

        file.write_at(boundary, line.as_bytes())
            .await
            .map_err(|_| PromptHistoryError::WriteFailed)?;
        file.sync().await.map_err(|_| PromptHistoryError::WriteFailed)?;
        drop(file);

        let committed = boundary.saturating_add(line.len() as u64);
        if committed <= COMPACTION_THRESHOLD_BYTES {
            return Ok(AppendOutcome::Appended);
        }
        Ok(match self.compact().await {
            Ok(()) => AppendOutcome::Appended,
            Err(CommitFailure::Indeterminate) => AppendOutcome::CompactionIndeterminate,
            Err(CommitFailure::NotWritten) => AppendOutcome::CompactionStale,
        })
    }

    /// Forgets every prompt typed in `workspace_root`, leaving the others.
    ///
    /// # Errors
    ///
    /// The refusals of [`PromptHistoryStore::append`]. A history that is not
    /// there holds nothing to forget, which is not a failure.
    pub async fn clear_workspace(
        &mut self,
        workspace_root: &str,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<(), PromptHistoryError> {
        validate_workspace_root(workspace_root)?;
        if self.profile.is_none() || self.open_history(HistoryOpen::Read).await?.is_none() {
            return Ok(());
        }

        self.ensure_writable().await?;
        let profile = self
            .profile
            .clone()
            .expect("a writable history has a profile directory");
        let _lock = profile.lock(&lock_name(), LOCK_DEADLINE, clock, timer, cancel).await?;
        self.resolve_indeterminate().await?;

        let Some(file) = self.open_history(HistoryOpen::Read).await? else {
            return Ok(());
        };
        let contents = read_whole(file.as_ref()).await?;
        drop(file);
        let replacement = without_workspace(&contents, workspace_root);
        self.replace_history(replacement.as_bytes())
            .await
            .map_err(|_| PromptHistoryError::WriteFailed)
    }

    /// Brings the profile directory into being if it is not there, and makes
    /// sure it is the runtime's own either way.
    async fn ensure_writable(&mut self) -> Result<(), PromptHistoryError> {
        if self.profile.is_none() {
            self.profile = Some(self.home.child(&self.home.profile_directory()).await?);
        }
        let profile = self.profile.as_ref().expect("the profile directory was just opened");
        profile
            .handle()
            .set_permissions(Mode::PRIVATE_DIR)
            .await
            .map_err(|_| PromptHistoryError::Unavailable)?;
        let stat = profile.handle().stat().await?;
        if stat.kind != FileKind::Directory || stat.mode.bits() != Mode::PRIVATE_DIR.bits() {
            return Err(PromptHistoryError::Unavailable);
        }
        Ok(())
    }

    /// Opens the history file, one of the three ways it gets opened.
    ///
    /// Whichever way, what comes back is a lone regular file only its owner may
    /// read, or nothing at all.
    async fn open_history(&self, open: HistoryOpen) -> Result<Option<Box<dyn PrivateFileHandle>>, PromptHistoryError> {
        let Some(profile) = &self.profile else {
            return Ok(None);
        };
        let name = history_name();
        let (file, created) = match open {
            HistoryOpen::Read => match profile.handle().open_child_file(&name).await {
                Ok(Some(file)) => (file, false),
                Ok(None) | Err(HostFailureError::NotFound) => return Ok(None),
                Err(failure) => return Err(failure.into()),
            },
            HistoryOpen::Write => match profile.handle().open_existing_child_file(&name).await {
                Ok(Some(file)) => (file, false),
                Ok(None) | Err(HostFailureError::NotFound) => return Ok(None),
                Err(failure) => return Err(failure.into()),
            },
            HistoryOpen::WriteCreating => {
                let opened = profile
                    .handle()
                    .open_or_create_child_file(&name, Mode::PRIVATE_FILE)
                    .await?;
                let created = opened.was_created();
                (opened.into_handle(), created)
            }
        };

        if !file.stat().await?.is_lone_file() {
            return Err(PromptHistoryError::Unavailable);
        }
        if open != HistoryOpen::Read {
            file.set_permissions(Mode::PRIVATE_FILE)
                .await
                .map_err(|_| PromptHistoryError::Unavailable)?;
        }
        if file.stat().await?.mode.bits() != Mode::PRIVATE_FILE.bits() {
            return Err(PromptHistoryError::Unavailable);
        }
        if created {
            profile
                .handle()
                .sync()
                .await
                .map_err(|_| PromptHistoryError::Unavailable)?;
        }
        Ok(Some(file))
    }

    /// Settles whether a rewrite that could not report itself actually landed.
    ///
    /// A whole-file replacement that failed after the rename left either the
    /// old file or the new one in place, and there is no telling which from
    /// here. What can be told is whether the file ends in a newline, because
    /// both a finished replacement and the file it replaced do. Anything else
    /// is a file nobody finished writing, and this store will not add to it.
    async fn resolve_indeterminate(&mut self) -> Result<(), PromptHistoryError> {
        if !self.indeterminate {
            return Ok(());
        }
        let file = self
            .open_history(HistoryOpen::Write)
            .await?
            .ok_or(PromptHistoryError::WriteFailed)?;
        let length = file.stat().await?.size;
        if length > 0 && file.read_range(length - 1, 1).await? != b"\n" {
            return Err(PromptHistoryError::WriteFailed);
        }
        self.indeterminate = false;
        Ok(())
    }

    /// Rewrites the history down to what it is allowed to hold.
    async fn compact(&mut self) -> Result<(), CommitFailure> {
        let Some(file) = self
            .open_history(HistoryOpen::Read)
            .await
            .map_err(|_| CommitFailure::NotWritten)?
        else {
            return Ok(());
        };
        let contents = read_whole(file.as_ref()).await.map_err(|_| CommitFailure::NotWritten)?;
        drop(file);
        let replacement = compacted(&contents);
        self.replace_history(replacement.as_bytes()).await
    }

    /// Puts new contents in place of the history, whole or not at all.
    ///
    /// A failure after the rename leaves the store unable to say what is on
    /// disk, so it remembers to find out before it writes again.
    async fn replace_history(&mut self, contents: &[u8]) -> Result<(), CommitFailure> {
        let Some(profile) = self.profile.clone() else {
            return Err(CommitFailure::NotWritten);
        };
        match profile.replace(&history_name(), contents).await {
            Ok(()) => Ok(()),
            Err(DurableError::Indeterminate(_)) => {
                self.indeterminate = true;
                Err(CommitFailure::Indeterminate)
            }
            Err(_) => Err(CommitFailure::NotWritten),
        }
    }

    /// The newest prompts as of the point the file had reached.
    ///
    /// Opened afresh and read-only, because the caller holding it open for
    /// writing is about to add to it and has already decided where its own
    /// record goes.
    async fn load_recent_at_boundary(
        &self,
        workspace_root: &str,
        limit: usize,
        boundary: u64,
    ) -> Result<Vec<DurableBytes>, PromptHistoryError> {
        let Some(file) = self.open_history(HistoryOpen::Read).await? else {
            return Ok(Vec::new());
        };
        self.load_recent_from_file(file.as_ref(), workspace_root, limit, boundary)
            .await
    }

    /// Walks the file backwards, newest record first, until it has `limit`.
    ///
    /// The whole file is never held at once. Each block is read, split on its
    /// newlines from the end, and the piece before its first newline carried
    /// into the next block as the head of a record that straddles the two. A
    /// record that grows past what a record may be is abandoned rather than
    /// accumulated, so a file of one enormous line costs one block.
    ///
    /// Whatever follows the last newline is a record some process is still
    /// writing, or died writing, and is passed over.
    async fn load_recent_from_file(
        &self,
        file: &dyn PrivateFileHandle,
        workspace_root: &str,
        limit: usize,
        requested_boundary: u64,
    ) -> Result<Vec<DurableBytes>, PromptHistoryError> {
        let boundary = file.stat().await?.size.min(requested_boundary);
        if boundary == 0 || limit == 0 {
            return Ok(Vec::new());
        }

        let mut ignore_incomplete_tail = file.read_range(boundary - 1, 1).await? != b"\n";
        let mut found: Vec<DurableBytes> = Vec::new();
        let mut pending: Vec<u8> = Vec::new();
        let mut pending_oversized = false;
        let mut cursor = boundary;

        while cursor > 0 && found.len() < limit {
            let start = cursor.saturating_sub(self.scan_block_bytes as u64);
            let wanted = usize::try_from(cursor - start).unwrap_or(self.scan_block_bytes);
            let block = file.read_range(start, wanted).await?;
            if block.len() != wanted {
                return Err(PromptHistoryError::WriteFailed);
            }

            let mut segment_end = block.len();
            let mut index = block.len();
            while index > 0 && found.len() < limit {
                index -= 1;
                if block[index] != b'\n' {
                    continue;
                }
                if ignore_incomplete_tail {
                    ignore_incomplete_tail = false;
                } else if !pending_oversized {
                    let piece = &block[index + 1..segment_end];
                    if piece.len() + pending.len() < MAX_RECORD_BYTES {
                        let mut line = piece.to_vec();
                        line.extend_from_slice(&pending);
                        if let Some(text) = record_for(&line, workspace_root) {
                            found.push(text);
                        }
                    }
                }
                pending.clear();
                pending_oversized = false;
                segment_end = index;
            }

            if !ignore_incomplete_tail && segment_end > 0 {
                if pending_oversized || segment_end + pending.len() + 1 > MAX_RECORD_BYTES {
                    pending.clear();
                    pending_oversized = true;
                } else {
                    let mut head = block[..segment_end].to_vec();
                    head.extend_from_slice(&pending);
                    pending = head;
                }
            }
            cursor = start;
        }

        if cursor == 0
            && !ignore_incomplete_tail
            && !pending_oversized
            && !pending.is_empty()
            && found.len() < limit
            && let Some(text) = record_for(&pending, workspace_root)
        {
            found.push(text);
        }

        found.reverse();
        Ok(found)
    }
}

/// The profile directory, if it is already there.
async fn existing_profile(home: &PrivateStore) -> Result<Option<PrivateStore>, PromptHistoryError> {
    match home.handle().open_child_dir(&home.profile_directory()).await {
        Ok(Some(dir)) => Ok(Some(PrivateStore::new(dir))),
        Ok(None) | Err(HostFailureError::NotFound) => Ok(None),
        Err(failure) => Err(failure.into()),
    }
}

/// Takes off whatever a process left after the last finished record.
///
/// The file is the one this writer already holds open under the lock, so the
/// fragment is cut off it rather than replaced around it: a replacement would
/// hand back a handle to a file nobody else is looking at.
async fn repair_incomplete_tail(file: &mut dyn PrivateFileHandle) -> Result<(), PromptHistoryError> {
    let length = file.stat().await?.size;
    if length == 0 || file.read_range(length - 1, 1).await? == b"\n" {
        return Ok(());
    }

    let mut cursor = length;
    while cursor > 0 {
        let start = cursor.saturating_sub(REPAIR_WINDOW_BYTES as u64);
        let wanted = usize::try_from(cursor - start).unwrap_or(REPAIR_WINDOW_BYTES);
        let window = file.read_range(start, wanted).await?;
        if window.len() != wanted {
            return Err(PromptHistoryError::WriteFailed);
        }
        if let Some(newline) = window.iter().rposition(|byte| *byte == b'\n') {
            let keep = start + newline as u64 + 1;
            file.set_length(keep).await?;
            file.sync().await?;
            return Ok(());
        }
        cursor = start;
    }
    file.set_length(0).await?;
    file.sync().await?;
    Ok(())
}

/// The whole file, all of it or none.
async fn read_whole(file: &dyn PrivateFileHandle) -> Result<Vec<u8>, PromptHistoryError> {
    let length = file.stat().await?.size;
    let wanted = usize::try_from(length).map_err(|_| PromptHistoryError::Unavailable)?;
    let bytes = file.read_range(0, wanted).await?;
    if bytes.len() != wanted {
        return Err(PromptHistoryError::Unavailable);
    }
    Ok(bytes)
}

/// The profile directory's name, which the runtime chose, and which is therefore a name.
#[cfg(test)]
fn profile_name() -> LeafName {
    LeafName::new(Profile::DIR_NAME).expect("a name trogonai chose itself is a leaf name")
}

/// The history's name, which the runtime chose, and which is therefore a name.
fn history_name() -> LeafName {
    LeafName::new(Profile::PROMPT_HISTORY_FILE).expect("a name trogonai chose itself is a leaf name")
}

/// The lock's name, which the runtime chose, and which is therefore a name.
fn lock_name() -> LeafName {
    LeafName::new(HISTORY_LOCK_FILE).expect("a name trogonai chose itself is a leaf name")
}

impl From<LockError> for PromptHistoryError {
    /// A caller that asked to stop waiting and a wait that ran out have the
    /// same answer for the prompt in hand: somebody else has the file.
    fn from(error: LockError) -> Self {
        match error {
            LockError::Busy | LockError::Cancelled => Self::Busy,
            LockError::Unsupported => Self::LockUnsupported,
            LockError::Unavailable(durable) => durable.into(),
        }
    }
}

impl From<DurableError> for PromptHistoryError {
    fn from(error: DurableError) -> Self {
        match error {
            DurableError::PathUnsafe | DurableError::PermissionsUnsupported => Self::Unavailable,
            DurableError::AccessDenied | DurableError::NotWritten(_) | DurableError::Indeterminate(_) => {
                Self::WriteFailed
            }
            DurableError::Host(failure) => failure.into(),
        }
    }
}

impl From<HostFailureError> for PromptHistoryError {
    fn from(failure: HostFailureError) -> Self {
        match failure {
            HostFailureError::LocksUnsupported => Self::LockUnsupported,
            _ => Self::Unavailable,
        }
    }
}

#[cfg(test)]
#[path = "prompt_history_tests.rs"]
mod tests;
