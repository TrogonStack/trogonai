//! Archive and deletion of a finished run's journal.
//!
//! The settled root promise never leaves its origin. It is the tombstone: a
//! repeated start with the same ID still finds the recorded result, and the
//! archive reference it carries refuses new work under the finished run. The
//! children, their tasks, and their cancellation and compensation records move
//! to an immutable object that later reads are answered from.
//!
//! The reference is stored as a tag because an engine released before archives
//! keeps tags it does not know when it rewrites an origin, but drops unknown
//! fields. `StoredPromise::to_promise` removes it from every reply, because
//! SDKs with payload protection reject tags they do not recognize.
//!
//! Ordering is what makes an interruption safe. The object is written before
//! the origin commit that removes the live records, and deleted only after the
//! commit that marks it deleted. Repeating an interrupted request finishes it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cancellation::{journal_child_form, marker_id_belongs_to};
use crate::constants::{TAG_ARCHIVE, TAG_BRANCH, TAG_PARENT};
use crate::journal::{MARKER_INFLIGHT, TAG_MARKER, TAG_VERSION};
use crate::protocol::{EffectCertainty, RawRequest, RequestHead};
use crate::state_blob::BlobKv;
use crate::store::{
    CancellationRecord, CompensationRecord, OriginState, PayloadLimit, StoreError, StoredPromise,
    StoredTask,
};

pub const ARCHIVE_CREATE_KIND: &str = "archive.create";
pub const ARCHIVE_GET_KIND: &str = "archive.get";
pub const ARCHIVE_DELETE_KIND: &str = "archive.delete";

pub const RUN_ARCHIVED_CODE: &str = "run_archived";
pub const RUN_NOT_ARCHIVABLE_CODE: &str = "run_not_archivable";
pub const RUN_NOT_ARCHIVED_CODE: &str = "run_not_archived";
pub const ARCHIVE_DELETED_CODE: &str = "run_archive_deleted";
pub const ARCHIVE_UNAVAILABLE_CODE: &str = "run_archive_unavailable";

const FORMAT_VERSION: u32 = 1;
const OBJECT_KEY_PREFIX: &str = "blob.archive.";
const MAX_REPORTED_BLOCKERS: usize = 100;

/// Default grace period for a deleted archive reference. The settled root is
/// kept as a retry tombstone, while the internal archive marker is removed
/// after this window so old roots do not retain an ever-growing reference.
pub const DEFAULT_TOMBSTONE_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1_000;

// ---- Reference ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveState {
    Stored,
    Deleted,
}

/// Where a run's journal went. Persisted on the settled root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveRef {
    pub version: u32,
    pub state: ArchiveState,
    pub digest: String,
    pub bytes: usize,
    pub chunk_bytes: usize,
    pub promises: usize,
    pub tasks: usize,
    pub archived_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<i64>,
    /// Numbered children of the root per ID layout. Journal numbering has no
    /// gaps, so the counts still tell a deleted child from an ID never used.
    #[serde(default)]
    pub slash_children: u32,
    #[serde(default)]
    pub dot_children: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("run archive reference is not readable by this engine")]
pub struct InvalidArchiveRef;

impl ArchiveRef {
    fn parse(raw: &str) -> Result<Self, InvalidArchiveRef> {
        let reference: Self = serde_json::from_str(raw).map_err(|_| InvalidArchiveRef)?;
        let digest_is_hex = reference.digest.len() == 64
            && reference
                .digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if reference.version != FORMAT_VERSION
            || !digest_is_hex
            || reference.bytes == 0
            || reference.chunk_bytes == 0
        {
            return Err(InvalidArchiveRef);
        }
        Ok(reference)
    }

    fn encode(&self) -> String {
        serde_json::to_string(self).expect("archive reference is serializable")
    }

    /// Whether `id` is, or is under, a numbered child this archive recorded.
    fn recorded(&self, root: &str, id: &str) -> bool {
        let Some(rest) = id.strip_prefix(root) else {
            return false;
        };
        let (rest, count) = match (rest.strip_prefix('/'), rest.strip_prefix('.')) {
            (Some(rest), _) => (rest, self.slash_children),
            (_, Some(rest)) => (rest, self.dot_children),
            _ => return false,
        };
        let first = rest.split(['/', '.']).next().unwrap_or_default();
        journal_index(first).is_some_and(|index| index < count)
    }

    fn object_keys(&self) -> impl Iterator<Item = String> + '_ {
        (0..self.bytes.div_ceil(self.chunk_bytes)).map(|index| {
            format!(
                "{OBJECT_KEY_PREFIX}{}.{}.{index}",
                self.digest, self.chunk_bytes
            )
        })
    }
}

/// The sequence number of a journal segment: `3`, or `d3` when detached.
fn journal_index(segment: &str) -> Option<u32> {
    let digits = segment.strip_prefix('d').unwrap_or(segment);
    let index = digits.parse::<u32>().ok()?;
    (index.to_string() == digits).then_some(index)
}

fn numbered_children(root: &str, separator: char, ids: &BTreeSet<String>) -> u32 {
    ids.iter()
        .filter_map(|id| id.strip_prefix(root)?.strip_prefix(separator))
        .filter_map(journal_index)
        .map(|index| index.saturating_add(1))
        .max()
        .unwrap_or(0)
}

