//! The resume catalog cache beside a sessions directory.

use crate::constants::CATALOG_CACHE_MAGIC as MAGIC;
pub use crate::constants::CATALOG_CACHE_MAX_RECORDS as MAX_RECORDS;
use crate::constants::CATALOG_CACHE_WRITE_CANNOT_FAIL as WRITE_CANNOT_FAIL;
pub use crate::constants::CATALOG_FILE;
pub use crate::constants::MAX_BYTES;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use serde_json::Value;
use sha2::{Digest, Sha256};
use trogonai_harness_host::FileKind;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::private_state::{
    DurableError, HostFailureError, LeafName, PrivateDirHandle, PrivateStore, Stat,
};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::config::ConversationLanguage;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_workspace::MAX_PATH_BYTES;

use crate::durable::{parse_conversation_language, validate_workspace_root};
use crate::event_log::EventIdentifier;
use crate::layout::WorkspaceRoot;
use crate::session_metadata::MAX_SESSION_TITLE_BYTES;
use crate::store_types::SessionSummary;

/// Reports whether a persisted catalog exists without reading or parsing it.
///
/// This is a best-effort startup gate: anything other than a regular file is
/// treated as absent so profiles that have never opened the picker do not pay
/// for session discovery.
pub async fn catalog_file_exists(sessions: &PrivateStore) -> bool {
    matches!(
        sessions.handle().stat_child(&leaf(CATALOG_FILE)).await,
        Ok(Some(stat)) if stat.kind == FileKind::File
    )
}

/// A stat fingerprint carried beside each cached row.
pub type Fingerprint = [u8; 32];

/// Why the catalog cache could not be read or written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CatalogCacheError {
    /// The caller stopped before the work finished.
    #[error("cancelled")]
    Cancelled,
    /// What was stored is not a cache the runtime wrote.
    #[error("what is stored is not a cache trogonai wrote")]
    Invalid,
    /// The cache would hold more than it may.
    #[error("the cache would hold more than it may")]
    TooLarge,
    /// A ranking fingerprint cannot be taken on this host.
    #[error("a ranking fingerprint cannot be taken on this host")]
    RankingUnavailable,
    /// The directory would not take what was written.
    #[error(transparent)]
    Durable(#[from] DurableError),
    /// The host refused an operation the cache needed.
    #[error(transparent)]
    Host(#[from] HostFailureError),
}

/// A ranking observation kept for legacy sessions not yet in the picker cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyRanking {
    /// Which session the observation belongs to.
    pub id: SessionId,
    /// Which project the session belongs to.
    pub workspace_root: WorkspaceRoot,
    /// When the session was last written.
    pub updated_at_ms: UnixMillis,
    /// Which log generation the observation bound to.
    pub generation: EventIdentifier,
}

/// One row the cache may hold after it has been validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CachedEntryValue {
    /// A session a person may pick.
    Visible(SessionSummary),
    /// A session id excluded from the picker.
    Excluded(SessionId),
    /// Ranking evidence for a legacy session.
    LegacyRanking(LegacyRanking),
}

/// One cache entry handed back to a caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedEntry {
    /// The fingerprint the row was stored under, when one was recorded.
    pub fingerprint: Fingerprint,
    /// What the row says about the session.
    pub value: CachedEntryValue,
}

impl CachedEntry {
    /// Which session this entry names.
    #[must_use]
    pub fn id(&self) -> &SessionId {
        match &self.value {
            CachedEntryValue::Visible(summary) => &summary.id,
            CachedEntryValue::Excluded(id) => id,
            CachedEntryValue::LegacyRanking(ranking) => &ranking.id,
        }
    }
}

/// A parsed catalog cache held in memory.
#[derive(Debug, Default)]
pub struct LoadedCatalog {
    bytes: Option<Vec<u8>>,
    rows: Vec<ParsedRow>,
    index: HashMap<String, usize>,
    picker_count: usize,
}

#[derive(Debug, Clone)]
struct ParsedRow {
    id: SessionId,
    fingerprint: Fingerprint,
    value: ParsedRowValue,
}

#[derive(Debug, Clone)]
enum ParsedRowValue {
    Visible(SummaryFields),
    Excluded,
    LegacyRanking {
        workspace_root: WorkspaceRoot,
        updated_at_ms: UnixMillis,
        generation: EventIdentifier,
    },
}

