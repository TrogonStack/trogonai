//! Observations gathered while choosing which session to continue.

use crate::constants::LEGACY_SNAPSHOT_TMP_PREFIX;
use crate::constants::RANKING_SCAN_TRACE_SCOPE as TRACE_SCOPE;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::FileKind;
use trogonai_harness_host::private_state::{LeafName, PrivateStore};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_types::id::SessionId;
use trogonai_harness_types::time::UnixMillis;

use crate::authority::{
    AuthorityClassification, AuthorityError, classify_authority, entry_exists_relative, open_session_file,
    read_optional_session_file,
};
use crate::catalog_cache::{
    CacheWriteEntry, CacheWriteValue, CachedEntryValue, CatalogCacheError, CatalogWriter, Fingerprint, LegacyRanking,
    LoadedCatalog, MAX_BYTES, MAX_RECORDS, ranking_fingerprint_for_open_session,
};
use crate::discovery::{classify_schema_v3_candidate, read_conversation_metadata};
use crate::event_log::EventIdentifier;
use crate::layout::{SESSION_JSON_FILE, WorkspaceRoot};
use crate::log_markers::{EVENTS_FILE, SESSION_LOCK_FILE};
use crate::store::SessionStore;
use crate::store_types::ProjectionState;

/// Observations made while scanning for the writable-last answer.
pub struct RankingScan {
    /// The catalog cache loaded beside the sessions directory.
    pub cache: LoadedCatalog,
    rows: Vec<CacheWriteEntry>,
    remaining_bytes: usize,
    publishable: bool,
    /// How many candidates were answered from the cache without replay.
    pub reused: usize,
    /// How many candidates required a canonical replay this walk.
    pub refreshed: usize,
}

impl RankingScan {
    /// Loads the cache beside `sessions` and prepares an empty observation set.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogCacheError::Cancelled`] when `cancel` is set.
    pub async fn new(sessions: &PrivateStore, cancel: &CancelToken) -> Result<Self, CatalogCacheError> {
        Ok(Self {
            cache: LoadedCatalog::load(sessions, cancel).await?,
            rows: Vec::new(),
            remaining_bytes: MAX_BYTES,
            publishable: true,
            reused: 0,
            refreshed: 0,
        })
    }

    /// Records one ranking row if the scan is still within its limits.
    pub fn observe(
        &mut self,
        stamp: Fingerprint,
        id: SessionId,
        workspace_root: WorkspaceRoot,
        updated_at_ms: UnixMillis,
        generation: EventIdentifier,
    ) {
        if !self.publishable {
            return;
        }
        let bytes = id.as_str().len() + workspace_root.as_str().len() + 128;
        if self.rows.len() == MAX_RECORDS || bytes > self.remaining_bytes {
            self.publishable = false;
            return;
        }
        self.rows.push(CacheWriteEntry {
            fingerprint: Some(stamp),
            value: CacheWriteValue::LegacyRanking(LegacyRanking {
                id,
                workspace_root,
                updated_at_ms,
                generation,
            }),
        });
        self.remaining_bytes -= bytes;
    }

    /// Writes ranking rows to the catalog when anything changed.
    pub async fn publish(&self, sessions: &PrivateStore, cancel: &CancelToken, tracer: &Tracer) {
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "legacy ranking cache reused={} refreshed={}",
            self.reused,
            self.refreshed
        );
        if !self.publishable {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "legacy ranking cache not saved reason=observation_limit"
            );
            return;
        }
        if self.refreshed == 0 && self.rows.len() == self.cache.ranking_count() {
            return;
        }
        let writer = CatalogWriter::new(sessions);
        if let Err(error) = writer.save_ranking(&self.rows, cancel).await {
            trace_log!(tracer, TRACE_SCOPE, "legacy ranking cache not saved err={error}");
        }
    }
}