/// The archive reference a root carries, if its journal was archived.
pub fn reference(promise: &StoredPromise) -> Option<Result<ArchiveRef, InvalidArchiveRef>> {
    promise
        .tags
        .get(TAG_ARCHIVE)
        .map(|raw| ArchiveRef::parse(raw))
}

/// Expires deleted archive markers without removing the settled root promise.
///
/// This is deliberately bounded and local to one origin. Callers invoke it
/// inside the normal CAS pipeline, so a live request yields to the same
/// conflict and retry rules as any other state maintenance. The root's result
/// remains available for idempotent retries after the marker is removed.
pub fn expire_deleted_tombstones(state: &mut OriginState, now: i64, retention_ms: i64) -> usize {
    if retention_ms < 0 {
        return 0;
    }
    let cutoff = now.saturating_sub(retention_ms);
    let mut expired = 0;
    for promise in state.promises.values_mut() {
        let Some(raw) = promise.tags.get(TAG_ARCHIVE).cloned() else {
            continue;
        };
        let Ok(reference) = ArchiveRef::parse(&raw) else {
            continue;
        };
        if reference.state != ArchiveState::Deleted
            || reference
                .deleted_at
                .is_none_or(|deleted_at| deleted_at > cutoff)
        {
            continue;
        }
        promise.tags.remove(TAG_ARCHIVE);
        expired += 1;
    }
    expired
}

// ---- Archived records ----

/// The immutable content of one archive.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunArchive {
    version: u32,
    origin: String,
    run_id: String,
    root: StoredPromise,
    promises: BTreeMap<String, StoredPromise>,
    #[serde(default)]
    tasks: BTreeMap<String, StoredTask>,
    #[serde(default)]
    cancellations: BTreeMap<String, CancellationRecord>,
    #[serde(default)]
    compensations: BTreeMap<String, CompensationRecord>,
}

impl RunArchive {
    /// Equal records always encode to equal bytes, so repeating an interrupted
    /// archive reuses the object the first attempt wrote.
    fn encode(&self) -> Result<Vec<u8>, serde_json::Error> {
        let mut value = serde_json::to_value(self)?;
        value.sort_all_objects();
        serde_json::to_vec(&value)
    }

    fn decode(bytes: &[u8], origin: &str, run_id: &str) -> Result<Self, StoreError> {
        let archive: Self = serde_json::from_slice(bytes)?;
        if archive.version != FORMAT_VERSION || archive.origin != origin || archive.run_id != run_id
        {
            return Err(StoreError::Kv(
                "run archive does not belong to this run".to_owned(),
            ));
        }
        Ok(archive)
    }

    /// Puts the archived records back beside the live ones, for offline
    /// readers that need the whole run in one state.
    pub fn restore_into(self, state: &mut OriginState) {
        state.promises.insert(self.run_id, self.root);
        state.promises.extend(self.promises);
        state.tasks.extend(self.tasks);
        state.cancellations.extend(self.cancellations);
        state.compensations.extend(self.compensations);
    }

    /// A state holding only this run, as it was before it was archived. The
    /// root's task and records stay live, so they come from `live`.
    fn view(&self, live: &OriginState) -> OriginState {
        let mut view = OriginState::new(&live.origin);
        view.revision = live.revision;
        view.retry_ttl = live.retry_ttl;
        view.archives.is_view = true;
        self.clone().restore_into(&mut view);
        let id = &self.run_id;
        if let Some(task) = live.tasks.get(id) {
            view.tasks.insert(id.clone(), task.clone());
        }
        if let Some(record) = live.cancellations.get(id) {
            view.cancellations.insert(id.clone(), record.clone());
        }
        if let Some(record) = live.compensations.get(id) {
            view.compensations.insert(id.clone(), record.clone());
        }
        view
    }
}

// ---- Runtime context ----

/// Object storage work a dispatch asks its caller to do.
#[derive(Debug, Clone)]
pub enum ArchiveEffect {
    /// Must succeed before the origin is saved.
    Store(ArchiveRef, Arc<Vec<u8>>),
    /// Must run only after the origin is saved.
    Delete(ArchiveRef),
}

/// Archive context injected around one dispatch. Never persisted.
#[derive(Debug, Clone, Default)]
pub struct ArchiveContext {
    /// Largest object the caller can store. `None` means the caller cannot
    /// store archives, so archiving is refused instead of losing records.
    pub chunk_bytes: Option<usize>,
    pub effect: Option<ArchiveEffect>,
    loaded: HashMap<String, Arc<RunArchive>>,
    is_view: bool,
}

impl ArchiveContext {
    pub fn new(chunk_bytes: Option<usize>) -> Self {
        Self {
            chunk_bytes,
            ..Self::default()
        }
    }

    pub fn insert(
        &mut self,
        origin: &str,
        run_id: String,
        encoded: &[u8],
    ) -> Result<(), StoreError> {
        let archive = RunArchive::decode(encoded, origin, &run_id)?;
        self.loaded.insert(run_id, Arc::new(archive));
        Ok(())
    }

    fn containing(&self, id: &str) -> Option<&Arc<RunArchive>> {
        self.loaded
            .values()
            .find(|archive| archive.promises.contains_key(id))
    }

    /// An archived promise the caller loaded for this request.
    pub fn promise(&self, id: &str) -> Option<&StoredPromise> {
        self.containing(id)?.promises.get(id)
    }

    pub fn is_view(&self) -> bool {
        self.is_view
    }
}

// ---- Which archives a request needs ----