#[derive(Debug, Clone)]
struct SummaryFields {
    workspace_root: Option<WorkspaceRoot>,
    origin_workspace_root: Option<WorkspaceRoot>,
    title: Option<String>,
    preview: Option<String>,
    display_metadata_present: bool,
    created_at_ms: UnixMillis,
    updated_at_ms: UnixMillis,
    history_len: usize,
    language: ConversationLanguage,
    has_checkpoint: bool,
    has_managed_children: bool,
}

impl LoadedCatalog {
    /// Whether a cache file was loaded.
    #[must_use]
    pub fn present(&self) -> bool {
        self.bytes.is_some()
    }

    /// How many picker rows the cache holds.
    #[must_use]
    pub fn count(&self) -> usize {
        self.picker_count
    }

    /// How many ranking-only rows the cache holds.
    #[must_use]
    pub fn ranking_count(&self) -> usize {
        self.index.len().saturating_sub(self.picker_count)
    }

    /// Whether a picker row exists for this session.
    #[must_use]
    pub fn contains(&self, id: &SessionId) -> bool {
        self.index
            .get(id.as_str())
            .is_some_and(|position| !matches!(self.rows[*position].value, ParsedRowValue::LegacyRanking { .. }))
    }

    /// Loads the cache beside a sessions directory.
    pub async fn load(sessions: &PrivateStore, cancel: &CancelToken) -> Result<Self, CatalogCacheError> {
        match load_checked(sessions, cancel).await {
            Ok(loaded) => Ok(loaded),
            Err(CatalogCacheError::Cancelled) => Err(CatalogCacheError::Cancelled),
            Err(_) => Ok(Self::default()),
        }
    }

    /// Reuses a picker row when its fingerprint still matches.
    #[must_use]
    pub fn reuse(&self, id: &SessionId, fingerprint: Fingerprint) -> Option<CachedEntry> {
        let position = *self.index.get(id.as_str())?;
        let row = &self.rows[position];
        if matches!(row.value, ParsedRowValue::LegacyRanking { .. }) || row.fingerprint != fingerprint {
            return None;
        }
        Some(clone_row(row, fingerprint))
    }

    /// Reads the generation recorded for a ranking row.
    #[must_use]
    pub fn ranking_generation(&self, id: &SessionId) -> Option<EventIdentifier> {
        let position = *self.index.get(id.as_str())?;
        match self.rows[position].value {
            ParsedRowValue::LegacyRanking { generation, .. } => Some(generation),
            ParsedRowValue::Visible(_) | ParsedRowValue::Excluded => None,
        }
    }

    /// Reuses a ranking row when its fingerprint still matches.
    #[must_use]
    pub fn reuse_ranking(&self, id: &SessionId, fingerprint: Fingerprint) -> Option<CachedEntry> {
        let position = *self.index.get(id.as_str())?;
        let row = &self.rows[position];
        if !matches!(row.value, ParsedRowValue::LegacyRanking { .. }) || row.fingerprint != fingerprint {
            return None;
        }
        Some(clone_row(row, fingerprint))
    }
}

/// Writes the resume catalog cache beside a sessions directory.
pub struct CatalogWriter<'a> {
    sessions: &'a PrivateStore,
}

impl<'a> CatalogWriter<'a> {
    /// Holds a sessions directory that may be written.
    #[must_use]
    pub const fn new(sessions: &'a PrivateStore) -> Self {
        Self { sessions }
    }

    /// Replaces the picker rows in the cache.
    pub async fn save_picker(
        &self,
        entries: &[CacheWriteEntry],
        cancel: &CancelToken,
    ) -> Result<(), CatalogCacheError> {
        self.save_kind(entries, SavePurpose::Picker, cancel).await
    }

    /// Replaces the ranking rows in the cache, preserving valid picker rows.
    pub async fn save_ranking(
        &self,
        entries: &[CacheWriteEntry],
        cancel: &CancelToken,
    ) -> Result<(), CatalogCacheError> {
        self.save_kind(entries, SavePurpose::Ranking, cancel).await
    }

