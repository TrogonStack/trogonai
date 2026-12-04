//! The most recent session of this project that a run may take up again.

use crate::constants::MANIFEST_NAMES_A_PROJECT;
use crate::constants::MODE;
use trogonai_harness_host::private_state::{FileKind, PrivateStore};
use trogonai_harness_types::id::SessionId;

use crate::authority::{AuthorityClassification, AuthorityError, classify_authority, entry_exists_relative};
use crate::catalog_cache::{CatalogCacheError, LegacyRanking};
use crate::discovery::{
    CandidateError, DiscoveryEvent, DiscoveryFailure, DiscoveryOutcome, WritableCandidate, classify_legacy_candidate,
    classify_schema_v3_candidate, fenced_legacy_writable_candidate, log_discovery, log_discovery_error,
    read_conversation_metadata, writable_candidate_newer, writable_conversation_candidate,
};
use crate::latest_pointer::LATEST_SESSIONS_DIR;
use crate::log::{MarkerError, SessionOpenError};
use crate::log_markers::AUTHORITY_INTENT_FILE;
use crate::migration::load_schema_v3_read_only;
use crate::ranking_scan::{
    RankingScan, metadata_is_internal_child, only_unpublished_creation, probe_first_generation,
    ranking_publication_fingerprint, reuse_ranking_candidate,
};
use crate::read_boundary::ReadBoundaryError;
use crate::store::SessionStore;
use crate::store_types::{DiscoveryCause, ProjectionState, ResumeOptions, StorageFormat};
use crate::writable::SessionHost;