fn is_under(owner: &str, id: &str) -> bool {
    id.strip_prefix(owner)
        .is_some_and(|rest| rest.starts_with('/') || rest.starts_with('.'))
}

/// A separately named run under another run's prefix owns its own journal.
fn nearest_owner<'a>(state: &'a OriginState, id: &str) -> Option<&'a StoredPromise> {
    id.rmatch_indices(['/', '.'])
        .find_map(|(at, _)| state.promises.get(&id[..at]))
}

fn archived_roots(state: &OriginState) -> impl Iterator<Item = &StoredPromise> {
    state
        .promises
        .values()
        .filter(|promise| promise.tags.contains_key(TAG_ARCHIVE))
}

#[derive(Default, Deserialize)]
struct SubjectData {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    awaited: Option<String>,
    #[serde(default, rename = "archivedRun")]
    archived_run: Option<String>,
    #[serde(default)]
    action: Option<NestedSubject>,
    #[serde(default)]
    actions: Vec<NestedSubject>,
}

#[derive(Deserialize)]
struct NestedSubject {
    data: NestedSubjectData,
}

#[derive(Default, Deserialize)]
struct NestedSubjectData {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    awaited: Option<String>,
}

/// The records a request names.
#[derive(Default)]
struct Subjects {
    /// The record the whole request is about.
    primary: Option<String>,
    /// Records a live run's request refers to.
    references: Vec<String>,
    /// A run whose own archive is wanted, not one of its children.
    run: Option<String>,
}

fn subjects(req: &RawRequest) -> Subjects {
    // A body this cannot read is rejected by the kind's own decoder.
    let parse = || serde_json::from_str::<SubjectData>(req.data.get()).unwrap_or_default();
    match req.kind.as_str() {
        "promise.search" => Subjects {
            run: parse().archived_run,
            ..Subjects::default()
        },
        "run.inspect" => {
            let id = parse().id;
            Subjects {
                primary: id.clone(),
                run: id,
                ..Subjects::default()
            }
        }
        "task.create" => Subjects {
            primary: parse().action.and_then(|action| action.data.id),
            ..Subjects::default()
        },
        "promise.register_callback" => Subjects {
            references: parse().awaited.into_iter().collect(),
            ..Subjects::default()
        },
        "task.suspend" | "task.fence" => {
            let data = parse();
            Subjects {
                primary: data.id,
                references: data
                    .action
                    .into_iter()
                    .chain(data.actions)
                    .filter_map(|nested| nested.data.awaited.or(nested.data.id))
                    .collect(),
                run: None,
            }
        }
        "promise.register_listener" => Subjects {
            primary: parse().awaited,
            ..Subjects::default()
        },
        "promise.get" | "promise.create" | "promise.settle" | ARCHIVE_GET_KIND => Subjects {
            primary: parse().id,
            ..Subjects::default()
        },
        // Nested actions of these kinds have shapes `SubjectData` cannot read.
        kind if kind.starts_with("task.")
            || kind.starts_with("cancel.")
            || kind.starts_with("compensation.") =>
        {
            #[derive(Deserialize)]
            struct IdOnly {
                id: Option<String>,
            }
            Subjects {
                primary: serde_json::from_str::<IdOnly>(req.data.get())
                    .ok()
                    .and_then(|data| data.id),
                ..Subjects::default()
            }
        }
        _ => Subjects::default(),
    }
}

/// The run whose archive a `promise.search` asks for.
pub(crate) fn archived_run(req: &RawRequest) -> Option<String> {
    subjects(req).run
}

pub(crate) struct ArchiveLookup {
    pub run_id: String,
    pub reference: ArchiveRef,
    pub required: bool,
}

/// A parent tag or marker can place a record in a shorter ancestor's archive
/// even when another run owns the nearest prefix. Only the archived promise
/// map can confirm membership. A missing ancestor must not block the live run.
fn candidates(state: &OriginState, id: &str) -> Result<Vec<ArchiveLookup>, InvalidArchiveRef> {
    let exact = state.promises.get(id);
    let first = exact.or_else(|| nearest_owner(state, id));
    let mut candidates = Vec::new();
    for (depth, root) in std::iter::successors(first, |root| {
        if exact.is_some() {
            None
        } else {
            nearest_owner(state, &root.id)
        }
    })
    .enumerate()
    {
        let required = depth == 0;
        let Some(reference) = reference(root) else {
            continue;
        };
        let reference = match reference {
            Err(_) if !required => continue,
            result => result?,
        };
        if required || reference.state == ArchiveState::Stored {
            candidates.push(ArchiveLookup {
                run_id: root.id.clone(),
                reference,
                required,
            });
        }
    }
    Ok(candidates)
}

pub(crate) fn lookups(
    state: &OriginState,
    req: &RawRequest,
) -> Result<Vec<ArchiveLookup>, InvalidArchiveRef> {
    if archived_roots(state).next().is_none() {
        return Ok(Vec::new());
    }
    let subjects = subjects(req);
    let ids = subjects
        .primary
        .iter()
        .chain(&subjects.references)
        .filter(|id| !state.promises.contains_key(*id))
        .chain(
            subjects
                .run
                .iter()
                .filter(|id| state.promises.contains_key(*id)),
        );
    let mut selected = BTreeMap::new();
    for id in ids {
        for lookup in candidates(state, id)? {
            if lookup.reference.state == ArchiveState::Stored {
                // A direct request takes precedence over a probe for another record.
                if lookup.required || !selected.contains_key(&lookup.run_id) {
                    selected.insert(lookup.run_id.clone(), lookup);
                }
            }
        }
    }
    Ok(selected.into_values().collect())
}