    async fn save_kind(
        &self,
        entries: &[CacheWriteEntry],
        purpose: SavePurpose,
        cancel: &CancelToken,
    ) -> Result<(), CatalogCacheError> {
        if cancel.is_cancelled() {
            return Err(CatalogCacheError::Cancelled);
        }
        if entries.len() > MAX_RECORDS {
            return Err(CatalogCacheError::TooLarge);
        }
        let previous = LoadedCatalog::load(self.sessions, cancel).await?;
        let mut replaced = HashMap::new();
        let mut payload = String::from('[');
        let mut written = 0usize;
        for entry in entries {
            if cancel.is_cancelled() {
                return Err(CatalogCacheError::Cancelled);
            }
            let Some(fingerprint) = entry.fingerprint else {
                continue;
            };
            let is_ranking = matches!(entry.value, CacheWriteValue::LegacyRanking(_));
            if is_ranking != matches!(purpose, SavePurpose::Ranking) {
                return Err(CatalogCacheError::Invalid);
            }
            replaced.insert(entry.id().as_str().to_owned(), ());
            write_row(&mut payload, &mut written, entry, fingerprint)?;
        }
        if previous.present() {
            for row in &previous.rows {
                if cancel.is_cancelled() {
                    return Err(CatalogCacheError::Cancelled);
                }
                let row_is_ranking = matches!(row.value, ParsedRowValue::LegacyRanking { .. });
                if row_is_ranking == matches!(purpose, SavePurpose::Ranking) || replaced.contains_key(row.id.as_str()) {
                    continue;
                }
                let current = if row_is_ranking {
                    ranking_fingerprint(
                        self.sessions,
                        &row.id,
                        match row.value {
                            ParsedRowValue::LegacyRanking { generation, .. } => generation,
                            _ => unreachable!("ranking rows only"),
                        },
                    )
                    .await?
                } else {
                    fingerprint(self.sessions, &row.id).await?
                };
                if current == Some(row.fingerprint) {
                    append_existing_row(&mut payload, &mut written, row)?;
                }
            }
        }
        payload.push(']');
        if cancel.is_cancelled() {
            return Err(CatalogCacheError::Cancelled);
        }
        let digest = Sha256::digest(payload.as_bytes());
        let mut out = Vec::with_capacity(MAGIC.len() + digest.len() + payload.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&digest);
        out.extend_from_slice(payload.as_bytes());
        self.sessions.replace(&leaf(CATALOG_FILE), &out).await?;
        Ok(())
    }
}

/// One entry handed to the cache writer.
#[derive(Debug, Clone)]
pub struct CacheWriteEntry {
    /// The fingerprint observed for this row, if the scan completed.
    pub fingerprint: Option<Fingerprint>,
    /// What to store.
    pub value: CacheWriteValue,
}

impl CacheWriteEntry {
    /// Which session this entry names.
    #[must_use]
    pub fn id(&self) -> &SessionId {
        match &self.value {
            CacheWriteValue::Visible(summary) => &summary.id,
            CacheWriteValue::Excluded(id) => id,
            CacheWriteValue::LegacyRanking(ranking) => &ranking.id,
        }
    }
}