/// What a session directory could not be read as something to continue.
#[derive(Debug, thiserror::Error)]
pub enum WritableCandidateError {
    /// The session's directory would not open.
    #[error(transparent)]
    Open(#[from] SessionOpenError),
    /// The directory does not hold a session anybody may take up as this one.
    #[error(transparent)]
    Authority(#[from] AuthorityError),
    /// The session names a schema this runtime does not read.
    #[error("the session is written in a schema trogonai does not read")]
    UnsupportedSchema,
    /// The snapshot holds more bytes than the runtime opens without being asked twice.
    #[error("the snapshot holds more bytes than trogonai opens on its own")]
    LegacyTooLarge,
    /// The log would not read back.
    #[error(transparent)]
    Boundary(#[from] ReadBoundaryError),
    /// The caller stopped the walk before it reached an answer.
    #[error("the walk was cancelled")]
    Cancelled,
}

impl From<CandidateError> for WritableCandidateError {
    fn from(error: CandidateError) -> Self {
        match error {
            CandidateError::Authority(authority) => Self::Authority(authority),
            CandidateError::UnsupportedSchema => Self::UnsupportedSchema,
            CandidateError::LegacyTooLarge => Self::LegacyTooLarge,
        }
    }
}

impl WritableCandidateError {
    /// What a trace line calls this refusal.
    #[must_use]
    pub fn failure(&self) -> DiscoveryFailure {
        match self {
            Self::Open(open) => open.into(),
            Self::Authority(authority) => authority.into(),
            Self::UnsupportedSchema => DiscoveryFailure::UnsupportedSchema,
            Self::LegacyTooLarge => DiscoveryFailure::LegacyTooLarge,
            Self::Boundary(boundary) => DiscoveryFailure::Unreadable(boundary.name()),
            Self::Cancelled => DiscoveryFailure::Unreadable("Cancelled"),
        }
    }

    /// Whether a run is mid-handover rather than the session being unreadable.
    ///
    /// One of these is not a discovery failure and does not get a trace line: it
    /// says the directory is being written this moment, not that anything is
    /// wrong with what is in it.
    #[must_use]
    pub const fn is_boundary_unavailable(&self) -> bool {
        matches!(
            self,
            Self::Authority(AuthorityError::BoundaryUnavailable)
                | Self::Boundary(ReadBoundaryError::Marker(
                    MarkerError::AuthorityBoundaryUnavailable | MarkerError::CommitBoundaryUnavailable
                ))
        )
    }
}

/// The writable facts for one directory, or nothing when it should be skipped.
pub(crate) async fn resolve_writable_candidate_with_scan(
    store: &SessionStore,
    session_id: &SessionId,
    _options: &ResumeOptions,
    _host: &SessionHost<'_>,
    scan: &mut RankingScan,
) -> Result<Option<WritableCandidate>, WritableCandidateError> {
    let dir = PrivateStore::new(store.open_session_dir(session_id).await?);
    if let Some(ranking) = reuse_ranking_candidate(store, scan, &dir, session_id)
        .await
        .map_err(map_catalog_error)?
    {
        return Ok(Some(writable_from_ranking(ranking)));
    }
    if let Some(metadata) = read_conversation_metadata(&dir)
        .await
        .map_err(WritableCandidateError::from)?
    {
        if metadata_is_internal_child(&metadata) && metadata.id == *session_id {
            return Ok(None);
        }
        if metadata.id == *session_id
            && only_unpublished_creation(&dir, true)
                .await
                .map_err(WritableCandidateError::Authority)?
        {
            return Ok(None);
        }
        return Ok(Some(
            writable_conversation_candidate(&dir, session_id, metadata, store.workspace_root()).await?,
        ));
    }
    if entry_exists_relative(dir.handle().as_ref(), AUTHORITY_INTENT_FILE)
        .await
        .map_err(WritableCandidateError::Authority)?
    {
        return Ok(Some(
            fenced_legacy_writable_candidate(&dir, session_id, store.workspace_root()).await?,
        ));
    }
    match classify_authority(dir.handle().as_ref(), session_id).await? {
        AuthorityClassification::Legacy => {
            let candidate = match classify_legacy_candidate(&dir, session_id).await {
                Ok(candidate) => candidate,
                Err(CandidateError::Authority(AuthorityError::NotFound))
                    if only_unpublished_creation(&dir, false)
                        .await
                        .map_err(WritableCandidateError::Authority)? =>
                {
                    return Ok(None);
                }
                Err(error) => return Err(error.into()),
            };
            Ok(Some(WritableCandidate {
                id: candidate.summary.id,
                workspace_root: candidate
                    .summary
                    .workspace_root
                    .unwrap_or_else(|| store.workspace_root().clone()),
                updated_at: candidate.summary.updated_at_ms,
                storage: candidate.storage,
                projection_state: ProjectionState::Current,
            }))
        }
        AuthorityClassification::SchemaV3 => {
            let projected = match classify_schema_v3_candidate(&dir, session_id).await {
                Ok(candidate) => Some(candidate),
                Err(
                    error @ (CandidateError::UnsupportedSchema
                    | CandidateError::Authority(AuthorityError::BoundaryUnavailable)),
                ) => return Err(error.into()),
                Err(_) => None,
            };
            if let Some(candidate) = projected.as_ref()
                && candidate.projection_state == ProjectionState::Current
            {
                return Ok(Some(WritableCandidate {
                    id: candidate.summary.id.clone(),
                    workspace_root: candidate
                        .summary
                        .workspace_root
                        .clone()
                        .expect(MANIFEST_NAMES_A_PROJECT),
                    updated_at: candidate.summary.updated_at_ms,
                    storage: StorageFormat::SchemaV3,
                    projection_state: ProjectionState::Current,
                }));
            }
            let generation = probe_first_generation(&dir).await;
            let before = if let Some(generation) = generation {
                ranking_fingerprint_for_before(store, session_id, &dir, generation).await
            } else {
                None
            };
            let imported = match load_schema_v3_read_only(dir.handle().as_ref(), session_id).await {
                Ok(source) => source,
                Err(error) => {
                    let Some(candidate) = projected.as_ref() else {
                        return Err(error.into());
                    };
                    let workspace = candidate
                        .summary
                        .workspace_root
                        .clone()
                        .expect(MANIFEST_NAMES_A_PROJECT);
                    if workspace == *store.workspace_root() {
                        return Err(error.into());
                    }
                    return Ok(Some(WritableCandidate {
                        id: candidate.summary.id.clone(),
                        workspace_root: workspace,
                        updated_at: candidate.summary.updated_at_ms,
                        storage: StorageFormat::SchemaV3,
                        projection_state: ProjectionState::Stale,
                    }));
                }
            };
            scan.refreshed += 1;
            if let (Some(stamp), Some(observed)) = (before, generation)
                && let Some(current) =
                    ranking_publication_fingerprint(store, &dir, session_id, stamp, observed, imported.generation).await
            {
                scan.observe(
                    current,
                    imported.state.id.clone(),
                    imported.state.workspace_root.clone(),
                    imported.state.updated_at,
                    imported.generation,
                );
            }
            Ok(Some(WritableCandidate {
                id: imported.state.id,
                workspace_root: imported.state.workspace_root,
                updated_at: imported.state.updated_at,
                storage: StorageFormat::SchemaV3,
                projection_state: ProjectionState::Stale,
            }))
        }
    }
}

fn writable_from_ranking(ranking: LegacyRanking) -> WritableCandidate {
    WritableCandidate {
        id: ranking.id,
        workspace_root: ranking.workspace_root,
        updated_at: ranking.updated_at_ms,
        storage: StorageFormat::SchemaV3,
        projection_state: ProjectionState::Stale,
    }
}

async fn ranking_fingerprint_for_before(
    store: &SessionStore,
    session_id: &SessionId,
    session_dir: &PrivateStore,
    generation: crate::event_log::EventIdentifier,
) -> Option<crate::catalog_cache::Fingerprint> {
    let sessions = store.root().sessions()?;
    let name = trogonai_harness_host::LeafName::new(session_id.as_str()).expect("a session id is a leaf name");
    let before = sessions.handle().stat_child(&name).await.ok().flatten()?;
    crate::catalog_cache::ranking_fingerprint_for_open_session(
        sessions,
        session_id,
        session_dir.handle().as_ref(),
        before,
        generation,
    )
    .await
    .ok()?
}

fn map_catalog_error(error: CatalogCacheError) -> WritableCandidateError {
    match error {
        CatalogCacheError::Cancelled => WritableCandidateError::Cancelled,
        CatalogCacheError::Host(host) => WritableCandidateError::Authority(AuthorityError::Host(host)),
        _ => WritableCandidateError::Authority(AuthorityError::Malformed),
    }
}

/// The session of this project that was written last, if there is one.
///
/// A name in the sessions directory that no session could be stored under is
/// somebody else's file and is passed over without a word. Directories are
/// walked in name order, so the same directory gives the same answer and the
/// same trace on every run, and a tie on time goes to the larger name.
///
/// # Errors
///
/// [`WritableCandidateError::Cancelled`] when the caller stops the walk, and
/// otherwise the last candidate that would not read when no candidate of this
/// project did.
pub async fn writable_last_id(
    store: &SessionStore,
    options: &ResumeOptions,
    host: &SessionHost<'_>,
) -> Result<Option<SessionId>, WritableCandidateError> {
    let Some(sessions) = store.root().sessions() else {
        return Ok(None);
    };
    let mut scan = RankingScan::new(sessions, host.cancel)
        .await
        .map_err(map_catalog_error)?;
    let mut children = sessions.handle().children().await.map_err(AuthorityError::Host)?;
    children.sort_unstable_by(|left, right| left.as_str().cmp(right.as_str()));

    let mut selected: Option<WritableCandidate> = None;
    let mut candidate_error: Option<WritableCandidateError> = None;
    for child in children {
        if host.cancel.is_cancelled() {
            return Err(WritableCandidateError::Cancelled);
        }
        if child.as_str() == LATEST_SESSIONS_DIR {
            continue;
        }
        if !matches!(
            sessions.handle().stat_child(&child).await,
            Ok(Some(stat)) if stat.kind == FileKind::Directory
        ) {
            continue;
        }
        let Ok(session_id) = SessionId::new(child.as_str()) else {
            continue;
        };

        let candidate = match resolve_writable_candidate_with_scan(store, &session_id, options, host, &mut scan).await {
            Ok(Some(candidate)) => candidate,
            Ok(None) => continue,
            Err(WritableCandidateError::Cancelled) => {
                return Err(WritableCandidateError::Cancelled);
            }
            Err(error) => {
                if !error.is_boundary_unavailable() {
                    log_discovery_error(host.tracer, MODE, session_id.as_str(), None, None, error.failure());
                }
                candidate_error = Some(error);
                continue;
            }
        };

        if candidate.workspace_root != *store.workspace_root() {
            log_candidate(host, &candidate, DiscoveryOutcome::Skipped);
            continue;
        }
        log_candidate(host, &candidate, DiscoveryOutcome::Retained);
        if selected
            .as_ref()
            .is_none_or(|current| writable_candidate_newer(&candidate, current))
        {
            selected = Some(candidate);
        }
    }

    if host.cancel.is_cancelled() {
        return Err(WritableCandidateError::Cancelled);
    }
    if candidate_error.is_none() {
        scan.publish(sessions, host.cancel, host.tracer).await;
    }
    if let Some(candidate) = selected {
        log_candidate(host, &candidate, DiscoveryOutcome::Selected);
        return Ok(Some(candidate.id));
    }
    if let Some(error) = candidate_error {
        return Err(error);
    }
    Ok(None)
}

/// Records what this walk made of one candidate it could read.
fn log_candidate(host: &SessionHost<'_>, candidate: &WritableCandidate, outcome: DiscoveryOutcome) {
    log_discovery(
        host.tracer,
        &DiscoveryEvent {
            mode: MODE,
            session_id: candidate.id.as_str(),
            storage: Some(candidate.storage),
            projection: Some(candidate.projection_state),
            cause: if outcome == DiscoveryOutcome::Skipped {
                DiscoveryCause::WorkspaceMismatch
            } else {
                DiscoveryCause::Listable
            },
            outcome,
            failure: None,
        },
    );
}

#[cfg(test)]
#[path = "writable_last_tests.rs"]
mod tests;