/// Archives that must be loaded before `req` is dispatched against `state`.
pub fn required(
    state: &OriginState,
    req: &RawRequest,
) -> Result<Vec<(String, ArchiveRef)>, InvalidArchiveRef> {
    Ok(lookups(state, req)?
        .into_iter()
        .filter(|lookup| lookup.required)
        .map(|lookup| (lookup.run_id, lookup.reference))
        .collect())
}

// ---- Fencing new work ----

/// Every run a marker's ID could belong to, longest first. A run ID or a change
/// ID may itself contain the marker word, so more than one prefix can match.
fn marker_owners<'a>(id: &'a str, tags: &HashMap<String, String>) -> Vec<&'a str> {
    let kind = if tags.get(TAG_MARKER).map(String::as_str) == Some(MARKER_INFLIGHT) {
        "inflight"
    } else if tags.contains_key(TAG_VERSION) {
        "version"
    } else {
        return Vec::new();
    };
    id.rmatch_indices(['/', '.'])
        .map(|(at, _)| &id[..at])
        .filter(|owner| !owner.is_empty() && marker_id_belongs_to(owner, id, kind))
        .collect()
}

/// The archived run that a record created as `id` would belong to. A finished
/// run's history is immutable, so nothing new may join it.
///
/// The first owner found decides, from the most explicit to the least. A live
/// run is never refused because a shorter prefix of its ID was archived.
pub fn archived_owner(
    state: &OriginState,
    id: &str,
    tags: &HashMap<String, String>,
) -> Option<String> {
    let named = |tag: &str| tags.get(tag).map(String::as_str);
    named(TAG_PARENT)
        .into_iter()
        .chain(named(TAG_BRANCH))
        .chain(marker_owners(id, tags))
        .filter(|owner| !owner.is_empty() && *owner != id)
        .find_map(|owner| match state.promises.get(owner) {
            Some(live) => Some(
                live.tags
                    .contains_key(TAG_ARCHIVE)
                    .then(|| owner.to_owned()),
            ),
            None => nearest_owner(state, owner)
                .map(|root| root.tags.contains_key(TAG_ARCHIVE).then(|| root.id.clone())),
        })
        .flatten()
}

pub fn run_archived_data(run_id: &str) -> serde_json::Value {
    serde_json::json!({
        "code": RUN_ARCHIVED_CODE,
        "message": "the run is finished and archived",
        "runId": run_id,
    })
}

pub fn run_archived_response(kind: &str, corr_id: &str, run_id: &str) -> Vec<u8> {
    crate::protocol::response(kind, corr_id, 409, run_archived_data(run_id))
}

pub fn unavailable_response(kind: &str, corr_id: &str) -> Vec<u8> {
    crate::protocol::response(
        kind,
        corr_id,
        500,
        serde_json::json!({
            "code": ARCHIVE_UNAVAILABLE_CODE,
            "message": "the run archive is missing or corrupted",
        }),
    )
}

fn deleted_response(kind: &str, corr_id: &str, run_id: &str) -> Vec<u8> {
    crate::protocol::response(
        kind,
        corr_id,
        410,
        serde_json::json!({
            "code": ARCHIVE_DELETED_CODE,
            "message": "the run's archived journal was deleted",
            "runId": run_id,
        }),
    )
}

// ---- Reads of archived records ----

/// Whether the kind can write a record that a discarded copy would lose.
fn records_new_evidence(kind: &str) -> bool {
    (kind.starts_with("cancel.") || kind.starts_with("compensation.")) && !kind.ends_with(".get")
}

pub(crate) enum Served {
    /// Dispatch the request against this state and discard it afterwards.
    From(Box<OriginState>),
    /// Like `From`, but the reply only stands when the request left the state
    /// unchanged. A change would acknowledge evidence that is not retained.
    Repeat(Box<OriginState>, String),
    Reply(Vec<u8>),
}

/// Decides whether a request about an archived record is answered from its
/// archive instead of the live state.
pub(crate) fn serve(state: &OriginState, req: &RawRequest) -> Option<Served> {
    if state.archives.is_view || archived_roots(state).next().is_none() {
        return None;
    }
    let kind = req.kind.as_str();
    let corr_id = req.head.corr_id.as_str();
    let subjects = subjects(req);

    if let Some(run) = &subjects.run {
        if let Some(archive) = state.archives.loaded.get(run) {
            return Some(Served::From(Box::new(archive.view(state))));
        }
    }

    let id = subjects.primary?;
    if state.promises.contains_key(&id) {
        return None;
    }
    if let Some(archive) = state.archives.containing(&id) {
        if kind == ARCHIVE_GET_KIND {
            return None;
        }
        if records_new_evidence(kind) {
            return Some(Served::Repeat(
                Box::new(archive.view(state)),
                archive.run_id.clone(),
            ));
        }
        return Some(Served::From(Box::new(archive.view(state))));
    }
    // A create is judged by the owner it names, so an unrelated run whose ID
    // only looks like a child can still start.
    if matches!(kind, "promise.create" | "task.create") {
        return None;
    }
    deleted_owner(state, &id).map(|run| Served::Reply(deleted_response(kind, corr_id, run)))
}