/// What a cache write may store.
#[derive(Debug, Clone)]
pub enum CacheWriteValue {
    /// A visible picker row.
    Visible(SessionSummary),
    /// A session excluded from the picker.
    Excluded(SessionId),
    /// A ranking observation.
    LegacyRanking(LegacyRanking),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SavePurpose {
    Picker,
    Ranking,
}

/// Takes a picker fingerprint from the stats beside one session directory.
pub async fn fingerprint(sessions: &PrivateStore, id: &SessionId) -> Result<Option<Fingerprint>, CatalogCacheError> {
    let before = match stat_child(sessions, id).await? {
        Some(stat) if stat.kind == FileKind::Directory => stat,
        _ => return Ok(None),
    };
    let mut digest = Sha256::new();
    add_stat(&mut digest, before);
    let session_dir = match open_child_dir(sessions, id).await? {
        Some(dir) => dir,
        None => return Ok(None),
    };
    let session_stat = match stat_named_child(session_dir.as_ref(), "session.json").await? {
        Some(stat) if stat.is_lone_file() => stat,
        _ => return Ok(None),
    };
    add_stat(&mut digest, session_stat);
    if let Some(stat) = stat_named_child(session_dir.as_ref(), "events.jsonl").await? {
        if !stat.is_lone_file() {
            return Ok(None);
        }
        digest.update([1]);
        add_stat(&mut digest, stat);
    } else {
        digest.update([0]);
    }
    for name in ["authority.json", "authority.pending.json", "display.json"] {
        if let Some(stat) = stat_named_child(session_dir.as_ref(), name).await? {
            if !stat.is_lone_file() {
                return Ok(None);
            }
            digest.update([1]);
            add_stat(&mut digest, stat);
        } else {
            digest.update([0]);
        }
    }
    let child = stat_named_child(session_dir.as_ref(), "subagent").await?;
    if let Some(stat) = child {
        if stat.kind != FileKind::Directory {
            return Ok(None);
        }
        digest.update([1]);
        add_stat(&mut digest, stat);
        if let Some(subagent_dir) = open_named_child_dir(session_dir.as_ref(), "subagent").await? {
            for name in ["owner.json", "control.json"] {
                if let Some(marker) = stat_named_child(subagent_dir.as_ref(), name).await? {
                    if !marker.is_lone_file() {
                        return Ok(None);
                    }
                    digest.update([1]);
                    add_stat(&mut digest, marker);
                } else {
                    digest.update([0]);
                }
            }
        } else {
            return Ok(None);
        }
    } else {
        digest.update([0]);
    }
    let after = match stat_child(sessions, id).await? {
        Some(stat) => stat,
        None => return Ok(None),
    };
    if !same_stat(before, after) {
        return Ok(None);
    }
    Ok(Some(digest.finalize().into()))
}

/// Takes a ranking fingerprint for one session and generation.
pub async fn ranking_fingerprint(
    sessions: &PrivateStore,
    id: &SessionId,
    generation: EventIdentifier,
) -> Result<Option<Fingerprint>, CatalogCacheError> {
    let before = match stat_child(sessions, id).await? {
        Some(stat) if stat.kind == FileKind::Directory => stat,
        _ => return Ok(None),
    };
    let session_dir = match open_child_dir(sessions, id).await? {
        Some(dir) => dir,
        None => return Ok(None),
    };
    ranking_fingerprint_for_open_session(sessions, id, session_dir.as_ref(), before, generation).await
}

/// Takes a ranking fingerprint using the same directory handle replay uses.
pub async fn ranking_fingerprint_for_open_session(
    sessions: &PrivateStore,
    id: &SessionId,
    session_dir: &dyn PrivateDirHandle,
    before: Stat,
    generation: EventIdentifier,
) -> Result<Option<Fingerprint>, CatalogCacheError> {
    let opened = session_dir.stat().await?;
    if opened != before {
        return Ok(None);
    }
    let mut hash = Sha256::new();
    add_stat(&mut hash, before);
    add_device(&mut hash, opened)?;
    for name in [
        "session.json",
        "events.jsonl",
        "authority.json",
        "authority.pending.json",
        "commit.pending.json",
        "session.legacy.json",
        "checkpoint.json",
    ] {
        if !add_ranking_file(&mut hash, session_dir, name).await? {
            return Ok(None);
        }
    }
    let watermark = format!("commit.{generation}.json");
    if !add_ranking_file(&mut hash, session_dir, &watermark).await? {
        return Ok(None);
    }
    let child_stat = stat_named_child(session_dir, "subagent").await?;
    if let Some(child_stat) = child_stat {
        if child_stat.kind != FileKind::Directory {
            return Ok(None);
        }
        hash.update([1]);
        add_stat(&mut hash, child_stat);
        add_device(&mut hash, child_stat)?;
        let child = match open_named_child_dir(session_dir, "subagent").await? {
            Some(child) => child,
            None => return Ok(None),
        };
        if child.stat().await? != child_stat {
            return Ok(None);
        }
        for name in ["owner.json", "control.json"] {
            if !add_ranking_file(&mut hash, child.as_ref(), name).await? {
                return Ok(None);
            }
        }
        let after_child = stat_named_child(session_dir, "subagent").await?;
        if after_child != Some(child_stat) {
            return Ok(None);
        }
    } else {
        hash.update([0]);
    }
    if session_dir.stat().await? != before {
        return Ok(None);
    }
    let after_root = stat_child(sessions, id).await?;
    if after_root != Some(before) {
        return Ok(None);
    }
    Ok(Some(hash.finalize().into()))
}

async fn load_checked(sessions: &PrivateStore, cancel: &CancelToken) -> Result<LoadedCatalog, CatalogCacheError> {
    let Some(file) = open_verified(sessions).await? else {
        return Ok(LoadedCatalog::default());
    };
    if cancel.is_cancelled() {
        return Err(CatalogCacheError::Cancelled);
    }
    let stat = file.stat().await?;
    if !stat.is_private_file() || stat.size as usize > MAX_BYTES || (stat.size as usize) < MAGIC.len() + 32 {
        return Err(CatalogCacheError::Invalid);
    }
    let bytes = file.read_all(MAX_BYTES).await.map_err(|_| CatalogCacheError::Invalid)?;
    if !bytes.starts_with(MAGIC) {
        return Err(CatalogCacheError::Invalid);
    }
    let digest = &bytes[MAGIC.len()..MAGIC.len() + 32];
    let payload = &bytes[MAGIC.len() + 32..];
    let computed = Sha256::digest(payload);
    if digest != computed.as_slice() {
        return Err(CatalogCacheError::Invalid);
    }
    let value: Value = serde_json::from_slice(payload).map_err(|_| CatalogCacheError::Invalid)?;
    let rows_value = value.as_array().ok_or(CatalogCacheError::Invalid)?;
    if rows_value.len() > MAX_RECORDS {
        return Err(CatalogCacheError::Invalid);
    }
    let mut rows = Vec::with_capacity(rows_value.len());
    let mut index = HashMap::with_capacity(rows_value.len());
    let mut picker_count = 0usize;
    for (position, row) in rows_value.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(CatalogCacheError::Cancelled);
        }
        let parsed = parse_row(row)?;
        if !matches!(parsed.value, ParsedRowValue::LegacyRanking { .. }) {
            picker_count += 1;
        }
        if index.insert(parsed.id.as_str().to_owned(), position).is_some() {
            return Err(CatalogCacheError::Invalid);
        }
        rows.push(parsed);
    }
    Ok(LoadedCatalog {
        bytes: Some(bytes),
        rows,
        index,
        picker_count,
    })
}