/// Whether a directory holds only the files an unpublished start may leave.
///
/// A session started but never committed may hold an empty lock file, optional
/// metadata, and at most one temporary snapshot name; anything else means the
/// directory is not a creation nobody has published yet.
///
/// # Errors
///
/// Returns whatever the host said when the directory could not be read.
pub async fn only_unpublished_creation(
    session_dir: &PrivateStore,
    allow_metadata: bool,
) -> Result<bool, AuthorityError> {
    let dir = session_dir.handle().as_ref();
    if entry_exists_relative(dir, EVENTS_FILE).await? {
        return Ok(false);
    }
    let children = dir.children().await.map_err(AuthorityError::Host)?;
    for name in children {
        let stat = match dir.stat_child(&name).await.map_err(AuthorityError::Host)? {
            Some(stat) => stat,
            None => return Ok(false),
        };
        if stat.kind != FileKind::File {
            return Ok(false);
        }
        let leaf = name.as_str();
        let is_lock = leaf == SESSION_LOCK_FILE;
        let is_metadata = allow_metadata && leaf == SESSION_JSON_FILE;
        if !is_lock && !is_metadata {
            if leaf.len() != LEGACY_SNAPSHOT_TMP_PREFIX.len() + 32 || !leaf.starts_with(LEGACY_SNAPSHOT_TMP_PREFIX) {
                return Ok(false);
            }
            if !leaf[LEGACY_SNAPSHOT_TMP_PREFIX.len()..]
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
            {
                return Ok(false);
            }
        }
        if !stat.is_lone_file() || (is_lock && stat.size != 0) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A fingerprint safe to cache after canonical replay, or nothing if the route
/// changed during priming.
///
/// Publication-only proof: replay does not validate the authority or manifest
/// gates skipped by early hits, so they are rechecked inside the fingerprint
/// window before an observation is stored.
pub async fn ranking_publication_fingerprint(
    store: &SessionStore,
    session_dir: &PrivateStore,
    session_id: &SessionId,
    before_stamp: Fingerprint,
    observed_generation: EventIdentifier,
    replayed_generation: EventIdentifier,
) -> Option<Fingerprint> {
    if observed_generation != replayed_generation {
        return None;
    }
    if read_conversation_metadata(session_dir).await.ok().flatten().is_some() {
        return None;
    }
    if classify_authority(session_dir.handle().as_ref(), session_id).await.ok()
        != Some(AuthorityClassification::SchemaV3)
    {
        return None;
    }
    let projected = classify_schema_v3_candidate(session_dir, session_id).await.ok()?;
    if projected.projection_state != ProjectionState::Stale {
        return None;
    }
    let sessions = store.root().sessions()?;
    let dir_stat = sessions
        .handle()
        .stat_child(&session_leaf(session_id))
        .await
        .ok()
        .flatten()?;
    let after = ranking_fingerprint_for_open_session(
        sessions,
        session_id,
        session_dir.handle().as_ref(),
        dir_stat,
        replayed_generation,
    )
    .await
    .ok()??;
    if before_stamp != after {
        return None;
    }
    Some(after)
}

/// Reuses a cached ranking row when its fingerprint still matches.
pub async fn reuse_ranking_candidate(
    store: &SessionStore,
    scan: &mut RankingScan,
    session_dir: &PrivateStore,
    session_id: &SessionId,
) -> Result<Option<LegacyRanking>, CatalogCacheError> {
    let Some(generation) = scan.cache.ranking_generation(session_id) else {
        return Ok(None);
    };
    let Some(sessions) = store.root().sessions() else {
        return Ok(None);
    };
    let Some(before) = sessions
        .handle()
        .stat_child(&session_leaf(session_id))
        .await
        .ok()
        .flatten()
    else {
        return Ok(None);
    };
    let Some(stamp) =
        ranking_fingerprint_for_open_session(sessions, session_id, session_dir.handle().as_ref(), before, generation)
            .await?
    else {
        return Ok(None);
    };
    let Some(entry) = scan.cache.reuse_ranking(session_id, stamp) else {
        return Ok(None);
    };
    let CachedEntryValue::LegacyRanking(ranking) = entry.value else {
        return Ok(None);
    };
    scan.observe(
        stamp,
        ranking.id.clone(),
        ranking.workspace_root.clone(),
        ranking.updated_at_ms,
        ranking.generation,
    );
    scan.reused += 1;
    Ok(Some(ranking))
}

/// Reads the first log generation without failing the whole candidate path.
pub async fn probe_first_generation(session_dir: &PrivateStore) -> Option<EventIdentifier> {
    let dir = session_dir.handle().as_ref();
    let file = open_session_file(dir, EVENTS_FILE, crate::log_markers::OpenMode::ReadOnly)
        .await
        .ok()??;
    let stat = file.stat().await.ok()?;
    if stat.size == 0 {
        return None;
    }
    let limit = usize::try_from(stat.size).ok()?;
    let bytes = read_optional_session_file(dir, EVENTS_FILE, limit).await.ok()??;
    let log = String::from_utf8(bytes).ok()?;
    crate::replay::read_first_generation(&log).ok()
}

/// Whether conversation metadata names a subagent child session.
#[must_use]
pub fn metadata_is_internal_child(metadata: &crate::session_metadata::SessionMetadata) -> bool {
    metadata.subagent_child
}

fn session_leaf(session_id: &SessionId) -> LeafName {
    LeafName::new(session_id.as_str()).expect("a session id is a leaf name")
}

#[cfg(test)]
#[path = "ranking_scan_tests.rs"]
mod tests;