/// The run whose deleted archive recorded `id`. An unrelated run that reused a
/// child's ID owns everything under it.
fn deleted_owner<'a>(state: &'a OriginState, id: &str) -> Option<&'a str> {
    let root = nearest_owner(state, id)?;
    let archive = reference(root)?.ok()?;
    (archive.state == ArchiveState::Deleted && archive.recorded(&root.id, id))
        .then_some(root.id.as_str())
}

// ---- Planning ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockerReason {
    /// The record is a journal child. Archive the run it belongs to.
    NotARoot,
    /// The run or one of its records has not settled.
    Pending,
    /// Something settled inside the requested window.
    TooRecent,
    /// A settled record has no settlement time to compare with the window.
    SettlementTimeUnknown,
    /// The ID reads as a journal child, but the record does not name its run.
    UnattributedChild,
    /// Unfinished work still refers to the record.
    LiveReference,
    /// Cancellation left an external effect that nobody has reconciled.
    UnresolvedEffect,
    /// Compensation is open or waits for an operator.
    OpenCompensation,
    /// The run has no journal, so archiving would only add a reference.
    NoHistory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocker {
    pub reason: BlockerReason,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

impl Blocker {
    fn new(reason: BlockerReason, id: &str) -> Self {
        Self {
            reason,
            id: id.to_owned(),
            by: None,
        }
    }

    fn by(reason: BlockerReason, id: &str, by: &str) -> Self {
        Self {
            by: Some(by.to_owned()),
            ..Self::new(reason, id)
        }
    }
}

struct Members {
    ids: BTreeSet<String>,
    unattributed: Vec<String>,
}

/// Journal records of `run_id`. A record must both sit under its owner's ID and
/// name that owner, so an unrelated run called `order.42` is never swept up
/// with `order`.
fn members(state: &OriginState, run_id: &str) -> Members {
    let mut candidates: Vec<&StoredPromise> = state
        .promises
        .values()
        .filter(|promise| is_under(run_id, &promise.id))
        .collect();
    // An owner's ID is shorter than its children's, so owners come first.
    candidates.sort_by(|a, b| a.id.len().cmp(&b.id.len()).then_with(|| a.id.cmp(&b.id)));

    let mut ids: BTreeSet<String> = BTreeSet::new();
    let mut unattributed = Vec::new();
    for promise in candidates {
        let id = promise.id.as_str();
        let owns = |owner: &str| owner == run_id || ids.contains(owner);
        let tag = |name: &str| promise.tags.get(name).map(String::as_str);
        let attributed = tag(TAG_PARENT).is_some_and(|owner| owns(owner) && is_under(owner, id))
            // The Rust SDK names a detached child's run only in its branch.
            || tag(TAG_BRANCH)
                .is_some_and(|owner| owns(owner) && journal_child_form(owner, id).is_some())
            // In-flight markers written by the Rust, Python and Elixir SDKs
            // can carry no parent.
            || marker_owners(id, &promise.tags)
                .into_iter()
                .find(|owner| state.promises.contains_key(*owner))
                .is_some_and(owns);
        let reads_as_child = id
            .rfind(['/', '.'])
            .is_some_and(|at| owns(&id[..at]) && journal_child_form(&id[..at], id).is_some());
        if attributed {
            ids.insert(id.to_owned());
        } else if reads_as_child {
            unattributed.push(id.to_owned());
        }
    }
    Members { ids, unattributed }
}

/// The journal that owns this record, if it isn't a separately named run.
pub fn journal_owner<'a>(id: &str, tags: &'a HashMap<String, String>) -> Option<&'a str> {
    let tag = |name: &str| tags.get(name).map(String::as_str);
    tag(TAG_PARENT)
        .filter(|owner| is_under(owner, id))
        .or_else(|| tag(TAG_BRANCH).filter(|owner| journal_child_form(owner, id).is_some()))
}