fn parse_row(row: &Value) -> Result<ParsedRow, CatalogCacheError> {
    let object = row.as_object().ok_or(CatalogCacheError::Invalid)?;
    let id_raw = object
        .get("id")
        .and_then(Value::as_str)
        .ok_or(CatalogCacheError::Invalid)?;
    let id = SessionId::new(id_raw).map_err(|_| CatalogCacheError::Invalid)?;
    let fingerprint_raw = object
        .get("fingerprint")
        .and_then(Value::as_str)
        .ok_or(CatalogCacheError::Invalid)?;
    if fingerprint_raw.len() != 64 {
        return Err(CatalogCacheError::Invalid);
    }
    let fingerprint = parse_hex_fingerprint(fingerprint_raw).ok_or(CatalogCacheError::Invalid)?;
    let value = object.get("value").ok_or(CatalogCacheError::Invalid)?;
    let parsed_value = parse_row_value(value)?;
    Ok(ParsedRow {
        id,
        fingerprint,
        value: parsed_value,
    })
}

fn parse_row_value(value: &Value) -> Result<ParsedRowValue, CatalogCacheError> {
    if value.as_str() == Some("excluded") {
        return Ok(ParsedRowValue::Excluded);
    }
    let object = value.as_object().ok_or(CatalogCacheError::Invalid)?;
    if object.contains_key("visible") {
        let visible = object
            .get("visible")
            .and_then(Value::as_object)
            .ok_or(CatalogCacheError::Invalid)?;
        let created_at_ms = visible
            .get("created_at_ms")
            .and_then(Value::as_i64)
            .ok_or(CatalogCacheError::Invalid)?;
        let updated_at_ms = visible
            .get("updated_at_ms")
            .and_then(Value::as_i64)
            .ok_or(CatalogCacheError::Invalid)?;
        if created_at_ms < 0 || updated_at_ms < created_at_ms {
            return Err(CatalogCacheError::Invalid);
        }
        let history_len = visible
            .get("history_len")
            .and_then(Value::as_u64)
            .and_then(|len| usize::try_from(len).ok())
            .ok_or(CatalogCacheError::Invalid)?;
        let has_checkpoint = visible.get("has_checkpoint").and_then(Value::as_bool).unwrap_or(false);
        if history_len == 0 && !has_checkpoint {
            return Err(CatalogCacheError::Invalid);
        }
        let language = parse_conversation_language(
            visible
                .get("language")
                .and_then(Value::as_str)
                .ok_or(CatalogCacheError::Invalid)?,
        )
        .map_err(|_| CatalogCacheError::Invalid)?;
        let workspace_root = optional_workspace_root(visible.get("workspace_root"))?;
        let origin_workspace_root = optional_workspace_root(visible.get("origin_workspace_root"))?;
        if let Some(title) = visible.get("title").and_then(Value::as_str)
            && (title.len() > MAX_SESSION_TITLE_BYTES || !title.is_ascii())
        {
            return Err(CatalogCacheError::Invalid);
        }
        return Ok(ParsedRowValue::Visible(SummaryFields {
            workspace_root,
            origin_workspace_root,
            title: visible.get("title").and_then(Value::as_str).map(str::to_owned),
            preview: visible.get("preview").and_then(Value::as_str).map(str::to_owned),
            display_metadata_present: visible
                .get("display_metadata_present")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            created_at_ms: UnixMillis::new(created_at_ms),
            updated_at_ms: UnixMillis::new(updated_at_ms),
            history_len,
            language,
            has_checkpoint,
            has_managed_children: visible
                .get("has_managed_children")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }));
    }
    if let Some(ranking) = object.get("legacy_ranking").and_then(Value::as_object) {
        let workspace_root = ranking
            .get("workspace_root")
            .and_then(Value::as_str)
            .ok_or(CatalogCacheError::Invalid)?;
        validate_workspace_root(workspace_root).map_err(|_| CatalogCacheError::Invalid)?;
        let updated_at_ms = ranking
            .get("updated_at_ms")
            .and_then(Value::as_i64)
            .ok_or(CatalogCacheError::Invalid)?;
        if updated_at_ms < 0 {
            return Err(CatalogCacheError::Invalid);
        }
        let generation = parse_generation(ranking.get("generation").ok_or(CatalogCacheError::Invalid)?)
            .ok_or(CatalogCacheError::Invalid)?;
        return Ok(ParsedRowValue::LegacyRanking {
            workspace_root: WorkspaceRoot::new(workspace_root).ok_or(CatalogCacheError::Invalid)?,
            updated_at_ms: UnixMillis::new(updated_at_ms),
            generation,
        });
    }
    Err(CatalogCacheError::Invalid)
}