fn blockers(
    state: &OriginState,
    root: &StoredPromise,
    members: &Members,
    older_than_ms: i64,
    now: i64,
) -> Vec<Blocker> {
    use BlockerReason::*;

    let mut found = Vec::new();
    let run_id = root.id.as_str();
    if let Some(owner) = journal_owner(run_id, &root.tags) {
        found.push(Blocker::by(NotARoot, run_id, owner));
    }
    if members.ids.is_empty() && members.unattributed.is_empty() {
        found.push(Blocker::new(NoHistory, run_id));
    }
    for id in &members.unattributed {
        found.push(Blocker::new(UnattributedChild, id));
    }

    let mut newest: Option<(i64, &str)> = None;
    for id in std::iter::once(run_id).chain(members.ids.iter().map(String::as_str)) {
        let promise = &state.promises[id];
        let task_open = state
            .tasks
            .get(id)
            .is_some_and(|task| task.state != "fulfilled");
        if promise.is_pending() || task_open {
            found.push(Blocker::new(Pending, id));
        } else {
            match promise.settled_at {
                Some(at) if newest.is_none_or(|(latest, _)| at > latest) => {
                    newest = Some((at, id));
                }
                Some(_) => {}
                None => found.push(Blocker::new(SettlementTimeUnknown, id)),
            }
        }
        if state.cancellations.get(id).is_some_and(|record| {
            record.effect.certainty == EffectCertainty::Unknown && record.reconciliation.is_none()
        }) {
            found.push(Blocker::new(UnresolvedEffect, id));
        }
        let intervention_open = state.compensations.get(id).is_some_and(|record| {
            record
                .intervention
                .as_ref()
                .is_some_and(|intervention| intervention.status == "open")
        });
        if intervention_open || crate::compensation::open_record(state, id).is_some() {
            found.push(Blocker::new(OpenCompensation, id));
        }
    }
    if let Some((at, id)) = newest {
        if now.saturating_sub(at) < older_than_ms {
            found.push(Blocker::new(TooRecent, id));
        }
    }

    for (awaited, awaiters) in &state.callbacks {
        for awaiter in awaiters {
            if members.ids.contains(awaited) || members.ids.contains(awaiter) {
                found.push(Blocker::by(LiveReference, awaited, awaiter));
            }
        }
    }
    for id in state.listeners.keys() {
        if members.ids.contains(id) {
            found.push(Blocker::new(LiveReference, id));
        }
    }
    for task in state.tasks.values() {
        if task.state == "fulfilled" || members.ids.contains(&task.id) {
            continue;
        }
        for id in &task.resumes {
            if members.ids.contains(id) {
                found.push(Blocker::by(LiveReference, id, &task.id));
            }
        }
    }
    for inbox in state.inboxes.values() {
        for waiter in &inbox.waiters {
            if members.ids.contains(&waiter.task_id) {
                found.push(Blocker::by(LiveReference, &waiter.task_id, &inbox.id));
            }
        }
    }

    found.sort_by(|a, b| (a.reason, &a.id, &a.by).cmp(&(b.reason, &b.id, &b.by)));
    found
}

fn collect(state: &OriginState, root: &StoredPromise, members: &Members) -> RunArchive {
    fn pick<T: Clone>(records: &HashMap<String, T>, ids: &BTreeSet<String>) -> BTreeMap<String, T> {
        ids.iter()
            .filter_map(|id| Some((id.clone(), records.get(id)?.clone())))
            .collect()
    }
    RunArchive {
        version: FORMAT_VERSION,
        origin: state.origin.clone(),
        run_id: root.id.clone(),
        root: root.clone(),
        promises: pick(&state.promises, &members.ids),
        tasks: pick(&state.tasks, &members.ids),
        cancellations: pick(&state.cancellations, &members.ids),
        compensations: pick(&state.compensations, &members.ids),
    }
}

fn evict(state: &mut OriginState, members: &Members) {
    for id in &members.ids {
        state.promises.remove(id);
        state.tasks.remove(id);
        state.task_acquired_at.remove(id);
        state.cancellations.remove(id);
        state.compensations.remove(id);
    }
}

// ---- Handlers ----

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct ArchiveCreateData {
    #[validate(length(min = 1))]
    pub id: String,
    /// Every record of the run must have settled at least this long ago.
    #[serde(rename = "olderThanMs")]
    #[validate(range(min = 0))]
    pub older_than_ms: i64,
    #[serde(default, rename = "dryRun")]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct ArchiveGetData {
    #[validate(length(min = 1))]
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, validator::Validate)]
pub struct ArchiveDeleteData {
    #[validate(length(min = 1))]
    pub id: String,
    /// The run must have been archived at least this long ago.
    #[serde(rename = "olderThanMs")]
    #[validate(range(min = 0))]
    pub older_than_ms: i64,
}

fn not_archivable(kind: &str, corr_id: &str, blockers: &[Blocker]) -> Vec<u8> {
    crate::protocol::response(
        kind,
        corr_id,
        409,
        serde_json::json!({
            "code": RUN_NOT_ARCHIVABLE_CODE,
            "message": "the run still has records that must be retained",
            "blockers": &blockers[..blockers.len().min(MAX_REPORTED_BLOCKERS)],
            "blockerCount": blockers.len(),
        }),
    )
}

pub(crate) fn handle_archive_create(
    state: &mut OriginState,
    head: &RequestHead,
    data: &ArchiveCreateData,
    now: i64,
) -> Vec<u8> {
    let kind = ARCHIVE_CREATE_KIND;
    let corr_id = head.corr_id.as_str();
    let Some(root) = state.promises.get(&data.id).cloned() else {
        return crate::protocol::response(kind, corr_id, 404, "not found");
    };
    match reference(&root) {
        Some(Ok(archive)) => {
            if archive.state == ArchiveState::Deleted {
                return deleted_response(kind, corr_id, &data.id);
            }
            return crate::protocol::response(
                kind,
                corr_id,
                200,
                serde_json::json!({
                    "archive": archive,
                    "alreadyArchived": true,
                    "dryRun": data.dry_run,
                }),
            );
        }
        Some(Err(_)) => return unavailable_response(kind, corr_id),
        None => {}
    }
    let Some(chunk_bytes) = state.archives.chunk_bytes.filter(|bytes| *bytes > 0) else {
        return crate::protocol::response(kind, corr_id, 501, "not implemented");
    };

    let members = members(state, &data.id);
    let blockers = blockers(state, &root, &members, data.older_than_ms, now);
    if !blockers.is_empty() {
        return not_archivable(kind, corr_id, &blockers);
    }
    let archive = collect(state, &root, &members);
    let Ok(encoded) = archive.encode() else {
        return crate::protocol::response(kind, corr_id, 500, "archive is not serializable");
    };
    let reference = ArchiveRef {
        version: FORMAT_VERSION,
        state: ArchiveState::Stored,
        digest: format!("{:x}", Sha256::digest(&encoded)),
        bytes: encoded.len(),
        chunk_bytes,
        promises: archive.promises.len(),
        tasks: archive.tasks.len(),
        archived_at: now,
        deleted_at: None,
        slash_children: numbered_children(&data.id, '/', &members.ids),
        dot_children: numbered_children(&data.id, '.', &members.ids),
    };
    if !data.dry_run {
        evict(state, &members);
        state
            .promises
            .get_mut(&data.id)
            .expect("the root was read above")
            .tags
            .insert(TAG_ARCHIVE.to_owned(), reference.encode());
        state.archives.effect = Some(ArchiveEffect::Store(reference.clone(), Arc::new(encoded)));
    }
    crate::protocol::response(
        kind,
        corr_id,
        200,
        serde_json::json!({
            "archive": reference,
            "alreadyArchived": false,
            "dryRun": data.dry_run,
        }),
    )
}