fn optional_workspace_root(value: Option<&Value>) -> Result<Option<WorkspaceRoot>, CatalogCacheError> {
    let Some(raw) = value.and_then(Value::as_str) else {
        return Ok(None);
    };
    if !std::path::Path::new(raw).is_absolute() || raw.len() > MAX_PATH_BYTES {
        return Err(CatalogCacheError::Invalid);
    }
    Ok(Some(WorkspaceRoot::new(raw).ok_or(CatalogCacheError::Invalid)?))
}

fn parse_generation(value: &Value) -> Option<EventIdentifier> {
    if let Some(hex) = value.as_str() {
        return EventIdentifier::parse(hex);
    }
    let array = value.as_array()?;
    if array.len() != EventIdentifier::BYTES {
        return None;
    }
    let mut bytes = [0u8; EventIdentifier::BYTES];
    for (index, entry) in array.iter().enumerate() {
        bytes[index] = u8::try_from(entry.as_u64()?).ok()?;
    }
    Some(EventIdentifier::from_bytes(bytes))
}

fn clone_row(row: &ParsedRow, fingerprint: Fingerprint) -> CachedEntry {
    CachedEntry {
        fingerprint,
        value: match &row.value {
            ParsedRowValue::Visible(summary) => CachedEntryValue::Visible(SessionSummary {
                id: row.id.clone(),
                workspace_root: summary.workspace_root.clone(),
                origin_workspace_root: summary.origin_workspace_root.clone(),
                title: summary.title.clone(),
                preview: summary.preview.clone(),
                display_metadata_present: summary.display_metadata_present,
                created_at_ms: summary.created_at_ms,
                updated_at_ms: summary.updated_at_ms,
                conversation_language: summary.language.clone(),
                history_len: summary.history_len,
                has_checkpoint: summary.has_checkpoint,
                has_managed_children: summary.has_managed_children,
            }),
            ParsedRowValue::Excluded => CachedEntryValue::Excluded(row.id.clone()),
            ParsedRowValue::LegacyRanking {
                workspace_root,
                updated_at_ms,
                generation,
            } => CachedEntryValue::LegacyRanking(LegacyRanking {
                id: row.id.clone(),
                workspace_root: workspace_root.clone(),
                updated_at_ms: *updated_at_ms,
                generation: *generation,
            }),
        },
    }
}

fn write_row(
    payload: &mut String,
    written: &mut usize,
    entry: &CacheWriteEntry,
    fingerprint: Fingerprint,
) -> Result<(), CatalogCacheError> {
    if *written == MAX_RECORDS {
        return Err(CatalogCacheError::TooLarge);
    }
    if *written != 0 {
        payload.push(',');
    }
    let hex = fingerprint_hex(&fingerprint);
    payload.push('{');
    write!(
        payload,
        "\"id\":\"{}\",\"fingerprint\":\"{}\",\"value\":",
        entry.id().as_str(),
        hex
    )
    .expect(WRITE_CANNOT_FAIL);
    match &entry.value {
        CacheWriteValue::Visible(summary) => write_visible_summary(payload, summary)?,
        CacheWriteValue::Excluded(_) => payload.push_str("\"excluded\""),
        CacheWriteValue::LegacyRanking(ranking) => {
            payload.push_str("{\"legacy_ranking\":{");
            write!(
                payload,
                "\"workspace_root\":{},\"updated_at_ms\":{},\"generation\":",
                json_string(ranking.workspace_root.as_str()),
                ranking.updated_at_ms.as_millis()
            )
            .expect(WRITE_CANNOT_FAIL);
            write_generation_array(payload, ranking.generation);
            payload.push_str("}}");
        }
    }
    payload.push('}');
    *written += 1;
    if payload.len() > MAX_BYTES.saturating_sub(MAGIC.len() + 32 + 1) {
        return Err(CatalogCacheError::TooLarge);
    }
    Ok(())
}