pub(crate) fn handle_archive_get(
    state: &OriginState,
    head: &RequestHead,
    data: &ArchiveGetData,
) -> Vec<u8> {
    let kind = ARCHIVE_GET_KIND;
    let corr_id = head.corr_id.as_str();
    // A child is answered with the archive that holds it.
    let run_id = match state.archives.containing(&data.id) {
        Some(archive) if !state.promises.contains_key(&data.id) => &archive.run_id,
        _ => &data.id,
    };
    let Some(root) = state.promises.get(run_id) else {
        return crate::protocol::response(kind, corr_id, 404, "not found");
    };
    match reference(root).transpose() {
        Ok(archive) => crate::protocol::response(
            kind,
            corr_id,
            200,
            serde_json::json!({ "archive": archive, "runId": run_id }),
        ),
        Err(_) => unavailable_response(kind, corr_id),
    }
}

pub(crate) fn handle_archive_delete(
    state: &mut OriginState,
    head: &RequestHead,
    data: &ArchiveDeleteData,
    now: i64,
) -> Vec<u8> {
    let kind = ARCHIVE_DELETE_KIND;
    let corr_id = head.corr_id.as_str();
    let Some(root) = state.promises.get_mut(&data.id) else {
        return crate::protocol::response(kind, corr_id, 404, "not found");
    };
    let mut archive = match reference(root) {
        Some(Ok(archive)) => archive,
        Some(Err(_)) => return unavailable_response(kind, corr_id),
        None => {
            return crate::protocol::response(
                kind,
                corr_id,
                409,
                serde_json::json!({
                    "code": RUN_NOT_ARCHIVED_CODE,
                    "message": "archive the run before deleting its journal",
                }),
            )
        }
    };
    if state.archives.chunk_bytes.is_none() {
        return crate::protocol::response(kind, corr_id, 501, "not implemented");
    }
    let already_deleted = archive.state == ArchiveState::Deleted;
    if !already_deleted {
        if now.saturating_sub(archive.archived_at) < data.older_than_ms {
            let blocker = Blocker::new(BlockerReason::TooRecent, &data.id);
            return not_archivable(kind, corr_id, &[blocker]);
        }
        archive.state = ArchiveState::Deleted;
        archive.deleted_at = Some(now);
        root.tags.insert(TAG_ARCHIVE.to_owned(), archive.encode());
    }
    // Repeated for an archive already marked deleted, because the earlier
    // request may have stopped before every object was gone.
    state.archives.effect = Some(ArchiveEffect::Delete(archive.clone()));
    crate::protocol::response(
        kind,
        corr_id,
        200,
        serde_json::json!({
            "archive": archive,
            "alreadyDeleted": already_deleted,
        }),
    )
}

// ---- Object storage ----

pub async fn store_objects<IO: BlobKv + Sync>(
    io: &IO,
    reference: &ArchiveRef,
    encoded: &[u8],
) -> Result<(), StoreError> {
    store_objects_bounded(io, reference, encoded, PayloadLimit::unbounded()).await
}

pub async fn store_objects_bounded<IO: BlobKv + Sync>(
    io: &IO,
    reference: &ArchiveRef,
    encoded: &[u8],
    limit: PayloadLimit,
) -> Result<(), StoreError> {
    for (key, chunk) in reference
        .object_keys()
        .zip(encoded.chunks(reference.chunk_bytes))
    {
        store_object_bounded(io, &key, chunk, limit).await?;
    }
    Ok(())
}

async fn store_object_bounded<IO: BlobKv + Sync>(
    io: &IO,
    key: &str,
    chunk: &[u8],
    limit: PayloadLimit,
) -> Result<(), StoreError> {
    for _ in 0..crate::constants::MAX_CAS_RETRIES {
        let written = match io.authoritative_entry_bounded(key, limit).await? {
            Some(entry) if !entry.deleted && entry.value == chunk => return Ok(()),
            Some(entry) => io.update(key, chunk.to_vec(), entry.revision).await,
            None => io.create(key, chunk.to_vec()).await,
        };
        match written {
            Ok(_) => return Ok(()),
            // Another attempt is writing the same content under the same key.
            Err(StoreError::CasConflict) => tokio::task::yield_now().await,
            Err(error) => return Err(error),
        }
    }
    Err(StoreError::CasConflict)
}