fn append_existing_row(payload: &mut String, written: &mut usize, row: &ParsedRow) -> Result<(), CatalogCacheError> {
    if *written == MAX_RECORDS {
        return Err(CatalogCacheError::TooLarge);
    }
    if *written != 0 {
        payload.push(',');
    }
    let hex = fingerprint_hex(&row.fingerprint);
    payload.push('{');
    write!(
        payload,
        "\"id\":\"{}\",\"fingerprint\":\"{}\",\"value\":",
        row.id.as_str(),
        hex
    )
    .expect(WRITE_CANNOT_FAIL);
    match &row.value {
        ParsedRowValue::Visible(summary) => {
            write_visible_fields(payload, &row.id, summary)?;
        }
        ParsedRowValue::Excluded => payload.push_str("\"excluded\""),
        ParsedRowValue::LegacyRanking {
            workspace_root,
            updated_at_ms,
            generation,
        } => {
            payload.push_str("{\"legacy_ranking\":{");
            write!(
                payload,
                "\"workspace_root\":{},\"updated_at_ms\":{},\"generation\":",
                json_string(workspace_root.as_str()),
                updated_at_ms.as_millis()
            )
            .expect(WRITE_CANNOT_FAIL);
            write_generation_array(payload, *generation);
            payload.push_str("}}");
        }
    }
    payload.push('}');
    *written += 1;
    Ok(())
}

fn write_visible_summary(payload: &mut String, summary: &SessionSummary) -> Result<(), CatalogCacheError> {
    payload.push_str("{\"visible\":");
    write_visible_fields(
        payload,
        &summary.id,
        &SummaryFields {
            workspace_root: summary.workspace_root.clone(),
            origin_workspace_root: summary.origin_workspace_root.clone(),
            title: summary.title.clone(),
            preview: summary.preview.clone(),
            display_metadata_present: summary.display_metadata_present,
            created_at_ms: summary.created_at_ms,
            updated_at_ms: summary.updated_at_ms,
            history_len: summary.history_len,
            language: summary.conversation_language.clone(),
            has_checkpoint: summary.has_checkpoint,
            has_managed_children: summary.has_managed_children,
        },
    )?;
    payload.push('}');
    Ok(())
}

fn write_visible_fields(
    payload: &mut String,
    _id: &SessionId,
    summary: &SummaryFields,
) -> Result<(), CatalogCacheError> {
    payload.push('{');
    write_optional_string_field(
        payload,
        "workspace_root",
        summary.workspace_root.as_ref().map(WorkspaceRoot::as_str),
    )?;
    write_optional_string_field(
        payload,
        "origin_workspace_root",
        summary.origin_workspace_root.as_ref().map(WorkspaceRoot::as_str),
    )?;
    write_optional_string_field(payload, "title", summary.title.as_deref())?;
    write_optional_string_field(payload, "preview", summary.preview.as_deref())?;
    write!(
        payload,
        "\"display_metadata_present\":{},\"created_at_ms\":{},\"updated_at_ms\":{},\"history_len\":{},\"language\":{},\"has_checkpoint\":{},\"has_managed_children\":{}}}",
        summary.display_metadata_present,
        summary.created_at_ms.as_millis(),
        summary.updated_at_ms.as_millis(),
        summary.history_len,
        json_string(summary.language.as_str()),
        summary.has_checkpoint,
        summary.has_managed_children
    )
    .expect(WRITE_CANNOT_FAIL);
    Ok(())
}

fn write_optional_string_field(payload: &mut String, name: &str, value: Option<&str>) -> Result<(), CatalogCacheError> {
    match value {
        Some(text) => {
            write!(payload, "\"{name}\":{},", json_string(text)).expect(WRITE_CANNOT_FAIL);
        }
        None => write!(payload, "\"{name}\":null,").expect(WRITE_CANNOT_FAIL),
    }
    Ok(())
}

fn write_generation_array(payload: &mut String, generation: EventIdentifier) {
    payload.push('[');
    for (index, byte) in generation.as_bytes().iter().enumerate() {
        if index != 0 {
            payload.push(',');
        }
        write!(payload, "{byte}").expect(WRITE_CANNOT_FAIL);
    }
    payload.push(']');
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).expect("a stored string is JSON-safe")
}

fn fingerprint_hex(fingerprint: &Fingerprint) -> String {
    trogonai_harness_types::hex::encode(fingerprint)
}

fn parse_hex_fingerprint(text: &str) -> Option<Fingerprint> {
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, chunk) in text.as_bytes().chunks(2).enumerate() {
        out[index] = u8::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
    }
    Some(out)
}

async fn open_verified(
    sessions: &PrivateStore,
) -> Result<Option<Box<dyn trogonai_harness_host::PrivateFileHandle>>, CatalogCacheError> {
    let file = match sessions.handle().open_child_file(&leaf(CATALOG_FILE)).await {
        Ok(Some(file)) => file,
        Ok(None) | Err(HostFailureError::NotFound) => return Ok(None),
        Err(failure) => return Err(failure.into()),
    };
    if !file.stat().await?.is_private_file() {
        return Err(CatalogCacheError::Invalid);
    }
    Ok(Some(file))
}

async fn stat_child(sessions: &PrivateStore, id: &SessionId) -> Result<Option<Stat>, CatalogCacheError> {
    match sessions.handle().stat_child(&leaf(id.as_str())).await {
        Ok(stat) => Ok(stat),
        Err(HostFailureError::NotFound) => Ok(None),
        Err(failure) => Err(failure.into()),
    }
}

async fn open_child_dir(
    sessions: &PrivateStore,
    id: &SessionId,
) -> Result<Option<Arc<dyn PrivateDirHandle>>, CatalogCacheError> {
    match sessions.handle().open_child_dir(&leaf(id.as_str())).await {
        Ok(dir) => Ok(dir),
        Err(HostFailureError::NotFound) => Ok(None),
        Err(failure) => Err(failure.into()),
    }
}

async fn open_named_child_dir(
    dir: &dyn PrivateDirHandle,
    name: &str,
) -> Result<Option<Arc<dyn PrivateDirHandle>>, CatalogCacheError> {
    match dir.open_child_dir(&leaf(name)).await {
        Ok(child) => Ok(child),
        Err(HostFailureError::NotFound) => Ok(None),
        Err(failure) => Err(failure.into()),
    }
}

async fn stat_named_child(dir: &dyn PrivateDirHandle, name: &str) -> Result<Option<Stat>, CatalogCacheError> {
    match dir.stat_child(&leaf(name)).await {
        Ok(stat) => Ok(stat),
        Err(HostFailureError::NotFound) => Ok(None),
        Err(failure) => Err(failure.into()),
    }
}

async fn add_ranking_file(
    hash: &mut Sha256,
    dir: &dyn PrivateDirHandle,
    name: &str,
) -> Result<bool, CatalogCacheError> {
    hash.update(name.as_bytes());
    hash.update([0]);
    if let Some(stat) = stat_named_child(dir, name).await? {
        if !stat.is_lone_file() {
            return Ok(false);
        }
        hash.update([1]);
        add_stat(hash, stat);
        add_device(hash, stat)?;
    } else {
        hash.update([0]);
    }
    Ok(true)
}

fn add_stat(hash: &mut Sha256, stat: Stat) {
    let kind = match stat.kind {
        FileKind::File => 0u128,
        FileKind::Directory => 1,
        FileKind::Socket => 2,
        FileKind::Other => 3,
    };
    for value in [
        stat.inode as u128,
        stat.links as u128,
        stat.size as u128,
        kind,
        stat.mode.bits() as u128,
        stat.modified_ns as u128,
        stat.changed_ns as u128,
    ] {
        hash.update(value.to_le_bytes());
    }
}

fn add_device(hash: &mut Sha256, stat: Stat) -> Result<(), CatalogCacheError> {
    if stat.device == 0 {
        return Err(CatalogCacheError::RankingUnavailable);
    }
    hash.update(stat.device.to_le_bytes());
    Ok(())
}

fn same_stat(left: Stat, right: Stat) -> bool {
    left.inode == right.inode
        && left.links == right.links
        && left.kind == right.kind
        && left.size == right.size
        && left.mode == right.mode
        && left.modified_ns == right.modified_ns
        && left.changed_ns == right.changed_ns
}

fn leaf(name: &str) -> LeafName {
    LeafName::new(name).expect("a name trogonai chose itself is a leaf name")
}

#[cfg(test)]
#[path = "catalog_cache_tests.rs"]
mod tests;