/// Returns `None` when an object is missing or its content does not match the
/// reference.
pub async fn load_objects<IO: BlobKv + Sync>(
    io: &IO,
    reference: &ArchiveRef,
) -> Result<Option<Vec<u8>>, StoreError> {
    load_objects_bounded(io, reference, PayloadLimit::unbounded()).await
}

pub async fn load_objects_bounded<IO: BlobKv + Sync>(
    io: &IO,
    reference: &ArchiveRef,
    limit: PayloadLimit,
) -> Result<Option<Vec<u8>>, StoreError> {
    let mut encoded = Vec::new();
    for key in reference.object_keys() {
        match io.authoritative_entry_bounded(&key, limit).await? {
            Some(entry) if !entry.deleted && entry.value.len() <= reference.chunk_bytes => {
                encoded.extend(entry.value);
            }
            _ => return Ok(None),
        }
    }
    let intact = encoded.len() == reference.bytes
        && format!("{:x}", Sha256::digest(&encoded)) == reference.digest;
    Ok(intact.then_some(encoded))
}

pub async fn delete_objects<IO: BlobKv + Sync>(
    io: &IO,
    reference: &ArchiveRef,
) -> Result<(), StoreError> {
    delete_objects_bounded(io, reference, PayloadLimit::unbounded()).await
}

pub async fn delete_objects_bounded<IO: BlobKv + Sync>(
    io: &IO,
    reference: &ArchiveRef,
    limit: PayloadLimit,
) -> Result<(), StoreError> {
    for key in reference.object_keys() {
        if let Some(entry) = io.authoritative_entry_bounded(&key, limit).await? {
            io.purge(&key, entry.revision).await?;
        }
    }
    Ok(())
}

/// Restores the archive that holds `id` into `state` for an offline reader.
/// Does nothing when the record is live and was never archived.
pub async fn restore<IO: BlobKv + Sync>(
    io: &IO,
    state: &mut OriginState,
    id: &str,
) -> Result<(), RestoreError> {
    for lookup in candidates(state, id).map_err(|_| RestoreError::Unavailable)? {
        let reference = lookup.reference;
        if reference.state == ArchiveState::Deleted {
            if lookup.run_id == id || reference.recorded(&lookup.run_id, id) {
                return Err(RestoreError::Deleted);
            }
            continue;
        }
        let archive = load_objects(io, &reference)
            .await
            .map_err(|_| RestoreError::Unavailable)?
            .and_then(|encoded| RunArchive::decode(&encoded, &state.origin, &lookup.run_id).ok());
        match archive {
            Some(archive) if lookup.run_id == id || archive.promises.contains_key(id) => {
                archive.restore_into(state);
                break;
            }
            None if lookup.required => return Err(RestoreError::Unavailable),
            _ => {}
        }
    }
    Ok(())
}

/// Restore a required wait target. Even cross-run targets can only be archived
/// under their owner's ID, so unrelated archives are never needed for capture.
pub async fn restore_any<IO: BlobKv + Sync>(
    io: &IO,
    state: &mut OriginState,
    id: &str,
) -> Result<(), RestoreError> {
    restore(io, state, id).await?;
    if !state.promises.contains_key(id) {
        return Err(RestoreError::Unavailable);
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    #[error("the run's archived journal was deleted")]
    Deleted,
    #[error("the run archive is missing or corrupted")]
    Unavailable,
}

#[cfg(test)]
mod retention_tests {
    use super::*;
    use crate::store::OriginState;

    fn root(tag: Option<String>) -> StoredPromise {
        let mut tags = HashMap::new();
        if let Some(tag) = tag {
            tags.insert(TAG_ARCHIVE.to_owned(), tag);
        }
        StoredPromise {
            id: "run".to_owned(),
            state: "fulfilled".to_owned(),
            param: Default::default(),
            value: Default::default(),
            tags,
            timeout_at: 0,
            created_at: 0,
            settled_at: Some(1),
            settlement_seq: Some(1),
        }
    }

    fn archive(state: ArchiveState, deleted_at: Option<i64>) -> String {
        ArchiveRef {
            version: FORMAT_VERSION,
            state,
            digest: "a".repeat(64),
            bytes: 1,
            chunk_bytes: 1,
            promises: 1,
            tasks: 0,
            archived_at: 1,
            deleted_at,
            slash_children: 0,
            dot_children: 0,
        }
        .encode()
    }

    #[test]
    fn expired_deleted_tombstones_drop_only_internal_archive_metadata() {
        let mut state = OriginState::new("origin");
        state.promises.insert(
            "run".to_owned(),
            root(Some(archive(ArchiveState::Deleted, Some(10)))),
        );
        assert_eq!(expire_deleted_tombstones(&mut state, 20, 5), 1);
        let promise = state.promises.get("run").unwrap();
        assert!(promise.tags.get(TAG_ARCHIVE).is_none());
        assert!(promise.is_settled());
    }

    #[test]
    fn retention_keeps_live_and_recent_archive_references() {
        let mut state = OriginState::new("origin");
        state.promises.insert(
            "live".to_owned(),
            root(Some(archive(ArchiveState::Stored, None))),
        );
        state.promises.insert(
            "recent".to_owned(),
            root(Some(archive(ArchiveState::Deleted, Some(19)))),
        );
        assert_eq!(expire_deleted_tombstones(&mut state, 20, 5), 0);
        assert_eq!(state.promises["live"].tags.len(), 1);
        assert_eq!(state.promises["recent"].tags.len(), 1);
    }
}
